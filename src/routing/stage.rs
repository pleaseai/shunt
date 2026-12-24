//! Content-aware tier selection for a `[[models]]` entry whose
//! `[models.router]` table is `type = "stage_router"` or `type = "auto"`.
//!
//! shunt extracts [`ToolSignals`] from the buffered Anthropic request
//! ([`signals`]) using Claude Code's own tool names ([`vocabulary`]), then hands
//! them to `switchyard-libsy`'s scorer, which is the calibrated part and is not
//! reimplemented here. Its published behaviour: one saturated capable-side
//! signal scores `tanh(0.5) ≈ 0.46` and so cannot escalate alone, while two
//! corroborating ones reach `tanh(1.0) ≈ 0.76`. Producing with no failed result
//! in the window does decide alone, toward efficient, at up to
//! `tanh(1.35) ≈ 0.87`.
//!
//! Nothing here calls a model. What a configured judge changes is *who* calls
//! one: when `[models.router.classifier]` names a judge, a turn the signals
//! leave undecided parks a [`ConsultJudge`] on the request's
//! [`StageContext`], and `proxy::failover` consults the judge through
//! [`crate::routing::judge`] — after admission, never from here (ADR-0005 §3).
//! Absent that table the scorer falls open to the picker's default exactly as
//! before, which keeps the pure lane free of an extra request and an extra
//! credential.

mod cache_check;
pub(crate) mod signals;
pub(crate) mod store;
pub(crate) mod vocabulary;

pub(crate) use cache_check::CacheCheck;
pub(crate) use store::{StageBudget, StageRouterStore};

use std::{cell::Cell, time::Instant};

use axum::http::HeaderMap;
use serde_json::Value;
use switchyard_libsy::{pick_tier, DecisionSource, PickOutcome, PickerMode, Tier, ToolSignals};

use crate::accounts::UpstreamSkips;
use crate::adapters::anthropic::is_classifier_request;
use crate::config::{ClassifyTrigger, Config, StageRouterConfig, StageRouterPicker};
use crate::gateway::spend::pricing::PriceTable;
use crate::routing::context::{RequestClass, RouterContext};
use crate::routing::outcome::RouterOutcome;

/// Which tier a request was routed to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StageTier {
    Capable,
    Efficient,
}

/// One routing decision, with the evidence that produced it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct StageDecision {
    pub tier: StageTier,
    /// Why this tier was chosen.
    pub source: StageSource,
    /// Scorer confidence, absent where the scorer did not decide the turn.
    pub confidence: Option<f64>,
}

/// Why a tier was chosen.
///
/// Closed, so the evidence test in [`StageSource::is_signal_evidence`] — which
/// gates whether a pinned tier may move — is checked by the compiler against
/// the producer instead of matching on a string. A renamed label or a new
/// upstream variant used to fall through to "not evidence" silently, leaving a
/// pin that simply stopped moving: no error, no log, no failing test.
///
/// The variants libsy owns are carried as its own type rather than re-spelled,
/// so adding one upstream fails to compile in the match below. Bounded metric
/// cardinality — the reason the source used to be a `&'static str` — is a
/// property of the label, not of this type, and [`StageSource::as_label`] is
/// where it is kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StageSource {
    /// The scorer reached this turn and stamped its own reason.
    Scorer(DecisionSource),
    /// The request carried no tool history to score, so the picker's default
    /// took the turn.
    NoSignal,
    /// A pin held the tier and this turn's estimate did not earn a move.
    Sticky,
    /// The estimate earned a move, or a judge asked for one, and the
    /// `cache_aware` check held the tier because the lost prompt cache would
    /// cost too much.
    CacheStay,
}

impl StageSource {
    /// Whether the signals actually decided this turn, rather than a default
    /// standing in for a decision. Only evidence may move a pinned tier.
    pub(crate) fn is_signal_evidence(self) -> bool {
        match self {
            Self::Scorer(DecisionSource::Override | DecisionSource::Dimensions) => true,
            // `Ambiguous` is the scorer declining to decide and `FallOpen` is
            // the picker's default standing in. `LlmClassifier` *can* now occur
            // — a configured `[models.router.classifier]` stamps it when a
            // judge verdict decides the turn — and it is deliberately not
            // evidence either: the verdict is not a signal, and it does not
            // need to be evidence to take effect, because
            // `StageRouterStore::resolve` writes an unpinned session's estimate
            // regardless and the judge only ever runs on a turn that would
            // otherwise have taken the picker default. `CapableHold` *can* also
            // occur — `StageRouterStore::resolve` stamps it while a
            // `capable_hold_turns` window is open — and it is deliberately not
            // evidence: it is an earlier escalation being held, which is what
            // `Sticky` already means here, and a held turn must not be read as
            // a fresh signal that could move the pin it is holding.
            Self::Scorer(
                DecisionSource::Ambiguous
                | DecisionSource::LlmClassifier
                | DecisionSource::CapableHold
                | DecisionSource::EfficientHold
                | DecisionSource::PoolHold
                | DecisionSource::FallOpen,
            ) => false,
            // `CacheStay` is a turn that stayed, whatever signal asked for the
            // move it blocked.
            Self::NoSignal | Self::Sticky | Self::CacheStay => false,
        }
    }

    /// The metric and header label. A closed set, so it cannot inflate label
    /// cardinality however many distinct sessions route through it.
    ///
    /// The scorer's variants delegate to libsy's own `as_str` rather than a
    /// second set of literals here — including `llm-classifier`, the one label
    /// libsy hyphenates, which the hand-written copy this replaced had spelled
    /// `llm_classifier`.
    pub(crate) fn as_label(self) -> &'static str {
        match self {
            Self::Scorer(source) => source.as_str(),
            Self::NoSignal => "no_signal",
            Self::Sticky => "sticky",
            Self::CacheStay => "cache_stay",
        }
    }
}

impl StageTier {
    /// The metric and header label for this tier.
    pub(crate) fn as_label(self) -> &'static str {
        match self {
            StageTier::Capable => "capable",
            StageTier::Efficient => "efficient",
        }
    }

    /// The configured model id this tier routes to.
    pub(crate) fn target(self, router: &StageRouterConfig) -> &str {
        match self {
            StageTier::Capable => &router.capable_target,
            StageTier::Efficient => &router.efficient_target,
        }
    }
}

/// Everything a live request carries that a body-less caller does not.
///
/// Held by reference for the length of one routing call; nothing here is stored.
pub(crate) struct StageContext<'a> {
    /// Process-lifetime pins, from `AppState`.
    pub store: &'a StageRouterStore,
    /// The parsed request body. `messages` is read out of it for scoring; a
    /// request without that field simply yields no signals.
    pub request: &'a Value,
    /// Size of the inbound body as received, the measure a usage history keeps.
    pub prompt_bytes: usize,
    /// The prices spend tracking bills with, for a `cache_aware` router.
    pub prices: &'a PriceTable,
    /// The refusal skip windows dispatch reads, for a `cache_aware` router.
    pub skips: &'a UpstreamSkips,
    /// The inbound headers, read for the `x-claude-code-*` hints
    /// ([`RouterContext`]) only once the requested id turns out to carry a
    /// router — so non-router traffic pays no header lookup at all. A caller
    /// that sends no session header is routed statelessly; a delegated turn
    /// keys to its own pin.
    pub headers: &'a HeaderMap,
    /// Set for `count_tokens`, which is decided from the same session state as
    /// the real turn and records nothing. It usually names the turn's tier, but
    /// the turn can reach another one when it reads a newer session record than
    /// the probe did, or when it asks a judge, which a probe never does.
    pub read_only: bool,
    /// Request-entry clock, shared with the rest of the request's timing.
    pub now: Instant,
    /// The pin [`select`] decided this request earns, parked until the request
    /// is admitted. Routing runs before inbound auth and the managed-model
    /// policy — those need the resolved chain — so writing it here would let a
    /// request that is about to be rejected pin, evict, or steer a session it
    /// never proved it owns. The caller takes it and hands it to
    /// [`StageRouterStore::commit`] once the request is known to be served —
    /// and, on a driven entry, once the judge has had its say, so the pin
    /// records the tier the turn was actually dispatched at.
    pub pending: Cell<Option<store::PendingPin>>,
    /// What the router decided, parked for the observability surfaces to read
    /// once the request is admitted. Set only when the requested id actually
    /// carries a `[models.router]` table, by
    /// [`crate::routing::resolve_chain`] — every algorithm stamps one, so the
    /// two headers and the new counter do not have to know which ran.
    pub decided: Cell<Option<RouterOutcome>>,
    /// Set when this turn earns a judge consultation, parked for
    /// `proxy::failover` to act on *after* admission (ADR-0005 §3).
    ///
    /// The same park-until-admitted protocol [`StageContext::pending`] uses,
    /// and for a stronger reason: a pin is a write, a judge call is a model
    /// call on a gateway-held credential and the judge target's pool quota. A
    /// caller who is about to be rejected must spend neither.
    pub consult: Cell<Option<ConsultJudge>>,
    /// Set when the requested id is a `prefill_router` entry this turn
    /// actually reached — not one a `[models.subagents]` overlay diverted
    /// before the router ran — parked for `proxy::failover` to drive *after*
    /// admission (issue #633).
    ///
    /// The same park-until-admitted protocol [`StageContext::consult`] uses,
    /// and for the same two reasons in local form: the drive runs encoder
    /// inference on a blocking worker, and upstream's algorithm writes its
    /// session affinity as a side effect of deciding. A caller who is about
    /// to be refused must spend neither — and must not be able to seed an
    /// affinity for a session id it does not own. Resolution therefore lands
    /// the turn on the entry's default target provisionally, and the admitted
    /// drive re-routes it onto what the algorithm actually chose.
    pub drive_prefill: Cell<bool>,
    /// Set by [`crate::routing::resolve_chain`] when a read-only request — a
    /// `count_tokens` probe — reaches a driven router or overlay arm, naming
    /// which driven entry the probe resolves against (ADR-0005 §3, issue
    /// #647).
    ///
    /// Taken by `proxy::failover` *before admission*, unlike
    /// [`StageContext::consult`], because a probe is gated on the retained
    /// target's first route and that target has to be known to gate on. The
    /// lookup is a pure read of the entry's retention record: no drive, no
    /// judge call, no write — nothing a refused caller could spend or seed.
    pub probe: Cell<Option<ConsultKind>>,
}

/// A judge consultation this turn earned, with the budget it must fit inside.
///
/// Carries where the call is counted rather than a count, so the reservation
/// stays with the caller that also holds the [`crate::config::CallBounds`] and
/// happens at the moment the call is dispatched: this type is decided inside
/// routing, before admission, and routing neither reads bounds nor may spend a
/// call for a caller that is about to be refused.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ConsultJudge {
    /// Where a [`ConsultKind::StageClassifier`] call is charged, in the
    /// store's judge budget; `None` for a sessionless turn, which gets its one
    /// call. The driven kinds leave it `None` and charge their own budget on
    /// the [`DrivenEntry`](crate::routing::driven::DrivenEntry) instead: libsy
    /// owns their session state, and they reserve per `CallModel`.
    pub budget: Option<StageBudget>,
    /// Which consultation this is, and so which code path in
    /// `proxy::failover` runs it and which envelope admission gates on.
    pub kind: ConsultKind,
}

/// The three shapes a judge consultation takes (ADR-0005 §3, §5, §8 PR 5).
///
/// A discriminator rather than three separate `Cell`s on the context: at most
/// one of them is ever set for a request — a delegated turn the overlay
/// classifies never reaches the entry's own router — and one field is what
/// makes that exclusivity a property of the type instead of an invariant three
/// call sites have to keep.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ConsultKind {
    /// A `[models.router.classifier]` on a `stage_router`/`auto` entry: the
    /// signals left the turn undecided and a judge may move the tier.
    StageClassifier,
    /// A driven `[models.router]` — `llm_classifier` or `composite`.
    Router,
    /// A classifier-form `[models.subagents]` overlay on a delegated turn.
    Overlay,
}

/// Resolve a router to the tier that serves this request.
///
/// `context` is `None` for the body-less entry points — `/routes`, discovery,
/// and the public [`crate::routing::resolve_model`] — which have no conversation
/// to score and no session to pin, and so report the picker's default. That is
/// the right answer for those surfaces: the tier the picker falls back to when
/// no signal decides.
pub(crate) fn select(
    config: &Config,
    router: &StageRouterConfig,
    model: &str,
    context: Option<&StageContext<'_>>,
) -> StageDecision {
    let Some(context) = context else {
        return decide(router, None, false);
    };

    let messages = context.request.get("messages");
    let hints = RouterContext::from_headers(context.headers);
    let applied = context.store.apply(
        model,
        &hints,
        router,
        // Scored inside `apply`, against the compaction latch the pin holds:
        // the store copies the pin out and releases its lock before calling
        // this, so a long transcript is never scored under the mutex.
        |compacted| decide(router, messages, compacted),
        router.cache_aware.then_some(CacheCheck {
            config,
            router,
            prices: context.prices,
            request: context.request,
            skips: context.skips,
            model,
            prompt_bytes: context.prompt_bytes,
        }),
        context.read_only,
        context.now,
    );
    let (decision, mut pin) = (applied.decision, applied.pin);
    // An auto-mode classifier request and an `auxiliary` call (a title, a
    // summary) carry the session id but are no turn of the conversation, so
    // their replies stay out of the usage history. A `compaction` call sends the
    // conversation itself and is recorded.
    if router.cache_aware
        && (hints.request_class == Some(RequestClass::Auxiliary)
            || is_classifier_request(context.request))
    {
        if let Some(pin) = pin.as_mut() {
            pin.mark_side_request();
        }
    }
    // Parked, not written: see [`StageContext::pending`]. Validation forbids a
    // router whose target is itself a router, so one request reaches this line
    // at most once and no earlier pin can be dropped here.
    context.pending.set(pin);
    // A judge is consulted only on a turn that would otherwise land on the
    // picker's default. `Scorer(FallOpen)` is exactly that turn: the scorer saw
    // the signals and could not decide. A pinned session whose pin holds the
    // turn reports `Sticky` instead and is not consulted — the session already
    // has an answer, and paying for a second one every turn is what
    // `max_judge_calls` would otherwise be spent on. A read-only probe never
    // consults at all: ADR-0005 §3 requires `count_tokens` to resolve to the
    // pin or the no-model-call decision, so it makes zero judge calls.
    // `classify_trigger` narrows *when* a judge may be consulted, before the
    // "the signals left this turn undecided" gate below. `new_session` is
    // deliberately the same as `every_request` here: upstream's own note is
    // that it has no effect on this route, and the session pin already does
    // what it would — a pinned session reports `Sticky` and never reaches the
    // fall-open turn a judge answers.
    let trigger_allows = match router.classifier.as_ref().map(|c| c.classify_trigger) {
        None => false,
        Some(ClassifyTrigger::UserTurn) => latest_is_user_turn(messages),
        Some(ClassifyTrigger::EveryRequest | ClassifyTrigger::NewSession) => true,
    };
    if trigger_allows
        && decision.source == StageSource::Scorer(DecisionSource::FallOpen)
        && !context.read_only
    {
        context.consult.set(Some(ConsultJudge {
            budget: applied.judge_budget,
            kind: ConsultKind::StageClassifier,
        }));
    }
    decision
}

/// Whether the latest message is a **human** user turn.
///
/// Anthropic carries a tool result as a `role: "user"` message, so the role
/// alone cannot tell a human turn from a tool continuation — libsy's own
/// `is_user_turn` draws the line the same way, and this is shunt's copy of it
/// over the undecoded Anthropic body. A `content` that is a plain string is a
/// human turn by construction: a tool result is always a block.
///
/// `messages` absent, empty, or not an array answers `false`: there is no
/// human turn in a body that carries no conversation, and a body-less surface
/// must not consult a judge at all.
fn latest_is_user_turn(messages: Option<&Value>) -> bool {
    let Some(latest) = messages.and_then(Value::as_array).and_then(|m| m.last()) else {
        return false;
    };
    if latest.get("role").and_then(Value::as_str) != Some("user") {
        return false;
    }
    match latest.get("content") {
        Some(Value::String(_)) => true,
        Some(Value::Array(blocks)) => blocks
            .iter()
            .any(|block| block.get("type").and_then(Value::as_str) != Some("tool_result")),
        _ => false,
    }
}

/// Pick a tier for a request from its conversation so far.
///
/// `messages` is `None` for the body-less entry points (`/routes`, discovery,
/// and the public `resolve_model`), and a conversation with no completed tool
/// call yields no signals either. Both cases land on the picker's default rather
/// than scoring silence as agreement.
///
/// `compacted` is the compaction latch (ADR-0005 §11): set on the turn that
/// carries `x-claude-code-context-compacted` and read back from the session
/// pin on the turns after it. It is the one signal that comes from the headers
/// rather than the transcript, and it is fed to the scorer even when the
/// transcript has no tool activity to score — the history right after a
/// compaction is typically the summary and nothing else, and libsy's
/// compaction override must still fire on it.
pub(crate) fn decide(
    router: &StageRouterConfig,
    messages: Option<&Value>,
    compacted: bool,
) -> StageDecision {
    let mode = match router.picker {
        StageRouterPicker::EfficientFirst => PickerMode::EfficientFirst,
        StageRouterPicker::CapableFirst => PickerMode::CapableFirst,
    };
    let default_tier = match router.picker {
        StageRouterPicker::EfficientFirst => StageTier::Efficient,
        StageRouterPicker::CapableFirst => StageTier::Capable,
    };

    let extracted = messages.and_then(|messages| {
        signals::extract(messages, router.recent_turn_window, &router.tool_semantics)
    });
    let signals = match (extracted, compacted) {
        (Some(mut signals), _) => {
            signals.compacted = compacted;
            signals
        }
        (None, true) => ToolSignals {
            compacted: true,
            ..ToolSignals::default()
        },
        (None, false) => {
            return StageDecision {
                tier: default_tier,
                source: StageSource::NoSignal,
                confidence: None,
            }
        }
    };

    match pick_tier(&signals, mode, router.confidence_threshold) {
        PickOutcome::Resolved {
            tier,
            source,
            confidence,
            ..
        } => StageDecision {
            tier: tier_from(tier),
            source: StageSource::Scorer(source),
            confidence,
        },
        // The signals were too weak to decide, so the picker's default takes
        // the turn. This is libsy's documented fall-open path, not an error.
        // It is also the one outcome a configured `[models.router.classifier]`
        // reopens: [`select`] parks a [`ConsultJudge`] on exactly this source,
        // and the judge's verdict — if it arrives inside its bounds — replaces
        // the default in `proxy::failover`. With no classifier configured the
        // default stands, as it always has.
        //
        // The sub-threshold score libsy returns here is deliberately dropped:
        // `confidence` is documented as the scorer's confidence *in this tier*,
        // and on this arm the scorer chose no tier at all — the picker did.
        // Reporting it would let a metric read a fallback as a scored decision,
        // which is the one reading the field must never support.
        PickOutcome::ConsultClassifier { default_tier, .. } => StageDecision {
            tier: tier_from(default_tier),
            source: StageSource::Scorer(DecisionSource::FallOpen),
            confidence: None,
        },
    }
}

fn tier_from(tier: Tier) -> StageTier {
    match tier {
        Tier::Capable => StageTier::Capable,
        Tier::Efficient => StageTier::Efficient,
    }
}

#[cfg(test)]
mod tests;

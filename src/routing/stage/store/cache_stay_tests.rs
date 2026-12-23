//! What a `cache_aware` router does with a move that costs too much, driven
//! turn by turn through the store with the usage each turn would record.
//!
//! Every "goes through" case has a twin that blocks with the same history and
//! one input changed.
//!
//! Non-vacuity: let a hard signal reach the check and
//! `a_hard_signal_moves_the_session_whatever_the_cost` goes red; price the
//! tiers by anything but the served upstream and the router's id and
//! `the_prices_are_the_ones_the_operator_set` goes red; let a blocked move take
//! the estimate's hold and `a_blocked_move_arms_no_hold_and_counts_no_flip`
//! goes red; key the history on the session alone and
//! `a_child_agent_is_not_judged_by_its_parents_cache` goes red; check a
//! history whose newest record is the other tier's and
//! `a_newest_record_from_the_other_tier_lets_the_move_go_through` goes red;
//! check one whose latest turn has no record and
//! `an_unrecorded_latest_turn_lets_the_move_go_through` goes red.

use std::time::Instant;

use axum::http::HeaderMap;
use serde_json::{json, Value};
use switchyard_libsy::DecisionSource;

use super::tests::{capable, efficient, router, SESSION};
use super::*;
use crate::accounts::UpstreamSkips;
use crate::config::{Config, PricingConfig, StageClassifierConfig};
use crate::gateway::spend::pricing::PriceTable;
use crate::routing::resolve_target_chain;
use crate::routing::stage::{select, StageContext};
use StageTier::{Capable, Efficient};

mod side_requests;

const MODEL: &str = "claude-auto";
/// Bytes and tokens of every prompt.
const BYTES: usize = 4000;
const TOKENS: u64 = 1000;

/// A session and everything its next turn is decided with. Both default
/// targets have a list price, and losing the cache makes a move about ten times
/// dearer in either direction.
struct Session {
    store: StageRouterStore,
    config: Config,
    router: StageRouterConfig,
    prices: PriceTable,
    skips: UpstreamSkips,
    request: Value,
    now: Instant,
}

impl Session {
    fn new(change: impl FnOnce(&mut StageRouterConfig)) -> Self {
        let mut router = StageRouterConfig {
            cache_aware: true,
            min_dwell_turns: 1,
            ..router()
        };
        change(&mut router);
        Self {
            store: StageRouterStore::new(),
            config: Config::default(),
            router,
            prices: PriceTable::from_config(None),
            skips: UpstreamSkips::default(),
            request: json!({}),
            now: Instant::now(),
        }
    }

    /// A session that settled on the efficient tier after two returns to each.
    fn on_efficient(change: impl FnOnce(&mut StageRouterConfig)) -> Self {
        let session = Self::new(change);
        session.settle(&parent(), Efficient);
        session
    }

    /// The same, settled on the capable tier.
    fn on_capable(change: impl FnOnce(&mut StageRouterConfig)) -> Self {
        let session = Self::new(change);
        session.settle(&parent(), Capable);
        session
    }

    /// Alternates the tiers, then stays on `last` for three more turns. The
    /// prompt cache is lost on every move and warm on every stay.
    fn settle(&self, hints: &RouterContext<'_>, last: StageTier) {
        let other = if last == Capable { Efficient } else { Capable };
        for tier in [last, other, last, other, last, other, last, last, last] {
            let before = self.records(hints).last().map(|record| record.tier);
            let estimate = match tier {
                Capable => forced(),
                Efficient => efficient(0.9),
            };
            let decision = self.serve(hints, estimate, before == Some(tier));
            assert_eq!(decision, estimate, "settling is never blocked");
        }
    }

    fn check(&self) -> CacheCheck<'_> {
        CacheCheck {
            config: &self.config,
            router: &self.router,
            prices: &self.prices,
            request: &self.request,
            skips: &self.skips,
            model: MODEL,
            prompt_bytes: BYTES,
        }
    }

    fn apply(
        &self,
        hints: &RouterContext<'_>,
        estimate: StageDecision,
        read_only: bool,
    ) -> StageApplied {
        let check = Some(self.check());
        self.store.apply(
            MODEL,
            hints,
            &self.router,
            |_| estimate,
            check,
            read_only,
            self.now,
        )
    }

    /// Serves one whole turn whose prompt was `cached` or not. It leaves no
    /// capable hold behind, which would keep [`Session::settle`] from moving.
    fn serve(
        &self,
        hints: &RouterContext<'_>,
        estimate: StageDecision,
        cached: bool,
    ) -> StageDecision {
        let applied = self.apply(hints, estimate, false);
        let mut pin = applied.pin.expect("a session turn earns a pin");
        pin.session.capable_hold_remaining = 0;
        let committed = self.store.commit(pin, self.now);
        let read = if cached { TOKENS } else { 0 };
        let tier = applied.decision.tier;
        let first = resolve_target_chain(&self.config, tier.target(&self.router), MODEL)
            .into_iter()
            .next()
            .expect("a tier has an upstream");
        let recorder = committed.history.expect("the pin keeps a history");
        recorder
            .serving(&first.provider, &first.upstream_model)
            .record(
                BYTES,
                &ReportedUsage {
                    input: TOKENS - read,
                    output: 1,
                    cache_read: Some(read),
                    cache_creation: 0,
                },
            );
        applied.decision
    }

    /// The tier and source the parent's next turn is routed with.
    fn next(&self, estimate: StageDecision) -> (StageTier, StageSource) {
        let decision = self.apply(&parent(), estimate, false).decision;
        (decision.tier, decision.source)
    }

    fn records(&self, hints: &RouterContext<'_>) -> Vec<UsageRecord> {
        self.store
            .recorded_usage(MODEL, hints, &self.router, self.now)
            .unwrap_or_default()
    }
}

fn parent() -> RouterContext<'static> {
    RouterContext::session(Some(SESSION))
}

/// A critical error, a repeated failure, or a compacted conversation.
fn forced() -> StageDecision {
    StageDecision {
        source: StageSource::Scorer(DecisionSource::Override),
        ..capable()
    }
}

const SCORED: StageSource = StageSource::Scorer(DecisionSource::Dimensions);

fn over_any_penalty(router: &mut StageRouterConfig) {
    router.max_cache_penalty = Some(100.0);
}

#[test]
fn a_move_over_the_limit_stays_in_both_directions() {
    let up = Session::on_efficient(|_| {});
    assert_eq!(up.next(capable()), (Efficient, StageSource::CacheStay));
    let down = Session::on_capable(|_| {});
    assert_eq!(down.next(efficient(0.9)), (Capable, StageSource::CacheStay));

    let up = Session::on_efficient(over_any_penalty);
    assert_eq!(up.next(capable()), (Capable, SCORED));
    let down = Session::on_capable(over_any_penalty);
    assert_eq!(down.next(efficient(0.9)), (Efficient, SCORED));
}

/// The dwell and threshold gates answer first, under their own label.
#[test]
fn a_move_the_other_gates_refuse_is_not_a_cache_stay() {
    let session = Session::on_capable(|_| {});
    assert_eq!(session.next(efficient(0.6)), (Capable, StageSource::Sticky));
}

/// AC-005.
#[test]
fn a_hard_signal_moves_the_session_whatever_the_cost() {
    let session = Session::on_efficient(|_| {});
    assert_eq!(
        session.next(capable()),
        (Efficient, StageSource::CacheStay),
        "the same move without the hard signal is over the limit"
    );
    assert_eq!(session.next(forced()), (Capable, forced().source));
}

/// AC-008: one tier or the other has too little history to predict from.
#[test]
fn a_tier_without_history_lets_the_move_go_through() {
    let session = Session::new(|_| {});
    for cached in [false, true, true, true] {
        session.serve(&parent(), efficient(0.9), cached);
    }
    assert_eq!(session.next(capable()), (Capable, SCORED));
}

/// The pin says efficient, but its own answers went unrecorded, so nothing says
/// what the efficient model's cache holds. The efficient model keeps its cache
/// across moves here and the capable one never has any, so the history does
/// predict a dear move both times.
#[test]
fn a_newest_record_from_the_other_tier_lets_the_move_go_through() {
    let session = Session::new(|_| {});
    let mut visited = false;
    for tier in [
        Efficient, Capable, Efficient, Capable, Capable, Capable, Efficient, Capable, Efficient,
        Efficient, Efficient,
    ] {
        match tier {
            Capable => session.serve(&parent(), forced(), false),
            Efficient => session.serve(&parent(), efficient(0.9), visited),
        };
        visited = true;
    }
    assert_eq!(session.next(capable()), (Efficient, StageSource::CacheStay));

    session.serve(&parent(), forced(), false);
    for _ in 0..2 {
        let applied = session.apply(&parent(), efficient(0.9), false);
        assert_eq!(applied.decision.tier, Efficient);
        session.store.commit(
            applied.pin.expect("a session turn earns a pin"),
            session.now,
        );
    }
    assert_eq!(session.next(capable()), (Capable, SCORED));

    session.serve(&parent(), efficient(0.9), true);
    assert_eq!(session.next(capable()), (Efficient, StageSource::CacheStay));

    // An older capable turn that is committed second is the latest to get a
    // recorder, and its answer is the newest record.
    let older = session.apply(&parent(), forced(), false).pin.unwrap();
    let newer = session.apply(&parent(), efficient(0.9), false).pin.unwrap();
    let [newer, older] =
        [newer, older].map(|pin| session.store.commit(pin, session.now).history.unwrap());
    for (recorder, tier, read) in [(newer, Efficient, TOKENS), (older, Capable, 0)] {
        let first =
            resolve_target_chain(&session.config, tier.target(&session.router), MODEL).remove(0);
        recorder
            .serving(&first.provider, &first.upstream_model)
            .record(
                BYTES,
                &ReportedUsage {
                    input: TOKENS - read,
                    output: 1,
                    cache_read: Some(read),
                    cache_creation: 0,
                },
            );
    }
    assert_eq!(session.next(capable()), (Capable, SCORED));
}

/// A turn with no record leaves the warm cache unknown until a reply is
/// recorded again.
#[test]
fn an_unrecorded_latest_turn_lets_the_move_go_through() {
    let session = Session::on_efficient(|_| {});
    let blocked = (Efficient, StageSource::CacheStay);
    let commit = |estimate| {
        let pin = session.apply(&parent(), estimate, false).pin.unwrap();
        session.store.commit(pin, session.now).history.unwrap()
    };
    assert_eq!(session.next(capable()), blocked);
    commit(efficient(0.9));
    assert_eq!(session.next(capable()), (Capable, SCORED));
    session.serve(&parent(), efficient(0.9), true);
    assert_eq!(session.next(capable()), blocked);
}

/// A reload that remaps a tier's upstream leaves the router table, and so the
/// pin, as it was. The calls made before it no longer count.
#[test]
fn a_remapped_tier_forgets_its_old_calls_and_keeps_the_pin() {
    let mut session = Session::on_efficient(|_| {});
    assert_eq!(session.next(capable()), (Efficient, StageSource::CacheStay));
    let records = session.records(&parent());
    session.config.models = vec![toml::from_str(
        "id = \"claude-opus-4-8\"\n[upstream_model]\nanthropic = \"claude-opus-4-7\"\n",
    )
    .expect("the model entry parses")];
    assert_eq!(session.records(&parent()), records, "the pin survives");
    assert_eq!(session.next(capable()), (Capable, SCORED));
}

/// AC-010, and a pin that has expired: neither turn is on a tier it could stay
/// on.
#[test]
fn a_turn_without_a_live_pin_is_not_checked() {
    let mut session = Session::on_efficient(|_| {});
    let sessionless = session.apply(&RouterContext::session(None), capable(), false);
    assert_eq!(sessionless.decision, capable());
    assert_eq!(session.next(capable()), (Efficient, StageSource::CacheStay));

    session.now += Duration::from_secs(session.router.session_ttl_seconds + 1);
    assert_eq!(session.next(capable()), (Capable, SCORED));
}

fn prices(overrides: &[(&str, f64, f64)]) -> PriceTable {
    let rows: String = overrides
        .iter()
        .map(|(model, input, cache_read)| {
            format!(
                "[[overrides]]\nupstream = \"anthropic\"\nmodel = {model:?}\ninput = {input:?}\n\
                 output = 1.0\ncache_read = {cache_read:?}\ncache_write = 1.0\n"
            )
        })
        .collect();
    let config: PricingConfig = toml::from_str(&rows).expect("the pricing table parses");
    PriceTable::from_config(Some(&config))
}

/// AC-009 and AC-011. An override may name the model the upstream serves or the
/// id the client asked for, as it may for spend tracking.
#[test]
fn the_prices_are_the_ones_the_operator_set() {
    let blocked = (Efficient, StageSource::CacheStay);
    let mut session = Session::on_efficient(|router| router.capable_target = "unpriced".into());
    assert_eq!(session.next(capable()), (Capable, SCORED), "no price");
    session.prices = prices(&[("unpriced", 5.0, 0.5)]);
    assert_eq!(session.next(capable()), blocked, "priced by an override");
    session.prices = prices(&[(MODEL, 5.0, 0.5)]);
    assert_eq!(
        session.next(capable()),
        blocked,
        "priced by the router's id"
    );

    // The same discount on a model with a list price, both ways.
    let mut session = Session::on_efficient(|_| {});
    assert_eq!(session.next(capable()), blocked, "list prices");
    session.prices = prices(&[("claude-opus-4-8", 5.0, 4.0)]);
    assert_eq!(session.next(capable()), (Capable, SCORED), "penalty 1.25");

    let mut session = Session::on_efficient(|router| router.efficient_target = "unpriced".into());
    assert_eq!(session.next(capable()), (Capable, SCORED), "no price");
    session.prices = prices(&[("unpriced", 3.0, 0.3)]);
    assert_eq!(session.next(capable()), blocked, "priced by an override");
}

/// AC-012, and the flip half of FR-8.
#[test]
fn a_blocked_move_arms_no_hold_and_counts_no_flip() {
    let hold = |router: &mut StageRouterConfig| router.capable_hold_turns = 2;
    let session = Session::on_efficient(hold);
    let dwell = |applied: &StageApplied| applied.pin.as_ref().unwrap().session.dwell_turns;
    let before = dwell(&session.apply(&parent(), efficient(0.9), false));

    let blocked = session.apply(&parent(), capable(), false);
    assert_eq!(blocked.decision.source, StageSource::CacheStay);
    assert_eq!(dwell(&blocked), before, "dwell counts it as a stay");
    let pin = blocked.pin.unwrap();
    assert_eq!(pin.session.capable_hold_remaining, 0);
    let committed = session.store.commit(pin, session.now);
    assert_eq!(committed.flip, None);
    assert_eq!(session.next(efficient(0.9)), (Efficient, SCORED));

    let session = Session::on_efficient(|router| {
        hold(router);
        over_any_penalty(router);
    });
    let moved = session.apply(&parent(), capable(), false);
    let committed = session.store.commit(moved.pin.unwrap(), session.now);
    assert_eq!(committed.flip, Some((Efficient, Capable)));
    assert_eq!(
        session.next(efficient(0.9)),
        (Capable, StageSource::Scorer(DecisionSource::CapableHold))
    );
}

/// AC-006: the parent has been on both tiers, the child on one.
#[test]
fn a_child_agent_is_not_judged_by_its_parents_cache() {
    let session = Session::on_efficient(|_| {});
    let child = RouterContext {
        agent_id: Some("a7a11c2e22e29e67a"),
        ..parent()
    };
    session.serve(&child, efficient(0.9), true);
    let moved = session.apply(&child, capable(), false).decision;
    assert_eq!((moved.tier, moved.source), (Capable, SCORED));
    assert_eq!(session.next(capable()), (Efficient, StageSource::CacheStay));

    session.settle(&child, Efficient);
    let stayed = session.apply(&child, capable(), false).decision;
    assert_eq!(stayed.source, StageSource::CacheStay, "by its own history");
}

#[test]
fn a_token_count_names_the_tier_of_the_real_turn_and_writes_nothing() {
    for change in [|_: &mut StageRouterConfig| {}, over_any_penalty] {
        let session = Session::on_efficient(change);
        let records = session.records(&parent());
        let probe = session.apply(&parent(), capable(), true);
        assert!(probe.pin.is_none());
        assert_eq!(session.records(&parent()), records);
        let real = session.apply(&parent(), capable(), false);
        assert_eq!(probe.decision, real.decision);
    }
}

/// Runs `messages` through [`select`], as routing does, and returns its source
/// and whether it asked for a judge.
fn select_next(session: &Session, messages: Value) -> (StageSource, bool) {
    let mut headers = HeaderMap::new();
    headers.insert("x-claude-code-session-id", SESSION.parse().unwrap());
    let context = StageContext {
        store: &session.store,
        request: &json!({"messages": messages}),
        prompt_bytes: BYTES,
        prices: &session.prices,
        skips: &session.skips,
        headers: &headers,
        read_only: false,
        now: session.now,
        pending: Default::default(),
        decided: Default::default(),
        consult: Default::default(),
        drive_prefill: Default::default(),
        probe: Default::default(),
    };
    let decision = select(&session.config, &session.router, MODEL, Some(&context));
    (decision.source, context.consult.take().is_some())
}

/// `reads` tool calls, the last of which failed. Four and more are a session
/// that explores without producing.
fn failing_reads(reads: usize) -> Value {
    (1..=reads)
        .flat_map(|id| {
            [
                json!({"role": "assistant", "content": [
                    {"type": "tool_use", "id": id.to_string(), "name": "Read"}]}),
                json!({"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": id.to_string(),
                     "is_error": id == reads}]}),
            ]
        })
        .collect()
}

#[test]
fn a_blocked_move_asks_no_judge() {
    let judged = |router: &mut StageRouterConfig| {
        router.classifier = Some(StageClassifierConfig {
            target: "claude-haiku-4-5".to_string(),
            base_threshold: 0.5,
            classify_trigger: Default::default(),
        });
    };
    let session = Session::on_efficient(judged);
    assert_eq!(
        select_next(&session, failing_reads(4)),
        (StageSource::CacheStay, false)
    );
    assert_eq!(
        select_next(&session, failing_reads(1)),
        (StageSource::Scorer(DecisionSource::FallOpen), true),
        "an undecided turn of the same session does ask"
    );
}

/// NFR-1: the key alone turns the check on.
#[test]
fn a_router_without_the_key_is_not_checked() {
    let session = Session::on_efficient(|_| {});
    assert_eq!(
        select_next(&session, failing_reads(4)).0,
        StageSource::CacheStay
    );
    let session = Session::new(|router| router.cache_aware = false);
    for _ in 0..3 {
        for estimate in [efficient(0.9), forced(), efficient(0.9), efficient(0.9)] {
            let applied = session.apply(&parent(), estimate, false);
            let committed = session.store.commit(applied.pin.unwrap(), session.now);
            assert!(committed.history.is_none());
        }
    }
    assert_eq!(select_next(&session, failing_reads(4)).0, SCORED);
}

/// NFR-4: a blocked move is logged with model ids and numbers.
#[test]
fn a_blocked_move_logs_its_estimate_and_no_text() {
    let mut session = Session::on_efficient(|_| {});
    session.request = json!({"messages": "the user's own words"});
    let (_, logs) = crate::testutil::log_capture::capture_logs(|| session.next(capable()));
    assert_eq!(logs.lines().count(), 1, "{logs}");
    for part in [
        "INFO",
        "current=claude-sonnet-4-6",
        "destination=claude-opus-4-8",
        "stay_usd=0.00",
        "switch_usd=0.00",
        "max_cache_penalty=2.5",
    ] {
        assert!(logs.contains(part), "{part} in {logs}");
    }
    assert!(!logs.contains("words"), "{logs}");
}

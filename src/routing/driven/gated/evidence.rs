//! What a gated drive's outcome says about the turn.
//!
//! # Evidence → [`RouteSource`]
//!
//! Read together with whether libsy handed a response back, which is the
//! "serve the retained turn" signal (see [`read_evidence`]):
//!
//! | algorithm | response | evidence | [`RouteSource`] | judge outcome |
//! |---|---|---|---|---|
//! | escalation, weak turn | served | `fail_open` | [`RouteSource::DrivenFailOpen`] | the recorded failure |
//! | escalation, weak turn | served | `deescalation` / `cooldown` | [`RouteSource::EscalationWeak`] | — |
//! | escalation, weak turn | served | anything else (`continue`, `pending`) | [`RouteSource::EscalationWeak`] | `decided` |
//! | escalation, strong turn | served | `fail_open` | [`RouteSource::DrivenFailOpen`] | the recorded failure |
//! | escalation, strong turn | served | anything else (`retain`, `pending`, `deescalate`) | [`RouteSource::EscalationStrong`] | `decided` |
//! | escalation, strong turn, not held | served | any | [`RouteSource::EscalationLatch`] | the recorded refusal |
//! | escalation | none | `escalation` / `latched` | [`RouteSource::EscalationLatch`] | `retained` |
//! | escalation | none | `escalation` / `escalate` | [`RouteSource::EscalationLatch`] | `decided` |
//! | escalation | none | `fallback` | [`RouteSource::EscalationFallback`] | — |
//! | escalation | none | anything else | [`RouteSource::EscalationLatch`] | — |
//! | advisor | served | `advisor` / `approve` | [`RouteSource::AdvisorApprove`] | `decided` |
//! | advisor | served | `advisor` / `fail_open` | [`RouteSource::AdvisorFailOpen`] | the recorded failure |
//! | advisor | served | none | [`RouteSource::AdvisorPass`] | — |
//! | advisor | none | `advisor` / `redo` | [`RouteSource::AdvisorRedo`] | `decided` |
//! | advisor | none | none | [`RouteSource::AdvisorExhausted`] | — |
//!
//! "—" records no judge call: none was made.
//!
//! A strong turn that is *not held* is the exception to the signal: libsy was
//! handed a placeholder because the judge allowance is spent, so nothing is
//! retained and the strong target is dispatched live.

use serde_json::Value;

use crate::routing::driven::retention::LatchStep;
use crate::routing::driven::GatedKind;
use crate::routing::outcome::RouteSource;

/// What a gated drive's first call turned out to be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FirstCall {
    /// A turn held on the entry's fail-open target, or no call at all: a
    /// latched session's unjudged turn ends the drive without one.
    Weak,
    /// A strong turn, held so the return policy can judge it.
    StrongHeld,
    /// A strong turn due for judging with the judge allowance already spent:
    /// no upstream call was made, and it is dispatched live after the drive.
    StrongUnheld,
}

/// Which judge-outcome label a reading records.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum JudgeReading {
    /// `decided`: a judge answered inside its bounds.
    Decided,
    /// `retained`: an earlier verdict held and no call was made.
    Retained,
    /// Whatever [`DriveNotes`](crate::routing::driven::drive::DriveNotes)
    /// recorded — the failed call's own label, or `budget_exhausted` —
    /// defaulting to `invalid_reply`.
    FromNotes,
    /// No judge was asked, so nothing is recorded.
    Unrecorded,
}

/// The evidence map in [the module docs](self), as a pure function of the
/// facts it reads. `first` tells a strong turn from a weak one: a return policy
/// judges completed strong turns too, and some of their evidence (`pending`)
/// reads the same as a weak turn's.
pub(super) fn read_evidence(
    kind: GatedKind,
    first: FirstCall,
    served_retained: bool,
    evidence: Option<&Value>,
) -> (RouteSource, JudgeReading) {
    let field = |name| {
        evidence
            .and_then(|evidence| evidence.get(name))
            .and_then(Value::as_str)
    };
    let (source, verdict) = (field("source"), field("verdict"));
    match (kind, served_retained) {
        (GatedKind::Escalation, true) => match source {
            _ if first == FirstCall::StrongUnheld => {
                (RouteSource::EscalationLatch, JudgeReading::FromNotes)
            }
            Some("fail_open") => (RouteSource::DrivenFailOpen, JudgeReading::FromNotes),
            _ if first == FirstCall::StrongHeld => {
                (RouteSource::EscalationStrong, JudgeReading::Decided)
            }
            Some("deescalation") => (RouteSource::EscalationWeak, JudgeReading::Unrecorded),
            _ => (RouteSource::EscalationWeak, JudgeReading::Decided),
        },
        (GatedKind::Escalation, false) => match (source, verdict) {
            (Some("escalation"), Some("latched")) => {
                (RouteSource::EscalationLatch, JudgeReading::Retained)
            }
            (Some("escalation"), Some("escalate")) => {
                (RouteSource::EscalationLatch, JudgeReading::Decided)
            }
            (Some("fallback"), _) => (RouteSource::EscalationFallback, JudgeReading::Unrecorded),
            _ => (RouteSource::EscalationLatch, JudgeReading::Unrecorded),
        },
        (GatedKind::Advisor, true) => match (source, verdict) {
            (Some("advisor"), Some("approve")) => {
                (RouteSource::AdvisorApprove, JudgeReading::Decided)
            }
            (Some("advisor"), Some("fail_open")) => {
                (RouteSource::AdvisorFailOpen, JudgeReading::FromNotes)
            }
            _ => (RouteSource::AdvisorPass, JudgeReading::Unrecorded),
        },
        (GatedKind::Advisor, false) => match (source, verdict) {
            (Some("advisor"), Some("redo")) => (RouteSource::AdvisorRedo, JudgeReading::Decided),
            _ => (RouteSource::AdvisorExhausted, JudgeReading::Unrecorded),
        },
    }
}

/// What a completed escalation drive did to the session's latch, from the same
/// facts. A strong turn reads `deescalate` only once its release is confirmed;
/// short of that libsy overwrites the verdict with `pending`.
pub(super) fn latch_step(
    first: FirstCall,
    source: RouteSource,
    reading: JudgeReading,
    evidence: Option<&Value>,
) -> LatchStep {
    let released = evidence
        .and_then(|evidence| evidence.get("verdict"))
        .and_then(Value::as_str)
        == Some("deescalate");
    match (first, source, reading) {
        (FirstCall::StrongHeld, RouteSource::EscalationFallback, _) => LatchStep::StrongCut,
        (FirstCall::StrongHeld | FirstCall::StrongUnheld, _, _) if !released => {
            LatchStep::StrongServed
        }
        (_, RouteSource::EscalationLatch, JudgeReading::Retained) => LatchStep::StrongServed,
        (_, RouteSource::EscalationLatch, JudgeReading::Decided) => LatchStep::Escalated,
        _ => LatchStep::Weak,
    }
}

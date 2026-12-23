//! The deadlines of one gated drive.

use std::time::Duration;

use crate::config::CallBounds;

const SLACK: Duration = Duration::from_secs(1);

/// The outer guard on one gated drive: the gated call at its full duration,
/// every judge call the budget can admit at its full deadline, and a second
/// of slack — saturating, like [`drive_deadline`](super::super::drive::drive_deadline).
pub(super) fn gated_deadline(bounds: CallBounds) -> Duration {
    bounds
        .gated_max_duration
        .saturating_add(bounds.judge_timeout.saturating_mul(bounds.max_judge_calls))
        .saturating_add(SLACK)
}

/// `bounds` for an escalation judge called `elapsed` into the drive: the judge
/// ends before the drive does, however long the turn queued for its session.
///
/// Its turn is already complete, so it must be served (#948). Ending the judge
/// rather than the drive makes this an ordinary judge timeout, after which libsy
/// still finishes and keeps its own record of the session.
pub(super) fn within_drive(bounds: CallBounds, elapsed: Duration) -> CallBounds {
    let left = gated_deadline(bounds)
        .saturating_sub(SLACK)
        .saturating_sub(elapsed);
    CallBounds {
        judge_timeout: bounds.judge_timeout.min(left),
        ..bounds
    }
}

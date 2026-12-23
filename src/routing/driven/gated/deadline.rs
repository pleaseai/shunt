//! The deadlines of one gated drive.

use std::time::Duration;

use crate::config::CallBounds;

/// The outer guard on one gated drive: the gated call at its full duration,
/// every judge call the budget can admit at its full deadline, and a second
/// of slack — saturating, like [`drive_deadline`](super::super::drive::drive_deadline).
pub(super) fn gated_deadline(bounds: CallBounds) -> Duration {
    bounds
        .gated_max_duration
        .saturating_add(bounds.judge_timeout.saturating_mul(bounds.max_judge_calls))
        .saturating_add(Duration::from_secs(1))
}

//! Usage history of a `cache_aware` stage router, the second reader of a served
//! response next to billing.
//!
//! [`UsageTaps`] pairs the two so either works without the other. They differ
//! in what they accept: billing falls back to a floor when the upstream's count
//! is missing, while the history takes only counts the upstream itself
//! reported, because an estimate says nothing about a prompt cache.

use std::{
    panic::AssertUnwindSafe,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

use super::{SpendTap, StreamSpend};
use crate::{
    gateway::spend::pricing::Usage,
    proxy::spend_gate::ServedTarget,
    routing::{
        stage::store::{HistoryRecorder, ReportedUsage},
        Route,
    },
};

/// What reads one served response's usage: billing, a session's usage history,
/// both, or neither.
#[derive(Clone, Default)]
pub(crate) struct UsageTaps {
    pub(crate) spend: Option<SpendTap>,
    pub(crate) history: Option<HistoryTap>,
}

impl UsageTaps {
    pub(crate) fn is_empty(&self) -> bool {
        self.spend.is_none() && self.history.is_none()
    }

    /// Names the upstream that served the turn to both readers.
    pub(crate) fn set_target(&self, target: &ServedTarget) {
        if let Some(spend) = &self.spend {
            spend.set_target(target);
        }
        if let Some(history) = &self.history {
            history.set_target(target);
        }
    }
}

impl From<Option<SpendTap>> for UsageTaps {
    fn from(spend: Option<SpendTap>) -> Self {
        Self {
            spend,
            history: None,
        }
    }
}

impl From<SpendTap> for UsageTaps {
    fn from(spend: SpendTap) -> Self {
        Some(spend).into()
    }
}

/// Reports one served response to the usage history of its session's pin.
///
/// Only an answer from the tier's own first upstream counts: any other
/// upstream's tokens belong to another cache and another price. Whether the
/// route is billed does not matter here.
#[derive(Clone)]
pub(crate) struct HistoryTap(Arc<Inner>);

struct Inner {
    recorder: HistoryRecorder,
    prompt_bytes: usize,
    provider: String,
    upstream_model: String,
    /// Whether the tier's own first upstream served the turn; `false` until an
    /// upstream is named.
    own_upstream: AtomicBool,
}

impl HistoryTap {
    /// `first` is the first route of the tier's configured chain, before any
    /// upstream in a refusal skip window is dropped from it.
    pub(crate) fn new(recorder: HistoryRecorder, prompt_bytes: usize, first: &Route) -> Self {
        Self(Arc::new(Inner {
            recorder: recorder.serving(&first.provider, &first.upstream_model),
            prompt_bytes,
            provider: first.provider.clone(),
            upstream_model: first.upstream_model.clone(),
            own_upstream: AtomicBool::new(false),
        }))
    }

    fn set_target(&self, target: &ServedTarget) {
        let own =
            target.provider == self.0.provider && target.upstream_model == self.0.upstream_model;
        self.0.own_upstream.store(own, Ordering::Relaxed);
    }

    /// Adds the response to the history. Never panics into the response: a
    /// failure inside is caught, logged, and the response carries on.
    pub(super) fn record(&self, usage: &ReportedUsage) {
        if !self.0.own_upstream.load(Ordering::Relaxed) {
            return;
        }
        let recorded = std::panic::catch_unwind(AssertUnwindSafe(|| {
            self.0.recorder.record(self.0.prompt_bytes, usage);
        }));
        if recorded.is_err() {
            tracing::warn!(
                provider = %self.0.provider,
                "usage history failed; this response is not recorded"
            );
        }
    }
}

/// The usage worth recording out of counts the upstream reported itself, or
/// `None` for a zero output: a translating adapter reports that when the
/// upstream's own usage never arrived, and its input is then an estimate too.
pub(super) fn reported(tokens: &Usage, cache_read_reported: bool) -> Option<ReportedUsage> {
    (tokens.output_tokens > 0).then_some(ReportedUsage {
        input: tokens.input_tokens,
        output: tokens.output_tokens,
        cache_read: cache_read_reported.then_some(tokens.cache_read_input_tokens),
        cache_creation: tokens.cache_creation_input_tokens,
    })
}

impl StreamSpend {
    /// The stream's own final usage, or `None` unless the stream reached its
    /// `message_stop` with both counts reported and no truncation marker.
    pub(super) fn reported_usage(&self) -> Option<ReportedUsage> {
        (self.stopped && self.input_reported && self.output_reported && !self.truncated)
            .then(|| reported(&self.usage.tokens, self.cache_read_reported))
            .flatten()
    }
}

#[cfg(test)]
mod tests;

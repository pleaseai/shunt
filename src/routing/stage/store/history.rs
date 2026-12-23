//! What a `cache_aware` router remembers about one session's own calls.
//!
//! Each live pin of such a router owns one [`UsageHistory`]: a short list of
//! tiers and token counts, never prompt or response text. The pin map holds the
//! only strong reference, so the history goes when the pin expires, is evicted,
//! or is replaced under another router table. A response still being served
//! holds a [`HistoryRecorder`], a weak reference, and writes nothing once its
//! pin is gone.

use std::sync::{Arc, Mutex, PoisonError, Weak};

use super::super::StageTier;

/// Calls one history keeps. The cache-cost predictor reads at most the last 32
/// sizes per model and the last 8 stays or returns, so this leaves room for
/// both tiers.
pub(crate) const MAX_USAGE_RECORDS: usize = 64;

/// The final token counts one served response reported.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ReportedUsage {
    /// Input tokens neither read from nor written to the cache.
    pub(crate) input: u64,
    pub(crate) output: u64,
    /// `None` when the response did not report the count, which is no evidence
    /// about the cache; an explicit zero is evidence of a miss.
    pub(crate) cache_read: Option<u64>,
    pub(crate) cache_creation: u64,
}

/// One served call. Counts saturate at `u32::MAX`, far above any real call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct UsageRecord {
    pub(crate) tier: StageTier,
    /// Size of the inbound request body.
    pub(crate) prompt_bytes: u32,
    pub(crate) input: u32,
    pub(crate) output: u32,
    pub(crate) cache_read: Option<u32>,
    pub(crate) cache_creation: u32,
}

/// One pin's calls, oldest first, at most [`MAX_USAGE_RECORDS`].
#[derive(Debug, Default)]
pub(crate) struct UsageHistory(Mutex<Vec<UsageRecord>>);

impl UsageHistory {
    fn push(&self, record: UsageRecord) {
        let mut records = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if records.len() >= MAX_USAGE_RECORDS {
            let evicted = eviction_index(&records);
            records.remove(evicted);
        }
        records.push(record);
    }

    /// A copy, oldest first, so a reader holds no lock while it works.
    pub(crate) fn records(&self) -> Vec<UsageRecord> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

/// Which record a full history gives up: the oldest one inside a run of the
/// tier with the most records, or the oldest record when that tier has no run
/// of three.
///
/// Oldest-first alone would forget the other tier during a long stay. Taking a
/// record whose neighbours share its tier also leaves every other record's
/// predecessor tier as it was, so a stay stays a stay and a return a return.
fn eviction_index(records: &[UsageRecord]) -> usize {
    let capable = records
        .iter()
        .filter(|record| record.tier == StageTier::Capable)
        .count();
    let efficient = records.len() - capable;
    let has_most = |tier| match tier {
        StageTier::Capable => capable >= efficient,
        StageTier::Efficient => efficient >= capable,
    };
    records
        .windows(3)
        .position(|run| {
            run[0].tier == run[1].tier && run[1].tier == run[2].tier && has_most(run[1].tier)
        })
        .map_or(0, |start| start + 1)
}

/// The way one served response reaches the history of the pin it was committed
/// under, tagged with the tier that served it.
#[derive(Debug, Clone)]
pub(crate) struct HistoryRecorder {
    history: Weak<UsageHistory>,
    tier: StageTier,
}

impl HistoryRecorder {
    pub(super) fn new(history: &Arc<UsageHistory>, tier: StageTier) -> Self {
        Self {
            history: Arc::downgrade(history),
            tier,
        }
    }

    /// A recorder with a history of its own, for tests of the response side.
    #[cfg(test)]
    pub(crate) fn standalone(tier: StageTier) -> (Arc<UsageHistory>, Self) {
        let history = Arc::default();
        let recorder = Self::new(&history, tier);
        (history, recorder)
    }

    /// Adds one call, unless the pin is gone or the response reported no prompt
    /// tokens at all.
    ///
    /// A pin past its TTL that nothing has swept yet still takes the record.
    /// No turn can read it: `apply` treats such a pin as absent, and the next
    /// `commit` for the session starts a new history.
    pub(crate) fn record(&self, prompt_bytes: usize, usage: &ReportedUsage) {
        let prompt_tokens = usage
            .input
            .saturating_add(usage.cache_read.unwrap_or(0))
            .saturating_add(usage.cache_creation);
        if prompt_tokens == 0 {
            return;
        }
        let Some(history) = self.history.upgrade() else {
            return;
        };
        history.push(UsageRecord {
            tier: self.tier,
            prompt_bytes: u32::try_from(prompt_bytes).unwrap_or(u32::MAX),
            input: compact(usage.input),
            output: compact(usage.output),
            cache_read: usage.cache_read.map(compact),
            cache_creation: compact(usage.cache_creation),
        });
    }
}

fn compact(tokens: u64) -> u32 {
    u32::try_from(tokens).unwrap_or(u32::MAX)
}

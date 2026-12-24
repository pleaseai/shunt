//! What a `cache_aware` router remembers about one session's own calls.
//!
//! Each live pin of such a router owns one [`UsageHistory`]: a short list of
//! tiers and token counts, never prompt or response text. The pin map holds the
//! only strong reference, so the history goes when the pin expires, is evicted,
//! or is replaced under another router table. A response still being served
//! holds a [`HistoryRecorder`], a weak reference, and writes nothing once its
//! pin is gone.

use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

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
    /// [`upstream_identity`] of the upstream that served the call.
    pub(crate) upstream: u64,
    /// Whether, when this call was recorded, the turn numbered before it had
    /// no record or a later-numbered one already had one (this one finished
    /// late): which cache this call found is then unknown. A record is also
    /// marked when a late one is later placed right before it. Turns are
    /// numbered as they get recorders, and a missing turn that reports later
    /// does not clear the mark. A history's first record is not marked when it
    /// is recorded, even if earlier turns had none.
    pub(crate) after_gap: bool,
}

/// What tells one upstream's cache and price from another's: the provider and
/// the model it is sent. Compared only inside one process.
pub(crate) fn upstream_identity(provider: &str, upstream_model: &str) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    (provider, upstream_model).hash(&mut hasher);
    hasher.finish()
}

/// The history as one read under one lock saw it.
pub(crate) struct UsageSnapshot {
    /// In turn order, oldest first. A turn precedes another only when it was
    /// both decided and committed before it, and then it always comes first.
    /// Turns where the two disagree ran at the same time and otherwise keep the
    /// order their replies finished in.
    pub(crate) records: Vec<UsageRecord>,
    /// Whether the latest turn that got a recorder has a record.
    pub(crate) latest_recorded: bool,
}

#[derive(Debug, Default)]
struct Log {
    records: Vec<UsageRecord>,
    /// The decision `seq` and the turn number of each record, index for index.
    order: Vec<(u64, u64)>,
    /// Number of the latest turn that got a recorder, counting from 1.
    handed_out: u64,
    /// Highest turn number with a record.
    last_recorded: Option<u64>,
}

/// One pin's calls in turn order, at most [`MAX_USAGE_RECORDS`].
#[derive(Debug, Default)]
pub(crate) struct UsageHistory(Mutex<Log>);

impl UsageHistory {
    fn log(&self) -> MutexGuard<'_, Log> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The number of the next turn.
    fn hand_out(&self) -> u64 {
        let mut log = self.log();
        log.handed_out += 1;
        log.handed_out
    }

    /// Adds `record` in turn order ([`UsageSnapshot::records`]): before the
    /// first record that was both decided (`seq`) and committed (`turn`) after
    /// it.
    fn push(&self, seq: u64, turn: u64, mut record: UsageRecord) {
        let mut log = self.log();
        record.after_gap = log
            .last_recorded
            .is_some_and(|last| turn != last && turn != last + 1);
        log.last_recorded = log.last_recorded.max(Some(turn));
        if log.records.len() >= MAX_USAGE_RECORDS {
            let evicted = eviction_index(&log.records);
            log.records.remove(evicted);
            log.order.remove(evicted);
        }
        let at = log
            .order
            .iter()
            .position(|&(s, t)| s > seq && t > turn)
            .unwrap_or(log.order.len());
        if let Some(displaced) = log.records.get_mut(at) {
            displaced.after_gap = true;
        }
        log.order.insert(at, (seq, turn));
        log.records.insert(at, record);
    }

    /// A copy, so a reader holds no lock while it works.
    pub(crate) fn snapshot(&self) -> UsageSnapshot {
        let log = self.log();
        UsageSnapshot {
            records: log.records.clone(),
            latest_recorded: log.last_recorded == Some(log.handed_out),
        }
    }

    /// The records alone, oldest first.
    #[cfg(test)]
    pub(crate) fn records(&self) -> Vec<UsageRecord> {
        self.snapshot().records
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
    /// Which turn of the history this is.
    turn: u64,
    /// The turn's decision `seq`.
    seq: u64,
    /// Set by [`HistoryRecorder::serving`].
    upstream: u64,
}

impl HistoryRecorder {
    pub(super) fn for_decision(history: &Arc<UsageHistory>, tier: StageTier, seq: u64) -> Self {
        Self {
            history: Arc::downgrade(history),
            tier,
            turn: history.hand_out(),
            seq,
            upstream: 0,
        }
    }

    /// A recorder of a turn decided in the order it is made, for tests.
    #[cfg(test)]
    pub(super) fn new(history: &Arc<UsageHistory>, tier: StageTier) -> Self {
        let next = history.log().handed_out + 1;
        Self::for_decision(history, tier, next)
    }

    /// Names the upstream whose answers this recorder takes.
    pub(crate) fn serving(mut self, provider: &str, upstream_model: &str) -> Self {
        self.upstream = upstream_identity(provider, upstream_model);
        self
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
        let record = UsageRecord {
            tier: self.tier,
            prompt_bytes: u32::try_from(prompt_bytes).unwrap_or(u32::MAX),
            input: compact(usage.input),
            output: compact(usage.output),
            cache_read: usage.cache_read.map(compact),
            cache_creation: compact(usage.cache_creation),
            upstream: self.upstream,
            after_gap: false,
        };
        history.push(self.seq, self.turn, record);
    }
}

fn compact(tokens: u64) -> u32 {
    u32::try_from(tokens).unwrap_or(u32::MAX)
}

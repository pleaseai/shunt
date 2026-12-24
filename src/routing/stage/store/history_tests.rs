//! Usage-history tests: which pin a turn's usage lands on, how long it stays,
//! and what a full history gives up.
//!
//! Non-vacuity: evict the oldest record instead of one inside a run and
//! `a_stay_far_longer_than_the_cap_keeps_the_other_tiers_returns` goes red;
//! hand a turn a new history instead of the live entry's and
//! `concurrent_first_turns_share_one_history` goes red; carry an expired
//! entry's history into the pin that replaces it and
//! `a_response_that_outlives_its_pin_records_nothing` goes red. Every
//! "records nothing" case first records through the same setup.

use std::time::{Duration, Instant};

use super::entries::MAX_TRACKED_SESSIONS;
use super::history::HistoryRecorder;
use super::tests::{capable, efficient, router, SESSION};
use super::*;
use StageTier::{Capable, Efficient};

const MODEL: &str = "claude-auto";
const SECOND: Duration = Duration::from_secs(1);

fn cache_aware() -> StageRouterConfig {
    StageRouterConfig {
        cache_aware: true,
        ..router()
    }
}

fn parent() -> RouterContext<'static> {
    RouterContext::session(Some(SESSION))
}

fn child() -> RouterContext<'static> {
    RouterContext {
        agent_id: Some("a7a11c2e22e29e67a"),
        ..parent()
    }
}

fn usage(input: u64) -> ReportedUsage {
    ReportedUsage {
        input,
        output: 1,
        cache_read: Some(0),
        cache_creation: 0,
    }
}

fn pending(
    store: &StageRouterStore,
    hints: &RouterContext<'_>,
    router: &StageRouterConfig,
    estimate: StageDecision,
    now: Instant,
) -> PendingPin {
    store
        .apply(MODEL, hints, router, |_| estimate, None, false, now)
        .pin
        .expect("a session turn earns a pin")
}

/// One admitted turn's recorder.
fn turn(
    store: &StageRouterStore,
    hints: &RouterContext<'_>,
    router: &StageRouterConfig,
    now: Instant,
) -> HistoryRecorder {
    let pin = pending(store, hints, router, capable(), now);
    store
        .commit(pin, now)
        .history
        .expect("a cache_aware pin keeps a history")
}

/// `(tier, input)` of every record the session's next turn could read.
fn read(
    store: &StageRouterStore,
    hints: &RouterContext<'_>,
    router: &StageRouterConfig,
    now: Instant,
) -> Option<Vec<(StageTier, u32)>> {
    let records = store.recorded_usage(MODEL, hints, router, now)?;
    Some(records.iter().map(|r| (r.tier, r.input)).collect())
}

/// Feeds one record per tier and returns the tiers left, oldest first.
fn tiers_after(tiers: impl IntoIterator<Item = StageTier>) -> Vec<StageTier> {
    let history = Arc::<UsageHistory>::default();
    for tier in tiers {
        HistoryRecorder::new(&history, tier).record(100, &usage(1));
        assert!(history.records().len() <= MAX_USAGE_RECORDS);
    }
    history.records().iter().map(|r| r.tier).collect()
}

/// Records of `target` that follow the other tier, after a first visit: what
/// the predictor calls a return.
fn returns(tiers: &[StageTier], target: StageTier) -> usize {
    let mut seen = false;
    let mut returns = 0;
    for (index, tier) in tiers.iter().enumerate() {
        if *tier == target {
            returns += usize::from(seen && tiers[index - 1] != target);
            seen = true;
        }
    }
    returns
}

#[test]
fn a_record_keeps_the_counts_and_an_unreported_cache_read_apart_from_zero() {
    let (history, recorder) = HistoryRecorder::standalone(Efficient);
    recorder.record(
        2048,
        &ReportedUsage {
            input: 10,
            output: 20,
            cache_read: Some(0),
            cache_creation: 40,
        },
    );
    recorder.record(
        usize::MAX,
        &ReportedUsage {
            input: u64::MAX,
            output: 1 << 40,
            cache_read: None,
            cache_creation: u64::MAX,
        },
    );
    assert_eq!(
        history.records(),
        [
            UsageRecord {
                tier: Efficient,
                prompt_bytes: 2048,
                input: 10,
                output: 20,
                cache_read: Some(0),
                cache_creation: 40,
                upstream: 0,
                after_gap: false,
            },
            UsageRecord {
                tier: Efficient,
                prompt_bytes: u32::MAX,
                input: u32::MAX,
                output: u32::MAX,
                cache_read: None,
                cache_creation: u32::MAX,
                upstream: 0,
                after_gap: false,
            },
        ]
    );
}

#[test]
fn a_record_is_marked_when_a_turn_before_it_has_none() {
    let history = Arc::<UsageHistory>::default();
    let turns: Vec<_> = (0..5)
        .map(|_| HistoryRecorder::new(&history, Capable))
        .collect();
    // Turn 1 first, twice, then 3 (2 is missing), 2 late, and 4.
    for turn in [0, 0, 2, 1, 3] {
        turns[turn].record(100, &usage(1));
    }
    let marked: Vec<_> = history.records().iter().map(|r| r.after_gap).collect();
    assert_eq!(marked, [false, false, true, true, false]);
    assert!(!history.snapshot().latest_recorded, "turn 5 is still out");
    turns[4].record(100, &usage(1));
    assert!(history.snapshot().latest_recorded);
}

#[test]
fn a_first_record_is_marked_once_a_late_one_is_placed_before_it() {
    let history = Arc::<UsageHistory>::default();
    let first = HistoryRecorder::new(&history, Capable);
    let second = HistoryRecorder::new(&history, Capable);
    second.record(100, &usage(2));
    assert!(!history.records()[0].after_gap);
    first.record(100, &usage(1));
    let marked: Vec<_> = history
        .records()
        .iter()
        .map(|r| (r.input, r.after_gap))
        .collect();
    assert_eq!(marked, [(1, true), (2, true)]);
}

#[test]
fn a_later_record_is_marked_once_a_late_one_is_placed_before_it() {
    let history = Arc::<UsageHistory>::default();
    HistoryRecorder::new(&history, Capable).record(100, &usage(1));
    let [a, b, c] = [3, 2, 4].map(|seq| HistoryRecorder::for_decision(&history, Capable, seq));
    let marked = || -> Vec<_> {
        history
            .records()
            .iter()
            .map(|r| (r.input, r.after_gap))
            .collect()
    };
    b.record(100, &usage(3));
    c.record(100, &usage(4));
    assert_eq!(marked(), [(1, false), (3, true), (4, false)]);
    a.record(100, &usage(2));
    assert_eq!(marked(), [(1, false), (3, true), (2, true), (4, true)]);
}

/// Turns 1, 2, 4, 3 report: turn 4 is last and turn 3 is its predecessor.
#[test]
fn a_late_reply_is_placed_at_its_turn() {
    let history = Arc::<UsageHistory>::default();
    let turns: Vec<_> = [Capable, Capable, Efficient, Capable]
        .into_iter()
        .map(|tier| HistoryRecorder::new(&history, tier))
        .collect();
    for turn in [1, 2, 4, 3] {
        turns[turn - 1].record(100, &usage(turn as u64));
    }
    let records: Vec<_> = history
        .records()
        .iter()
        .map(|r| (r.tier, r.input))
        .collect();
    assert_eq!(
        records,
        [(Capable, 1), (Capable, 2), (Efficient, 3), (Capable, 4)]
    );
}

/// A turn with no order against the late one does not hide an earlier one that
/// followed it in both orders.
#[test]
fn a_late_reply_precedes_every_turn_that_followed_it() {
    let history = Arc::<UsageHistory>::default();
    let [a, b, c] = [2, 3, 1].map(|seq| HistoryRecorder::for_decision(&history, Capable, seq));
    b.record(100, &usage(2));
    c.record(100, &usage(3));
    a.record(100, &usage(1));
    let inputs: Vec<_> = history.records().iter().map(|r| r.input).collect();
    assert_eq!(inputs, [1, 2, 3]);
}

#[test]
fn a_late_reply_keeps_its_place_in_a_full_history() {
    let history = Arc::<UsageHistory>::default();
    let turns = MAX_USAGE_RECORDS + 3;
    let recorders: Vec<_> = (0..turns)
        .map(|_| HistoryRecorder::new(&history, Capable))
        .collect();
    let record = |turn: usize| recorders[turn - 1].record(100, &usage(turn as u64));
    // The list is full and has evicted before the next to last turn reports.
    (1..=turns - 2).chain([turns, turns - 1]).for_each(record);
    let inputs: Vec<_> = history.records().iter().map(|r| r.input).collect();
    assert_eq!(inputs.len(), MAX_USAGE_RECORDS);
    assert!(inputs.is_sorted(), "{inputs:?}");
    assert_eq!(
        inputs[MAX_USAGE_RECORDS - 3..],
        [turns - 2, turns - 1, turns].map(|turn| turn as u32)
    );
}

#[test]
fn a_response_without_prompt_tokens_is_not_recorded_but_a_fully_cached_one_is() {
    let (history, recorder) = HistoryRecorder::standalone(Capable);
    recorder.record(100, &usage(0));
    assert_eq!(history.records(), []);
    recorder.record(
        100,
        &ReportedUsage {
            cache_read: Some(7),
            ..usage(0)
        },
    );
    assert_eq!(history.records().len(), 1);
}

#[test]
fn a_stay_far_longer_than_the_cap_keeps_the_other_tiers_returns() {
    let visits = [
        Efficient, Capable, Efficient, Efficient, Capable, Efficient, Capable,
    ];
    let before = returns(&visits, Efficient);
    assert_eq!(before, 2);
    let tiers = tiers_after(
        visits
            .into_iter()
            .chain(std::iter::repeat_n(Capable, MAX_USAGE_RECORDS * 10)),
    );
    assert_eq!(tiers.len(), MAX_USAGE_RECORDS);
    assert_eq!(returns(&tiers, Efficient), before);
    assert_eq!(returns(&tiers, Capable), returns(&visits, Capable));
}

#[test]
fn a_full_history_without_a_run_drops_the_oldest_record() {
    let alternating = |index: usize| [Capable, Efficient][index % 2];
    let tiers = tiers_after((0..MAX_USAGE_RECORDS * 3 + 1).map(alternating));
    // Oldest gone, order kept: the newest record is the last one fed.
    let expected: Vec<_> = (MAX_USAGE_RECORDS * 2 + 1..MAX_USAGE_RECORDS * 3 + 1)
        .map(alternating)
        .collect();
    assert_eq!(tiers, expected);
}

/// The tier with fewer records keeps its runs while the other has one to give.
#[test]
fn eviction_takes_from_the_tier_with_the_most_records() {
    let tiers = tiers_after(
        std::iter::repeat_n(Efficient, 10)
            .chain(std::iter::repeat_n(Capable, MAX_USAGE_RECORDS * 2)),
    );
    assert_eq!(tiers.len(), MAX_USAGE_RECORDS);
    assert_eq!(tiers.iter().filter(|tier| **tier == Efficient).count(), 10);
}

#[test]
fn a_session_accumulates_and_only_a_cache_aware_router_does() {
    let store = StageRouterStore::new();
    let now = Instant::now();
    let on = cache_aware();
    turn(&store, &parent(), &on, now).record(100, &usage(1));
    turn(&store, &parent(), &on, now + SECOND).record(100, &usage(2));
    assert_eq!(
        read(&store, &parent(), &on, now + SECOND),
        Some(vec![(Capable, 1), (Capable, 2)])
    );

    let off = StageRouterStore::new();
    let pin = pending(&off, &parent(), &router(), capable(), now);
    assert!(off.commit(pin, now).history.is_none());
    let pin = pending(&off, &parent(), &router(), capable(), now);
    assert!(off.commit(pin, now).history.is_none(), "nor a second turn");
    assert_eq!(read(&off, &parent(), &router(), now), None);
}

#[test]
fn a_child_agent_and_its_parent_keep_separate_histories() {
    let store = StageRouterStore::new();
    let router = cache_aware();
    let now = Instant::now();
    turn(&store, &parent(), &router, now).record(100, &usage(1));
    turn(&store, &child(), &router, now).record(100, &usage(2));
    assert_eq!(
        read(&store, &parent(), &router, now),
        Some(vec![(Capable, 1)])
    );
    assert_eq!(
        read(&store, &child(), &router, now),
        Some(vec![(Capable, 2)])
    );
}

/// Both turns decided before either wrote a pin. They share a history in either
/// commit order: the turn that loses the `seq` race still counts for the
/// session, under the tier that served it.
#[test]
fn concurrent_first_turns_share_one_history() {
    let router = cache_aware();
    let now = Instant::now();
    for older_first in [true, false] {
        let store = StageRouterStore::new();
        let older = pending(&store, &parent(), &router, capable(), now);
        let newer = pending(&store, &parent(), &router, efficient(0.9), now);
        let commit = |pin| store.commit(pin, now).history.unwrap();
        let (older, newer) = if older_first {
            let older = commit(older);
            (older, commit(newer))
        } else {
            let newer = commit(newer);
            (commit(older), newer)
        };
        older.record(100, &usage(1));
        newer.record(100, &usage(2));
        assert_eq!(
            read(&store, &parent(), &router, now),
            Some(vec![(Capable, 1), (Efficient, 2)]),
            "older first: {older_first}"
        );
    }
}

/// The recorded tier is the one a judge verdict left on the pin.
#[test]
fn a_judge_verdict_decides_the_recorded_tier() {
    let store = StageRouterStore::new();
    let router = cache_aware();
    let now = Instant::now();
    let mut pin = pending(&store, &parent(), &router, capable(), now);
    pin.set_tier(Efficient);
    let recorder = store.commit(pin, now).history.unwrap();
    recorder.record(100, &usage(1));
    assert_eq!(
        read(&store, &parent(), &router, now),
        Some(vec![(Efficient, 1)])
    );
}

/// Expired, with and without a new pin in its place. An unswept expired pin
/// still takes the record, so what this shows is that no turn ever reads it.
#[test]
fn a_response_that_outlives_its_pin_records_nothing() {
    let store = StageRouterStore::new();
    let router = cache_aware();
    let start = Instant::now();
    let live = start + Duration::from_secs(router.session_ttl_seconds);
    let expired = live + SECOND;

    let late = turn(&store, &parent(), &router, start);
    late.record(100, &usage(1));
    assert_eq!(
        read(&store, &parent(), &router, live),
        Some(vec![(Capable, 1)]),
        "the same recorder writes while its pin is live"
    );

    late.record(100, &usage(2));
    assert_eq!(read(&store, &parent(), &router, expired), None);

    let next = turn(&store, &parent(), &router, expired);
    late.record(100, &usage(3));
    assert_eq!(read(&store, &parent(), &router, expired), Some(vec![]));
    next.record(100, &usage(4));
    assert_eq!(
        read(&store, &parent(), &router, expired),
        Some(vec![(Capable, 4)])
    );
}

#[test]
fn a_changed_router_table_starts_a_new_history() {
    let store = StageRouterStore::new();
    let before = cache_aware();
    let after = StageRouterConfig {
        max_cache_penalty: Some(4.0),
        ..before.clone()
    };
    let now = Instant::now();
    let late = turn(&store, &parent(), &before, now);
    late.record(100, &usage(1));
    assert_eq!(
        read(&store, &parent(), &before, now),
        Some(vec![(Capable, 1)])
    );

    let stale = pending(&store, &parent(), &before, capable(), now);
    turn(&store, &parent(), &after, now);
    late.record(100, &usage(2));
    assert_eq!(read(&store, &parent(), &after, now), Some(vec![]));
    assert!(
        store.commit(stale, now).history.is_none(),
        "a turn decided under the old table finds no live pin to join"
    );
}

#[test]
fn an_evicted_pin_takes_its_history_with_it() {
    let store = StageRouterStore::new();
    let router = cache_aware();
    let now = Instant::now();
    let late = turn(&store, &parent(), &router, now);
    late.record(100, &usage(1));
    assert_eq!(
        read(&store, &parent(), &router, now),
        Some(vec![(Capable, 1)])
    );

    for index in 0..MAX_TRACKED_SESSIONS {
        let session = format!("session-{index}");
        turn(
            &store,
            &RouterContext::session(Some(&session)),
            &router,
            now,
        );
    }
    assert_eq!(read(&store, &parent(), &router, now), None);
    turn(&store, &parent(), &router, now);
    late.record(100, &usage(2));
    assert_eq!(read(&store, &parent(), &router, now), Some(vec![]));
}

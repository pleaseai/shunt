//! The estimate and the comparison on their own. How a blocked move behaves is
//! `store/cache_stay_tests.rs`.
//!
//! Non-vacuity: add the cache counts to `input_tokens` in `observed` and
//! `counts_survive_the_round_trip_through_the_predictor` goes red; read an
//! unreported cache count as zero and
//! `an_unreported_cache_read_is_no_evidence_and_a_zero_is` goes red; drop the
//! tolerance and `rounding_does_not_block_a_move_at_the_limit` goes red.

use super::*;
use StageTier::{Capable, Efficient};

/// Bytes of every recorded prompt; one byte in four is a token.
const BYTES: u32 = 4000;
const TOKENS: u32 = 1000;

fn call(tier: StageTier, cache_read: Option<u32>) -> UsageRecord {
    UsageRecord {
        tier,
        prompt_bytes: BYTES,
        input: TOKENS - cache_read.unwrap_or(0),
        output: 0,
        cache_read,
        cache_creation: 0,
        upstream: 0,
        after_gap: false,
    }
}

/// A session on the efficient tier that reads its whole prompt from cache on
/// every stay, and `back` tokens of it on every return.
fn history(back: Option<u32>) -> Vec<UsageRecord> {
    let mut records = Vec::new();
    for _ in 0..3 {
        records.push(call(Efficient, back));
        records.push(call(Capable, back));
    }
    for _ in 0..3 {
        records.push(call(Efficient, Some(TOKENS)));
    }
    records
}

fn rates(input: f64, cache_read: f64) -> Rates {
    Rates::from_usd_per_million(input, 0.0, cache_read, 0.0)
}

/// The cost of moving [`history`]'s session up, at the given rates.
fn moving_up(records: &[UsageRecord], current: Rates, destination: Rates) -> Option<NextCall> {
    NextCall::estimate(
        records,
        BYTES.into(),
        (Efficient, &current),
        (Capable, &destination),
    )
}

/// AC-001, AC-002: the penalty here is exactly 3, since the destination reads
/// at a third of its input price and would lose the whole cache.
#[test]
fn a_move_is_blocked_above_the_limit_and_not_at_it() {
    let costs = moving_up(&history(Some(0)), rates(1.0, 0.1), rates(3.0, 1.0)).unwrap();
    assert_eq!(costs.switch, 3.0 * costs.same_usage);
    assert!(costs.exceeds(2.5));
    assert!(costs.exceeds(2.999));
    assert!(!costs.exceeds(3.0));
    assert!(!costs.exceeds(3.001));
}

/// AC-003: the same tokens and the same penalty of 3; only the price of staying
/// differs.
#[test]
fn a_move_that_costs_no_more_than_staying_is_never_blocked() {
    let up = |stay| moving_up(&history(Some(0)), rates(1.0, stay), rates(3.0, 1.0)).unwrap();
    assert!(up(2.9).exceeds(1.0));
    let equal = up(3.0);
    assert_eq!(equal.stay, equal.switch);
    assert!(!equal.exceeds(1.0));
    assert!(!up(4.0).exceeds(1.0));
}

#[test]
fn rounding_does_not_block_a_move_at_the_limit() {
    let mut inexact = 0;
    for tens in 1..1000_u32 {
        let same_usage = f64::from(tens * 10);
        let costs = NextCall {
            stay: 0.0,
            switch: f64::from(tens * 23),
            same_usage,
            includes_output: true,
        };
        inexact += u32::from(2.3 * same_usage < costs.switch);
        assert!(!costs.exceeds(2.3), "{costs:?}");
        assert!(costs.exceeds(2.2999), "{costs:?}");
    }
    assert!(inexact > 0, "no case needed the tolerance");
}

/// A free destination has nothing to divide by, and a free current model does
/// not make every move too dear.
#[test]
fn free_models_give_finite_costs() {
    let free = Rates::default();
    let to_free = moving_up(&history(Some(0)), rates(1.0, 0.1), free).unwrap();
    assert_eq!((to_free.switch, to_free.same_usage), (0.0, 0.0));
    assert!(!to_free.exceeds(1.0));

    let from_free = moving_up(&history(Some(0)), free, rates(3.0, 1.0)).unwrap();
    assert_eq!(from_free.stay, 0.0);
    assert!(!from_free.exceeds(3.0));
    assert!(from_free.exceeds(2.5));
}

/// Without a cache on either side a move loses nothing: the penalty is 1.
#[test]
fn a_history_without_cache_reads_never_blocks() {
    let uncached: Vec<_> = history(Some(0))
        .iter()
        .map(|record| call(record.tier, Some(0)))
        .collect();
    let costs = moving_up(&uncached, rates(1.0, 0.1), rates(3.0, 1.0)).unwrap();
    assert_eq!(costs.switch, costs.same_usage);
    assert!(!costs.exceeds(1.0));
}

/// Each count has a rate of its own, so a count that lands in the wrong bucket
/// on the way in or out changes the bill.
#[test]
fn counts_survive_the_round_trip_through_the_predictor() {
    let served = UsageRecord {
        tier: Efficient,
        prompt_bytes: BYTES,
        input: 100,
        output: 50,
        cache_read: Some(700),
        cache_creation: 200,
        upstream: 0,
        after_gap: false,
    };
    let session = session(&[served; 3]).unwrap();
    let predicted = |bytes: u32| {
        let next = session.predict_usage(None, &tier_id(Efficient), bytes.into());
        billed(&next.unwrap().usage(true))
    };
    let billed = pricing::Usage {
        input_tokens: 100,
        output_tokens: 50,
        cache_read_input_tokens: 700,
        cache_creation_input_tokens: 200,
    };
    assert_eq!(predicted(BYTES), billed);
    assert_eq!(
        predicted(2 * BYTES),
        pricing::Usage {
            input_tokens: 200,
            output_tokens: 50,
            cache_read_input_tokens: 1400,
            cache_creation_input_tokens: 400,
        }
    );
}

#[test]
fn a_record_after_a_gap_keeps_its_size_and_gives_no_cache_evidence() {
    let after_gap = UsageRecord {
        after_gap: true,
        cache_creation: 200,
        ..call(Efficient, Some(700))
    };
    let usage = observed(&after_gap);
    assert_eq!(usage.input_tokens, Some(u64::from(TOKENS) + 200));
    assert_eq!(usage.cached_input_tokens(), None);
    assert_eq!(usage.cache_creation_input_tokens(), None);

    let marked: Vec<_> = history(Some(0))
        .into_iter()
        .map(|record| UsageRecord {
            after_gap: true,
            ..record
        })
        .collect();
    assert!(moving_up(&marked, rates(1.0, 0.1), rates(3.0, 1.0)).is_none());
}

#[test]
fn an_unreported_cache_read_is_no_evidence_and_a_zero_is() {
    let up = |back| moving_up(&history(back), rates(1.0, 0.1), rates(3.0, 1.0));
    assert!(up(None).is_none());
    assert!(up(Some(0)).is_some());
}

/// Two returns to the destination are the least the predictor accepts, and it
/// does not count the first visit as one.
#[test]
fn a_short_history_gives_no_estimate() {
    let full = history(Some(0));
    let up = |records: &[UsageRecord]| moving_up(records, rates(1.0, 0.1), rates(3.0, 1.0));
    assert!(up(&full).is_some());
    assert!(up(&full[2..]).is_none(), "one return to the destination");
    assert!(up(&full[..7]).is_none(), "no stay on the current tier");
}

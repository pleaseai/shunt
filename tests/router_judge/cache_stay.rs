//! The `cache_aware` check on a judge's verdict, end to end (issue #941). The
//! usage history is built from served replies, as in
//! `tests/stage_router/cache_stay.rs`.
//!
//! A blocked verdict is repeated under a limit no move can exceed, which is the
//! only difference between the two sessions.
//!
//! Non-vacuity: drop the check from the verdict branch of `proxy::failover`, or
//! swap the two tiers it compares, and
//! `a_verdict_that_loses_the_cache_is_served_by_the_current_tier` goes red on
//! the upstream that was hit; move the pin to the verdict's tier anyway and it
//! goes red on the turn after; block every verdict and
//! `a_verdict_within_the_limit_moves_the_session` goes red.

use shunt::config::StageRouterPicker;

use super::cache_support::{
    calls, served, writing_messages, Counters, Served, Upstreams, CAPABLE_MODEL, EFFICIENT_MODEL,
    LIMIT, NO_LIMIT,
};
use super::judge_harness::{alias, TestGateway};
use super::*;

/// A judge is asked only on a turn that falls to the picker's default, so its
/// verdict can only move a session away from that tier.
#[derive(Clone, Copy, Debug)]
struct Direction {
    picker: StageRouterPicker,
    /// Settle the session on the picker's tier, and take it off again.
    last: fn() -> Value,
    other: fn() -> Value,
    /// The verdict for the other tier.
    p_solve: f64,
    current: &'static str,
    target: &'static str,
    destination: &'static str,
}

const UP: Direction = Direction {
    picker: StageRouterPicker::EfficientFirst,
    last: writing_messages,
    other: decisive_messages,
    p_solve: 0.1,
    current: EFFICIENT_MODEL,
    target: "efficient-alias",
    destination: CAPABLE_MODEL,
};

const DOWN: Direction = Direction {
    picker: StageRouterPicker::CapableFirst,
    last: decisive_messages,
    other: writing_messages,
    p_solve: 0.9,
    current: CAPABLE_MODEL,
    target: "capable-alias",
    destination: EFFICIENT_MODEL,
};

struct Session {
    gateway: TestGateway,
    upstreams: Upstreams,
    judge: MockServer,
}

impl Session {
    /// A gateway whose router blocks a move above `limit` and may ask its judge
    /// once per session.
    async fn start(limit: f64, direction: Direction) -> Self {
        let upstreams = Upstreams::start().await;
        let judge = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/messages"))
            .respond_with(verdict(direction.p_solve))
            .mount(&judge)
            .await;
        let config = driven_config_with(
            &upstreams.capable,
            &upstreams.efficient,
            judge.uri(),
            |config| {
                let Some(RouterConfig::StageRouter(router)) = &mut config.models[0].router else {
                    panic!("the first entry carries the stage router");
                };
                router.picker = direction.picker;
                router.min_dwell_turns = 1;
                router.cache_aware = true;
                router.max_cache_penalty = Some(limit);
                config.models[1] = alias("capable-alias", "capable", CAPABLE_MODEL);
                config.models[2] = alias("efficient-alias", "efficient", EFFICIENT_MODEL);
            },
        );
        Self {
            gateway: start_gateway(config).await,
            upstreams,
            judge,
        }
    }

    /// A session with enough history on both tiers to estimate from, on the
    /// picker's tier. The signals decided every turn, so the judge is unasked.
    async fn settled(limit: f64, direction: Direction) -> Self {
        let session = Self::start(limit, direction).await;
        let Direction { last, other, .. } = direction;
        for messages in [
            last, other, last, other, last, other, last, last, last, last,
        ] {
            let moved = session.turn(messages()).await;
            assert_ne!(moved.source, "cache_stay", "settling is never blocked");
        }
        assert_eq!(session.judge_calls().await, 0);
        session
    }

    async fn turn(&self, messages: Value) -> Served {
        self.upstreams
            .served_by(post(&self.gateway, messages))
            .await
    }

    async fn judge_calls(&self) -> usize {
        self.judge.received_requests().await.unwrap().len()
    }
}

/// One failed read: the scorer leaves it to the judge.
fn undecided() -> Value {
    calls(1, "Read", true)
}

/// AC-004.
#[test]
fn a_verdict_that_loses_the_cache_is_served_by_the_current_tier() {
    if !can_bind_loopback() {
        return;
    }
    Counters::observe(|counters| async move {
        let _env = env().await;
        for direction in [UP, DOWN] {
            let session = Session::settled(LIMIT, direction).await;
            counters.take("shunt.router.decisions");

            let kept = session.turn(undecided()).await;
            assert_eq!(kept, served(direction.current, "cache_stay"));
            assert_eq!(session.judge_calls().await, 1);
            let decisions = counters.take("shunt.router.decisions");
            assert_eq!(decisions.len(), 1, "{decisions:?}");
            assert_eq!(decisions[0]["source"], "cache_stay");
            assert_eq!(decisions[0]["target"], direction.target);

            // The pin still names the picker's tier: a pin on the other one
            // would answer `sticky`. The blocked verdict also spent the
            // session's one judge call.
            let next = session.turn(undecided()).await;
            assert_eq!(next, served(direction.current, "fall_open"));
            assert_eq!(session.judge_calls().await, 1);
        }
    });
}

#[test]
fn a_blocked_verdict_is_counted_as_a_judge_call_and_not_as_a_flip() {
    if !can_bind_loopback() {
        return;
    }
    Counters::observe(|counters| async move {
        let _env = env().await;
        let session = Session::settled(LIMIT, UP).await;
        counters.take("shunt.router.judge_calls");
        let kept = session.turn(undecided()).await;
        assert_eq!(kept, served(EFFICIENT_MODEL, "cache_stay"));
        let asked = counters.take("shunt.router.judge_calls");
        assert_eq!(asked.len(), 1, "{asked:?}");
        assert_eq!(asked[0]["outcome"], "decided");

        let session = Session::settled(LIMIT, UP).await;
        counters.take("shunt.stage_router.flips");
        let kept = session.turn(undecided()).await;
        assert_eq!(kept, served(EFFICIENT_MODEL, "cache_stay"));
        assert_eq!(counters.take("shunt.stage_router.flips").len(), 0);

        let session = Session::settled(NO_LIMIT, UP).await;
        counters.take("shunt.stage_router.flips");
        session.turn(undecided()).await;
        assert_eq!(counters.take("shunt.stage_router.flips").len(), 1);
    });
}

#[tokio::test]
async fn a_verdict_within_the_limit_moves_the_session() {
    if !can_bind_loopback() {
        return;
    }
    let _env = env().await;
    for direction in [UP, DOWN] {
        let session = Session::settled(NO_LIMIT, direction).await;
        let moved = session.turn(undecided()).await;
        assert_eq!(moved, served(direction.destination, "llm-classifier"));
        let next = session.turn(undecided()).await;
        assert_eq!(next, served(direction.destination, "sticky"));
        assert_eq!(session.judge_calls().await, 1);
    }
}

/// A session's first turn has no pin and so no cache to lose.
#[tokio::test]
async fn a_verdict_on_a_first_turn_is_followed() {
    if !can_bind_loopback() {
        return;
    }
    let _env = env().await;
    let session = Session::start(LIMIT, UP).await;
    let moved = session.turn(undecided()).await;
    assert_eq!(moved, served(CAPABLE_MODEL, "llm-classifier"));
}

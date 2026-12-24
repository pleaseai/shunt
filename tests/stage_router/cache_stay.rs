//! The `cache_aware` check of a stage router, end to end: the usage history is
//! built from served replies, the mock upstreams keep a prompt cache per model,
//! and the prices are the list prices of the two models.
//!
//! Every blocked turn is repeated under a limit no move can exceed, which is
//! the only difference between the two sessions.
//!
//! Non-vacuity: drop the `cache_aware` check from `resolve` and
//! `a_move_that_loses_the_cache_is_served_by_the_current_tier` goes red on the
//! upstream that was hit; let a hard signal reach it and
//! `a_critical_error_still_reaches_the_capable_upstream` goes red.

use shunt::config::HandoffNotesConfig;

use super::cache_support::{
    calls, served, writing_messages, Counters, Served, Upstreams, CAPABLE_MODEL, EFFICIENT_MODEL,
    LIMIT, NO_LIMIT,
};
use super::*;

const NOTE: &str = "The previous model was stalling.";

struct Session {
    gateway: TestGateway,
    upstreams: Upstreams,
}

impl Session {
    /// A gateway whose router blocks a move above `limit`.
    async fn start(limit: f64) -> Self {
        let upstreams = Upstreams::start().await;
        let mut config = router_config(&upstreams.capable, &upstreams.efficient);
        let Some(RouterConfig::StageRouter(router)) = &mut config.models[0].router else {
            panic!("the first entry carries the stage router");
        };
        router.min_dwell_turns = 1;
        router.cache_aware = true;
        router.max_cache_penalty = Some(limit);
        router.handoff_notes = Some(HandoffNotesConfig {
            escalation_note: NOTE.to_string(),
            deescalation_note: Some(NOTE.to_string()),
            only_on_wrong_signal_escalation: true,
        });
        config.models[1] = tier_alias("capable-alias", "capable", CAPABLE_MODEL);
        config.models[2] = tier_alias("efficient-alias", "efficient", EFFICIENT_MODEL);
        let config = config.validate().expect("the config is well formed");
        Self {
            gateway: start_gateway(config).await,
            upstreams,
        }
    }

    /// Moves the session between the tiers until each has been returned to
    /// twice, then stays on the tier `last` asks for.
    async fn settled(limit: f64, last: fn() -> Value, other: fn() -> Value) -> Self {
        let session = Self::start(limit).await;
        for messages in [
            last, other, last, other, last, other, last, last, last, last,
        ] {
            let moved = session.turn(messages()).await;
            assert_ne!(moved.source, "cache_stay", "settling is never blocked");
        }
        session
    }

    async fn turn(&self, messages: Value) -> Served {
        self.send("/v1/messages", messages).await
    }

    async fn send(&self, path: &str, messages: Value) -> Served {
        self.upstreams
            .served_by(post_to(&self.gateway, path, messages))
            .await
    }

    /// Whether the last request `upstream` was sent carries the handoff note.
    async fn last_has_note(upstream: &MockServer) -> bool {
        let requests = upstream.received_requests().await.unwrap();
        let body: Value = serde_json::from_slice(&requests.last().unwrap().body).unwrap();
        body.get("system")
            .is_some_and(|system| system.to_string().contains(NOTE))
    }
}

/// Reads without producing anything, the last one failed: the scorer, not a
/// hard signal, asks for the capable tier.
fn stalled_messages() -> Value {
    calls(4, "Read", true)
}

#[test]
fn a_move_that_loses_the_cache_is_served_by_the_current_tier() {
    if !can_bind_loopback() {
        return;
    }
    let _env = common::set_env_blocking(&[]);
    Counters::observe(|counters| async move {
        let up = (
            writing_messages as fn() -> Value,
            erroring_messages as fn() -> Value,
            stalled_messages as fn() -> Value,
            (EFFICIENT_MODEL, "efficient-alias"),
            CAPABLE_MODEL,
        );
        let down = (
            erroring_messages as fn() -> Value,
            writing_messages as fn() -> Value,
            writing_messages as fn() -> Value,
            (CAPABLE_MODEL, "capable-alias"),
            EFFICIENT_MODEL,
        );
        for (last, other, moving, (current, target), destination) in [up, down] {
            let session = Session::settled(LIMIT, last, other).await;
            counters.take("shunt.router.decisions");
            assert_eq!(
                session.turn(moving()).await,
                served(current, "cache_stay"),
                "from {current}"
            );
            let decisions = counters.take("shunt.router.decisions");
            assert_eq!(decisions.len(), 1, "{decisions:?}");
            assert_eq!(decisions[0]["source"], "cache_stay");
            assert_eq!(decisions[0]["target"], target);

            let session = Session::settled(NO_LIMIT, last, other).await;
            assert_eq!(
                session.turn(moving()).await,
                served(destination, "dimensions"),
                "from {current} without a limit"
            );
        }
    });
}

/// AC-013 and the flip counter, beside a move that does both.
#[test]
fn a_blocked_move_adds_no_note_and_counts_no_flip() {
    if !can_bind_loopback() {
        return;
    }
    let _env = common::set_env_blocking(&[]);
    Counters::observe(|counters| async move {
        let flips = || counters.take("shunt.stage_router.flips").len();

        let session = Session::settled(LIMIT, writing_messages, erroring_messages).await;
        assert!(flips() > 0, "settling moved the session");
        let blocked = session.turn(stalled_messages()).await;
        assert_eq!(blocked, served(EFFICIENT_MODEL, "cache_stay"));
        assert!(!Session::last_has_note(&session.upstreams.efficient).await);
        assert_eq!(flips(), 0);

        let session = Session::settled(NO_LIMIT, writing_messages, erroring_messages).await;
        flips();
        let moved = session.turn(stalled_messages()).await;
        assert_eq!(moved, served(CAPABLE_MODEL, "dimensions"));
        assert!(Session::last_has_note(&session.upstreams.capable).await);
        assert_eq!(flips(), 1);
    });
}

/// AC-005, on the session that blocks the same move when the scorer asks.
#[tokio::test]
async fn a_critical_error_still_reaches_the_capable_upstream() {
    if !can_bind_loopback() {
        return;
    }
    let _env = common::env_lock().await;
    let session = Session::settled(LIMIT, writing_messages, erroring_messages).await;
    let blocked = session.turn(stalled_messages()).await;
    assert_eq!(blocked, served(EFFICIENT_MODEL, "cache_stay"));
    let forced = session.turn(erroring_messages()).await;
    assert_eq!(forced, served(CAPABLE_MODEL, "override"));
}

#[tokio::test]
async fn a_token_count_reaches_the_upstream_of_the_real_turn() {
    if !can_bind_loopback() {
        return;
    }
    let _env = common::env_lock().await;
    for (limit, model) in [(LIMIT, EFFICIENT_MODEL), (NO_LIMIT, CAPABLE_MODEL)] {
        let session = Session::settled(limit, writing_messages, erroring_messages).await;
        for path in ["/v1/messages/count_tokens", "/v1/messages"] {
            let answered = session.send(path, stalled_messages()).await;
            assert_eq!(answered.model, model, "{path} at a limit of {limit}");
        }
    }
}

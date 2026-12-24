//! What the check does around requests that are no turn of the conversation,
//! and around an upstream that dispatch is skipping.

use std::{collections::BTreeMap, time::Duration};

use super::*;
use crate::config::{AuthMode, ModelConfig};

/// The pin routing parks for an auto-mode classifier request of the session.
fn classifier_pin(session: &Session) -> PendingPin {
    let request = json!({
        "system": [{"type": "text",
            "text": "You are a security monitor for autonomous AI coding agents."}],
        "messages": [{"role": "user", "content": "is this safe?"}],
    });
    let mut headers = HeaderMap::new();
    headers.insert("x-claude-code-session-id", SESSION.parse().unwrap());
    let context = StageContext {
        store: &session.store,
        request: &request,
        prompt_bytes: BYTES,
        prices: &session.prices,
        skips: &session.skips,
        headers: &headers,
        read_only: false,
        now: session.now,
        pending: Default::default(),
        decided: Default::default(),
        consult: Default::default(),
        drive_prefill: Default::default(),
        probe: Default::default(),
    };
    select(&session.config, &session.router, MODEL, Some(&context));
    context.pending.take().expect("a session turn earns a pin")
}

#[test]
fn a_classifier_request_takes_no_turn_of_the_history() {
    let session = Session::on_efficient(|_| {});
    let records = session.records(&parent());

    let pin = classifier_pin(&session);
    assert!(session.store.commit(pin, session.now).history.is_none());
    assert_eq!(session.records(&parent()), records);
    assert_eq!(session.next(capable()), (Efficient, StageSource::CacheStay));

    session.serve(&parent(), efficient(0.9), true);
    assert!(session.records(&parent()).iter().all(|r| !r.after_gap));
    assert_eq!(session.next(capable()), (Efficient, StageSource::CacheStay));
}

#[test]
fn a_superseded_classifier_request_takes_no_turn_either() {
    let session = Session::on_efficient(|_| {});

    let pin = classifier_pin(&session);
    session.serve(&parent(), efficient(0.9), true);
    assert!(session.store.commit(pin, session.now).history.is_none());
    assert_eq!(session.next(capable()), (Efficient, StageSource::CacheStay));
}

/// A settled session whose tiers start with different upstreams and share the
/// second one.
fn chained() -> Session {
    let mut session = Session::new(|_| {});
    let mut provider = session.config.providers["anthropic"].clone();
    provider.auth = AuthMode::ApiKey;
    for name in ["capable-first", "efficient-first", "second"] {
        session
            .config
            .providers
            .insert(name.to_string(), provider.clone());
    }
    for (target, first) in [
        (&session.router.capable_target, "capable-first"),
        (&session.router.efficient_target, "efficient-first"),
    ] {
        session.config.models.push(ModelConfig {
            id: target.clone(),
            display_name: None,
            upstream_model: Some(BTreeMap::from([
                (first.to_string(), target.clone()),
                ("second".to_string(), target.clone()),
            ])),
            router: None,
            stage_router: None,
            subagents: None,
        });
    }
    session.config.upstream_order = ["capable-first", "efficient-first", "second"]
        .map(str::to_string)
        .to_vec();
    session.settle(&parent(), Efficient);
    session
}

#[test]
fn a_tier_whose_first_upstream_is_skipped_gets_no_opinion() {
    let next_after_skipping = |upstreams: &[&str]| {
        let session = chained();
        for upstream in upstreams {
            session.skips.record(upstream, Duration::from_secs(60));
        }
        session.next(capable())
    };
    let blocked = (Efficient, StageSource::CacheStay);
    assert_eq!(next_after_skipping(&[]), blocked);
    // The destination's first upstream, then the current tier's.
    assert_eq!(next_after_skipping(&["capable-first"]), (Capable, SCORED));
    assert_eq!(next_after_skipping(&["efficient-first"]), (Capable, SCORED));
    // Every member skipped: dispatch keeps the configured chain.
    assert_eq!(
        next_after_skipping(&["capable-first", "efficient-first", "second"]),
        blocked
    );
}

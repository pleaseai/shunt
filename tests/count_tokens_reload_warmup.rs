//! A config reload that adds the first local-counting provider loads the
//! tiktoken vocab, so the first turn after it does not pay the cold load (#823).
//!
//! The encoder is a process-wide `OnceLock`, so this file holds exactly one
//! test, as `count_tokens_warmup.rs` does.

mod common;

use shunt::{
    config::{Config, CountTokens, ProviderKind},
    count_tokens::encoder_is_loaded,
    reload::reload,
    server,
};

#[tokio::test]
async fn reload_loads_the_encoder_when_a_provider_starts_counting_locally() {
    // Building and loading a config both read the environment.
    let _vars = common::env_lock().await;
    assert!(
        !encoder_is_loaded(),
        "the encoder must start cold, or the assertions below prove nothing"
    );

    let mut opted_out = Config::default();
    for provider in opted_out.providers.values_mut() {
        if provider.kind != ProviderKind::Anthropic {
            provider.count_tokens = CountTokens::Estimate;
        }
    }
    let (_router, shared, _state) = server::build_router(opted_out).unwrap();
    assert!(
        !encoder_is_loaded(),
        "no provider counts locally, so startup must not load the vocab"
    );

    let dir = std::env::temp_dir().join(format!("shunt-reload-warmup-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("shunt.toml");

    // A refused reload keeps the running config, so it must not load the vocab.
    std::fs::write(&path, "[server]\nbind = \"not-an-address\"\n").unwrap();
    reload(&shared, Some(&path)).expect_err("an invalid bind must be refused");
    assert!(
        !encoder_is_loaded(),
        "a refused reload must not load the vocab"
    );

    std::fs::write(&path, "[providers.codex]\ncount_tokens = \"tiktoken\"\n").unwrap();
    reload(&shared, Some(&path)).expect("valid reload succeeds");
    assert!(
        encoder_is_loaded(),
        "reload must load the vocab when a provider counts tokens locally"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

# Plan: Use a decision model as the routing judge

> Track: decision-model-judge-20261223
> Spec: [spec.md](./spec.md)

## Overview

- **Source**: /please:plan
- **Track**: decision-model-judge-20261223
- **Issue**: #943
- **Created**: 2026-12-23
- **Approach**: a new `[decision_models.<name>]` table that only judges can reference, an optional `decision` settings table on the two entries that accept it, and a separate serving path for libsy's `Call::Decision` that reuses the existing judge limits, labels, and spend recording
- **Plan Depth**: standard
- **Planned At**: 1221cab

## Context

### Problem

libsy 0.5.0 already builds the question, applies the cutoff, and falls back on a failed call. shunt rejects the resulting `Call::Decision` in `model_call`. What is missing is the registration, the settings, and the System One client, which no published crate contains. The upstream client to match is `crates/libsy-llm-client/src/system_one.rs` in NVIDIA-NeMo/Switchyard at `v0.5.0`.

Four facts shape the work:

- An id that matches no route resolves to `server.default_provider`. A decision model must therefore be recognized before any judge id is resolved, or shunt would treat it as a chat model.
- `base_threshold` is a required number and `threshold_step` and `max_output_tokens` carry defaults, so shunt cannot tell today whether an operator wrote them.
- libsy reports a decision verdict under a label that shunt's evidence mapping does not know.
- libsy's default cutoff is 0.6 on both routers. shunt has to set 0.92 on a composite router.

### Non-Goals

Considered and not built:

- A `format` key: this version supports only System One. Upstream also has an OpenAI Decisions client, and the key can be added later with System One as its default.
- A special error for a client that requests a decision model by name: it is handled as any unknown name, without calling the decision service.
- An image limit for a composite router's judge: a service that rejects images causes the normal fallback. The documentation says so.
- An input estimate for a reply without usage: the existing reply-size estimate applies and usually bills too little. The documentation says so.

### STOP Conditions

- The provider's reference or a real reply contradicts the System One format in the upstream client: stop before relying on the mock. A real call costs money and needs the user's consent.

## Architecture Decision

**Registration.** `[decision_models.<name>]` has three required keys: `endpoint`, `api_key_env`, and `model`. The endpoint is HTTPS, or HTTP on loopback, without credentials in the URL. The name may not equal a `[[models]]` id, a `[[routes]]` model, or a provider name. Rejected: a provider kind, which would make the model routable and touch every adapter match; a `[[models]]` field, which would list it to clients; and upstream's pair of client and target tables, which describes one thing twice.

**Settings.** An optional `decision` table holds `cutoff`, `instructions`, `choices`, and `apply_cutoff_to`. It sits at `[models.router.decision]` on a capability classifier and at `[models.router.classifier.decision]` on a composite router, where upstream has it. The kind of the named judge decides which settings are legal, not the presence of the table. `base_threshold`, `threshold_step`, and `max_output_tokens` become optional in the type, so that a written value can be told from a default. `base_threshold` stays required for a chat-model judge, and the other two keep today's defaults there. `choices` is an array of `{ id, description }` tables, as it is upstream. Rejected: settings on the registration, because the two routers have different defaults.

```toml
[decision_models.decide]
endpoint = "https://openrouter.ai/api/alpha/decisions"
api_key_env = "DECISION_API_KEY"
model = "inception/mercury-decide:free"

# composite: [models.router.classifier] has target = "decide"
[models.router.classifier.decision]
cutoff = 0.92
```

**Admission.** A decision judge counts as a target that uses a gateway credential. An entry whose answering targets all pass the caller's credential through therefore still demands gateway authentication, and the caller has a spend account.

**Serving.** The call uses its own HTTP client, which follows no redirects, and headers built from scratch. It reads its key directly from the named variable, because the shared key lookup can fall back to a stored Codex login. One deadline covers the request and the body. Failures use the existing judge outcome labels. Rejected: the shared HTTP client, which follows redirects.

**Spend.** The call is billed through the existing recorder with the decision model's name as the upstream, so an operator prices it with a `[[server.spend.pricing.overrides]]` row. A model without a row is billed at the existing rate for unknown models.

This extends ADR-0005, which says that targets are public model ids and that shunt's providers are its only client layer. The ADR gets a dated amendment.

## Tasks

- [x] T001 Register a decision model that only a supported judge can name (file: src/config/decision_model.rs) [FR-1, FR-2, AC-017, AC-018, AC-021]
  Validation: a configuration with a decision model as the judge of a composite router or a capability classifier, and no `base_threshold`, passes `shunt check`, while a chat-model judge without `base_threshold` still fails the load. Naming it as an answering target or as any other judge fails the load, as does an unsafe endpoint or a name already in use, and each error names the setting. The model is absent from `/v1/models`, a judge written with a `[1m]` suffix is still recognized, and the load logs no warning that the judge falls back to the default provider.
  Method: `cargo test --all-features config::` plus the `/v1/models` integration test
- [x] T002 Accept decision settings and reject conflicting ones (file: src/config/router/validate.rs) (depends on T001) [FR-5, FR-9, NFR-1, AC-014, AC-015, AC-016]
  Validation: AC-014, AC-015, and AC-016 each fail the load with an error that names the setting, and a configuration that uses only chat-model judges loads to the same values as before.
  Method: `cargo test --all-features config::router`
- [x] T003 Route a capability classifier turn by the decision model's probability (file: src/routing/serve/decision.rs) (depends on T002) [FR-3, FR-4, FR-6, NFR-1, NFR-2, NFR-3, AC-001, AC-002, AC-003, AC-004, AC-007, AC-009, AC-010]
  Validation: AC-001 to AC-004, AC-007, AC-009, and AC-010 hold against a mock service. The service receives only its own key, a redirect target receives nothing, and an unset key causes the fallback instead of using another stored credential. A turn or token count without gateway authentication makes no decision call. A chat-model judge receives the same request as before.
  Method: `cargo test --all-features --test driven_lane`
  STOP: the System One format in the upstream client differs from the provider's published reference.
- [x] T004 Hold decision calls to the entry's judge limits (file: src/routing/serve/decision.rs) (depends on T003) [FR-7, AC-008, AC-012]
  Validation: AC-008 and AC-012 hold, including a service that sends headers and then stalls. A reply over `judge_max_response_bytes` causes the fallback, and each case appears in the judge metrics under its own outcome.
  Method: `cargo test --all-features --test driven_lane`
- [x] T005 Set a composite router's fallback tier from the decision model (file: src/routing/driven/build.rs) (depends on T003) [FR-2, FR-3, FR-4, FR-6, AC-005, AC-006, AC-011]
  Validation: AC-005, AC-006, and AC-011 hold, and a turn the decision model settled reports its tier and source the way a turn settled by a chat-model judge does. A reload that switches the judge between the two kinds takes effect on the next turn.
  Method: `cargo test --all-features --test driven_lane`
- [x] T006 Charge decision calls to the caller at the configured price (file: src/config.rs) (depends on T003) [FR-8, AC-013]
  Validation: AC-013 holds with a pricing override that names the decision model, that row loads without the unused-row warning, and a reply without usage is billed by the existing reply-size estimate.
  Method: `cargo test --all-features` for the spend and pricing tests
- [x] T007 Document decision judges in every maintained language (file: site/src/content/docs/guides/llm-classifier.mdx) (depends on T004, T005, T006) [FR-10, AC-019, AC-020]
  Validation: the classifier and composite guides, the configuration reference, `docs/routing-algorithms.md`, the root README, and the ADR-0005 amendment match the shipped keys, defaults, and limits, and AC-019 and AC-020 hold in English, Korean, Japanese, and Chinese. The TOML examples pass `shunt check`, and the site builds.
  Method: site build, `shunt check` on the examples, and a comparison of the four language versions

## Key Files

### Create

- `src/config/decision_model.rs`
- `src/routing/serve/decision.rs`
- `tests/driven_lane/decision_judge.rs`

### Modify

- `src/config.rs`
- `src/config/router/classifier.rs`
- `src/config/router/composite.rs`
- `src/config/router/validate.rs`
- `src/routing/envelope.rs`
- `src/routing/driven/build.rs`
- `src/routing/driven.rs`
- `src/routing/driven/drive.rs`
- `src/routing/serve.rs`
- `benches/stage_router.rs`
- `tests/driven_lane.rs`
- `site/src/content/docs/guides/llm-classifier.mdx`
- `site/src/content/docs/guides/composite.mdx`
- `site/src/content/docs/reference/configuration.md`
- the `ko`, `ja`, and `zh-cn` copies of the three site pages above, under `site/src/content/docs/<locale>/`
- `README.md`, `README.ko.md`, `README.ja.md`, `README.zh-CN.md`
- `docs/routing-algorithms.md`
- `.please/docs/decisions/0005-routing-algorithm-extensions.md`

### Reuse

- `src/routing/serve/bounds.rs`
- `src/stream_metrics/spend_tap.rs`
- `tests/judge_harness/driven.rs`

## Verification

### Automated Tests

- [x] `cargo fmt --all --check`, `cargo clippy --all-targets --all-features -- -D warnings`, and `cargo test --all-features --workspace` pass in CI. On this macOS host the test run is not green: see the first entry of Surprises & Discoveries.
- [x] `cargo bench --no-run --features bench` compiles, because one benchmark builds the classifier settings directly.

### Manual Testing

- [x] The built gateway, run against a local mock decision service, routes one JSON turn and one streaming turn by the reported probability.

## Review Focus

- A judge named with the `[1m]` suffix is the decision model, not the default provider: T001
- A redirect reply does not carry the key or the conversation to another host: T003
- An unset key variable never falls back to another stored credential: T003
- An unauthenticated turn or token count on an entry with only passthrough targets makes no decision call: T003
- A reload that switches the judge's kind takes effect: T005

## Progress

- [x] (2026-12-23 21:09 KST) T001 Register a decision model that only a supported judge can name
  Evidence: `cargo test --all-features config::` -> 515 lib tests passed; `--test driven_lane` -> 33 passed, including the `/v1/models` test (commit 30c9fb27)
- [x] (2026-12-23 21:31 KST) T002 Accept decision settings and reject conflicting ones
  Evidence: `cargo test --all-features config::router` -> 55 passed, including the AC-014, AC-015, and AC-016 tests; `config::` 521 passed; driven_lane 33, router_surface 15, check_cli 11 passed
- [x] (2026-12-23 22:16 KST) T003 Route a capability classifier turn by the decision model's probability
  Evidence: `cargo test --all-features --test driven_lane` -> 40 passed; workspace 5071 passed, 2 failed (`responses_chain_stream`), 2 ignored; redirect, stored-key, and unauthenticated tests each failed under a temporary mutation (commit ab6287df)
- [x] (2026-12-23 22:23 KST) T004 Hold decision calls to the entry's judge limits
  Evidence: `cargo test --all-features --test driven_lane` -> 44 passed; the stall, byte-limit, and proxy tests each failed under a temporary mutation (commit b73ca2ef)
- [x] (2026-12-23 22:28 KST) T005 Set a composite router's fallback tier from the decision model
  Evidence: `cargo test --all-features --test driven_lane` -> 49 passed; no production change was needed; all five new tests failed under a temporary mutation (commit c22fa3a4)
- [x] (2026-12-23 22:53 KST) T006 Charge decision calls to the caller at the configured price
  Evidence: `cargo test --all-features --workspace --no-fail-fast` -> 5084 passed, 3 failed (`responses_chain_stream`, as before), 2 ignored; driven_lane 52 passed; the billing and pricing-row tests failed under temporary mutations (commit fba80407)
- [x] (2026-12-23 23:01 KST) T007 Document decision judges in every maintained language
  Evidence: site `npm run build` -> 225 pages; `npm run lint:docs` -> 134 files clean; 848 fragment links on the changed pages resolve; `shunt check` on 21 example configs -> 0 failed, with TOML identical across the four languages apart from comments (commit f3e68d2a)
- [x] (2026-12-24 02:04 KST) Review-stage commits (SHA: `29581d3c`, `39b47276`, `2d52d78a`, `bc669cd9`, `11407d21`)

## Decision Log

- Decision: Register decision models in their own `[decision_models.<name>]` table
  Rationale: keeps them out of routing and the model list without a new provider kind
  Date/Author: 2026-12-23 / Claude
- Decision: A `decision` table beside a chat-model judge fails the load even when it sets nothing
  Rationale: the table has no meaning there, and accepting it would hide a mistaken judge name
  Date/Author: 2026-12-23 / implement-executor

- Decision: The System One format may be implemented as the upstream client has it; the STOP condition of T003 does not apply
  Rationale: OpenRouter's published OpenAPI schema for `/api/alpha/decisions` takes `model`, `state` (string, object, or array), and `questions` with `type`, `instructions`, and `criteria`, and its example reply carries `answers.<id>.{type, choice, probabilities, confidence}` and `usage.{input_tokens, output_tokens}`. This was read from the reference; no live call was made.
  Date/Author: 2026-12-23 / Claude
- Decision: An override row on a decision model may also name the router's id, and a row for a decision model that no router asks still warns
  Rationale: the price lookup falls back to the client model, so the router's id does price the call, as for a chat judge; an unasked decision model prices nothing
  Date/Author: 2026-12-23 / implement-executor

## Surprises & Discoveries

- Observation: tests in `tests/responses_chain_stream.rs` fail on this macOS host for two reasons unrelated to this track. Connecting to a bound, non-listening port times out instead of being refused, and the two `a_body_error_{before,after}_message_stop…` tests are flaky
  Evidence: `refused_port_is_deterministically_refused` panics at line 181 before any gateway code runs; the full run was 5054 passed, 3 failed, 2 ignored. Run alone, the `after` test failed 6 of 25 runs on this branch and 11 of 25 on a binary built before it; the `before` test failed 5 of 25 and 6 of 25
- Observation: a source file that returns a `HeaderMap` must be listed in the header tripwire in `src/auth/slots/tests.rs`
  Evidence: `every_header_producing_site_is_classified` failed for `src/routing/serve/decision.rs` until it was listed as allowlist-built
- Observation: reqwest applied `HTTP_PROXY` to a loopback `http` endpoint, so the key would have left the machine in clear text
  Evidence: `a_loopback_service_is_called_without_the_host_proxy` failed without the fix: the proxy received `/v1/decisions`

## Outcomes & Retrospective

### What Was Shipped

- `[decision_models.<name>]`: a decision model that can judge but cannot answer a turn, is not listed to clients, and has its own key.
- Decision model judges on the composite router and the capability classifier, with an optional `decision` table (`cutoff`, `instructions`, `choices`, `apply_cutoff_to`).
- A System One client that stays within the entry's judge limits, follows no redirects, and is billed to the caller whose turn it judged.
- A corrected judge outcome on a composite router: a failed judge call counts as a failure even when the stage signals decide the turn. This applies to chat-model judges too.
- The guides, the configuration reference, and the README in four languages, `docs/routing-algorithms.md`, and an ADR-0005 amendment.

### What Went Well

- Checking each new test under a temporary mutation showed that it can fail, including the redirect, stored-key, and proxy tests.
- Builds of `main` and this branch answered 160 identical turns the same way with no decision model configured, with the same upstream requests and logs.

### What Could Improve

- The outcome label for an overruled judge failure was found in review, not in T005, whose tests checked the route but not the metric.
- An `api_key_env` value holding `NAME=value` loaded without an error until review found it. Try each way a value can be wrong, as the previous track also noted.
- The first side-by-side run compared one build with itself, and the next used a mock whose verdicts were all invalid. Check that the two binaries differ and that the success path is reached before reading "no differences".
- greptile did not run in any round: the local Node 26.4.0 is missing `libada.3.dylib`.
- No live decision service was called, and latency, cost, and agreement with a chat-model judge are not compared.

### Tech Debt Created

- TD-045: a decision model name that matches a `[[route_prefixes]]` prefix or a `[[server.codex_endpoint.routes]]` model is not rejected at load.
- TD-046: `src/config/router/classifier.rs` and `src/routing/driven/build.rs` are over the 500-line guideline.

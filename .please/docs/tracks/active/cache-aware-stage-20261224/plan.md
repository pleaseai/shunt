# Plan: Skip stage router switches that cost more than they save

> Track: cache-aware-stage-20261224
> Spec: [spec.md](./spec.md)

## Overview

- **Source**: /please:plan
- **Track**: cache-aware-stage-20261224
- **Issue**: #941
- **Created**: 2026-12-24
- **Approach**: Keep shunt's own stage router. Take the usage predictor from the public `switchyard-costs` crate, feed it a small bounded history that shunt records, price the result with shunt's `PriceTable`, and block the move inside the existing tier decision.
- **Plan Depth**: standard
- **Planned At**: 7e3852a

## Purpose

After this change, an operator can stop a stage router from paying for a lost prompt cache. They can verify it with `x-gateway-route-source: cache_stay` and the `shunt.router.decisions` metric.

## Context

### Problem

libsy keeps its cost check private and runs it inside its own stage classifier. shunt calls only the `pick_tier` scorer and owns the pins, dwell, and judge handling, so there is no flag to set. shunt also reads usage from responses only when spend tracking is on.

### Non-Goals

The spec's Out of Scope list applies. Considered and not built:

- Modeling the provider's cache lifetime. Upstream does not, and nothing in the usage data says when a cache expired. Reports of sessions stuck after long pauses would change the call.
- Storing the history in the durable store. Pins are in memory too, and the history is useless without its pin.

### STOP Conditions

- The predictor cannot be fed from shunt's records through the crate's public API. The approach then needs a new decision, not a private copy of the predictor.

## Architecture Decision

**Integration.** The veto comparison is written in shunt; the predictor is not. `switchyard-costs` is public, pinned at `=0.5.0`, and already in `Cargo.lock` through libsy.

**Rejected: host upstream's stage algorithm.** It would replace shunt's `min_dwell_turns`, `deescalate_threshold`, session pins, and judge budget, which are documented behavior. **Rejected: write the predictor in shunt.** It would copy upstream's calibration rules and drift from them at the next upgrade.

**History.** Each live pin of a `cache_aware` router owns a short list of small records: tier, prompt size, and token counts. It lives and dies with the pin, so expiry, eviction, and a changed router table clear it, and the pin caps bound it. A fixed cap bounds each list. When a list is full, it drops the oldest record from inside a run of the same tier, taken from the tier with the most records. A plain oldest-first cap would forget the other tier during a long stay, and the check would stop working exactly where it matters. The predictor's own state object is built only when a move is proposed.

**Prompt size.** The size of the inbound request body, taken the same way when recording and when estimating. The predictor needs only a consistent measure.

**What is recorded.** A successful response whose final usage arrived, served by the tier's own first upstream. A cut stream, or an answer from a failover upstream, is not recorded: its tokens belong to another cache and price. If the newest record is not from the pinned tier, there is no estimate and the move stands.

**Where usage is read.** The existing served-response hook gains the history as a second consumer, so billing and history can each be on without the other. Judge, advisor, and `count_tokens` calls never reach the history.

**Where the check runs.** In the tier decision, after dwell and threshold have already allowed the move, and again when a judge verdict would change the tier. A `count_tokens` probe runs the first check too, so it still names the same tier as the real turn. A hard signal skips it.

**Price.** `PriceTable::resolve` for each tier's first upstream; no rate means no check. One-hour cache writes are priced as ordinary ones, as spend tracking does.

## Tasks

- [ ] T001 Accept and validate the two keys on a stage router (file: src/config/router/stage.rs) [FR-1, FR-10, AC-014, AC-015, AC-016]
  Validation: both keys load on `stage_router`; a limit below 1, NaN, or infinite, a limit without `cache_aware = true`, and either key on a composite or auto router are refused with a message naming the key; a config without the keys is written back without them; changing either key starts a session's routing state afresh.
  Method: `cargo test --lib config::` and `cargo test --lib routing::stage`
- [ ] T002 Record bounded usage history for sessions on a `cache_aware` router (depends on T001) (file: src/routing/stage/store.rs) [FR-5, NFR-1, NFR-2, NFR-3, NFR-4, AC-006, AC-007]
  Validation: streamed and non-streamed responses are recorded with spend tracking on and off, and reach the client byte for byte; parent and child agents have separate records; a token count, a cut stream, a failed or failover answer, and a router without `cache_aware` record nothing; expiry and eviction drop the records; after a stay far longer than the cap, the other tier's returns are still there; a response that ends after its pin expired or was replaced records nothing; the records hold only tiers and numbers.
  Method: `cargo test --lib routing::stage`, `cargo test --lib stream_metrics`, and an integration test through a mock upstream
- [ ] T003 Keep the session on its tier when the scorer's move costs too much (depends on T002) (file: src/routing/stage/store/decide.rs) [FR-2, FR-3, FR-4, FR-6, FR-7, FR-8, FR-9, NFR-1, AC-001, AC-002, AC-003, AC-005, AC-008, AC-009, AC-010, AC-011, AC-012, AC-013]
  Validation: with a real history, a move over the limit is served by the current tier with source `cache_stay` in the header and metrics, in both directions; a move at the limit, one that costs no more than staying, one a hard signal forces, and one without history, price, or session id go through; a price override changes the result; a history with no cache reads never blocks through a division by zero; a blocked move arms no hold, adds no note, and counts no flip; a token count names the same tier as the real turn.
  Method: `cargo test --lib routing::stage` and `cargo test --test stage_router`
- [ ] T004 Apply the same check to a judge verdict (depends on T003) (file: src/proxy/failover.rs) [FR-3, AC-004]
  Validation: a verdict for the other tier over the limit leaves the turn on the current tier with source `cache_stay`, and still counts as a judge call; the next turn starts from the tier that served; a verdict within the limit moves as before.
  Method: `cargo test --test router_judge`
- [ ] T005 Record the decision and document the check (depends on T003) (depends on T004) (file: site/src/content/docs/guides/stage-router.mdx) [FR-11, FR-12]
  Validation: ADR-0005 has a dated amendment with the approach and the two rejected ones; the stage router guide, configuration reference, and metrics guide, each with its ko, ja, and zh-cn copy, and the notes under `docs/` state the keys, defaults, `cache_stay`, the sample counts, and every behavior the spec's Assumptions section says is documented.
  Method: `bun run build` in `site/`, then search every listed page for `max_cache_penalty` or `cache_stay`

## Key Files

### Modify

- `Cargo.toml`: a direct `switchyard-costs` dependency
- `src/config/router/stage.rs`: the keys, and `preset` for `type = "auto"`
- `src/config/router/validate.rs`: the range and pairing rules
- `src/routing/stage.rs`: `StageSource`, and the context that carries prices to the decision
- `src/routing/stage/store.rs`: pins and their history
- `src/routing/stage/store/entries.rs`: insertion, expiry, and eviction
- `src/routing/stage/store/decide.rs`: gate order and the router fingerprint
- `src/proxy/failover.rs`: judge verdicts and the served-response hook
- `src/stream_metrics/spend_tap.rs`: usage of a served response
- `docs/stage-router.md`: implementation record of this router
- `docs/routing-algorithms.md`: config forms and route sources
- `site/src/content/docs/reference/configuration.md`: key tables, with three translations
- `.please/docs/decisions/0005-routing-algorithm-extensions.md`: the amendment

### Reuse

- `src/gateway/spend/pricing.rs`: `PriceTable::resolve` and `Rates::cost_femto_usd`
- `src/proxy/spend_gate.rs`: `ServedTarget`, which upstream and model served a turn

## Verification

- [ ] `cargo fmt --all --check`
- [ ] `cargo clippy --all-targets --all-features -- -D warnings` and `cargo test --all-features --workspace`, both with `PYO3_PYTHON` set
- [ ] One live run against loopback mocks, streamed and not: a session that builds history and then has a move blocked, and the same turns with the keys absent
- [ ] The `stage_router` benchmark without the keys, compared with `main`
- [ ] No test failures beyond those in `tests/responses_chain_stream.rs` already tracked in #614

## Review Focus

- T002: a response that finishes after its session's pin expired or was replaced records nothing.
- T003: history that reports no cache reads, as from a provider without caching, gives a finite estimate or none, never a wrong block from a division by zero.

## Progress

## Decision Log

- 2026-12-24: List prices apply to subscription accounts too. The check is opt-in, and quota cost is not measurable per call.
- 2026-12-24: A limit without `cache_aware = true` is refused at load, unlike upstream, because it would do nothing.

## Surprises & Discoveries

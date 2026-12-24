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

**Where the check runs.** In the tier decision, after dwell and threshold have already allowed the move, and again when a judge verdict would change the tier. A `count_tokens` probe runs the first check too and records nothing. It can still name another tier than the real turn, which may see a newer record or consult a judge. A hard signal skips it.

**Price.** `PriceTable::resolve` for each tier's first upstream; no rate means no check. One-hour cache writes are priced as ordinary ones, as spend tracking does.

## Tasks

- [x] T001 Accept and validate the two keys on a stage router (file: src/config/router/stage.rs) [FR-1, FR-10, AC-014, AC-015, AC-016]
  Validation: both keys load on `stage_router`; a limit below 1, NaN, or infinite, a limit without `cache_aware = true`, and either key on a composite or auto router are refused with a message naming the key; a config without the keys is written back without them; changing either key starts a session's routing state afresh.
  Method: `cargo test --lib config::` and `cargo test --lib routing::stage`
- [x] T002 Record bounded usage history for sessions on a `cache_aware` router (depends on T001) (file: src/routing/stage/store.rs) [FR-5, NFR-1, NFR-2, NFR-3, NFR-4, AC-006, AC-007]
  Validation: streamed and non-streamed responses are recorded with spend tracking on and off, and reach the client byte for byte; parent and child agents have separate records; a token count, a cut stream, a failed or failover answer, and a router without `cache_aware` record nothing; expiry and eviction drop the records; after a stay far longer than the cap, the other tier's returns are still there; a response that ends after its pin expired or was replaced records nothing; the records hold only tiers and numbers.
  Method: `cargo test --lib routing::stage`, `cargo test --lib stream_metrics`, and an integration test through a mock upstream
- [x] T003 Keep the session on its tier when the scorer's move costs too much (depends on T002) (file: src/routing/stage/store/decide.rs) [FR-2, FR-3, FR-4, FR-6, FR-7, FR-8, FR-9, NFR-1, AC-001, AC-002, AC-003, AC-005, AC-008, AC-009, AC-010, AC-011, AC-012, AC-013]
  Validation: with a real history, a move over the limit is served by the current tier with source `cache_stay` in the header and metrics, in both directions; a move at the limit, one that costs no more than staying, one a hard signal forces, and one without history, price, or session id go through; a price override changes the result; a history with no cache reads never blocks through a division by zero; a blocked move arms no hold, adds no note, and counts no flip; a token count names the same tier as the real turn when both read the same history and no judge is consulted.
  Method: `cargo test --lib routing::stage` and `cargo test --test stage_router`
- [x] T004 Apply the same check to a judge verdict (depends on T003) (file: src/proxy/failover.rs) [FR-3, AC-004]
  Validation: a verdict for the other tier over the limit leaves the turn on the current tier with source `cache_stay`, and still counts as a judge call; the next turn starts from the tier that served; a verdict within the limit moves as before.
  Method: `cargo test --test router_judge`
- [x] T005 Record the decision and document the check (depends on T003) (depends on T004) (file: site/src/content/docs/guides/stage-router.mdx) [FR-11, FR-12]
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

- [x] `cargo fmt --all --check`
- [x] `cargo clippy --all-targets --all-features -- -D warnings` and `cargo test --all-features --workspace`, both with `PYO3_PYTHON` set
  Evidence: at 730fe74d, clippy exit 0 with default and all features; 5160 passed, 1 failed (#614), 2 ignored
- [x] One live run against loopback mocks, streamed and not: a session that builds history and then has a move blocked, and the same turns with the keys absent
  Evidence: at 730fe74d, 0 failures. Also driven there: a move goes through after a cut stream and is blocked again after a recorded reply, and a tier remapped by `SIGHUP` drops its old calls while the pin stays
- [x] The `stage_router` benchmark without the keys, compared with `main`
  Evidence: at 73fb2a3f, six alternating runs each on a loaded machine: fastest runs -3.4% to +3.5%, medians -4.0% to +7.0%. No clear slowdown, but a few percent is not excluded; CodSpeed on the pull request decides
- [x] No test failures beyond those in `tests/responses_chain_stream.rs` already tracked in #614
  Evidence: `main` at 7e3852a3 fails the same tests, two or three of them in each of six runs

## Review Focus

- T002: a response that finishes after its session's pin expired or was replaced records nothing.
- T003: history that reports no cache reads, as from a provider without caching, gives a finite estimate or none, never a wrong block from a division by zero.

## Progress

- [x] (2026-12-24 03:34 KST) T001 Accept and validate the two keys on a stage router
  Evidence: `cargo test --lib config::` → 519 passed; `cargo test --lib routing::stage` → 105 passed; clippy `-D warnings` exit 0; full workspace suite 5095 passed, 2 failed (both `tests/responses_chain_stream.rs`, #614), 2 ignored; commit 9da94c68
- [x] (2026-12-24 04:46 KST) T002 Record bounded usage history for sessions on a `cache_aware` router
  Evidence: `cargo test --lib -- routing::stage stream_metrics cache_history` → 230 passed; `cargo test --test stage_cache_history` → 1 passed; clippy `-D warnings` exit 0 with default and all features; full workspace suite 5125 passed, 3 failed (all `tests/responses_chain_stream.rs`, #614), 2 ignored; commit 39aebae2
- [x] (2026-12-24 05:56 KST) T003 Keep the session on its tier when the scorer's move costs too much
  Evidence: `cargo test --lib routing::stage` → 138 passed; `cargo test --test stage_router` → 12 passed; clippy `-D warnings` exit 0 with default and all features; full workspace suite 5151 passed, 2 failed (both `tests/responses_chain_stream.rs`, #614), 2 ignored; commit fec21b37
- [x] (2026-12-24 06:17 KST) T004 Apply the same check to a judge verdict
  Evidence: `cargo test --test router_judge` → 17 passed; `cargo test --lib routing::stage` → 138 passed; `cargo test --test stage_router` → 12 passed; clippy `-D warnings` exit 0 with default and all features; full workspace suite 5154 passed, 3 failed (all `tests/responses_chain_stream.rs`, #614), 2 ignored; commit 73fb2a3f. Also touched `src/routing/stage.rs` and `src/routing/stage/store.rs` for the store method, and moved shared test helpers to `tests/stage_router/cache_support.rs`
- [x] (2026-12-24 06:26 KST) T005 Record the decision and document the check
  Evidence: `bun run build` in `site/` → 225 pages, exit 0; `bun run lint:docs` → 134 files clean; every listed page contains `max_cache_penalty` or `cache_stay`; all fragment links on the 12 changed built pages resolve; no new literal `**` in them; commit 31528b03. No cargo command was run, because the change is documentation only
- [x] (2026-12-24 14:16 KST) Review-stage commits (SHA: `730fe74d`, `ed31e66b`, `d26c08e8`, `e77af677`, `a1c626ac`, `f6070d10`, `9b9c427e`, `0a01e4b0`, `15e6fb34`, `0520afba`, `fb3e4277`, `ed9a41db`, `e8ff9488`, `1a78f953`)

## Decision Log

- 2026-12-24: List prices apply to subscription accounts too. The check is opt-in, and quota cost is not measurable per call.
- 2026-12-24: A limit without `cache_aware = true` is refused at load, unlike upstream, because it would do nothing.
- 2026-12-24: A streamed answer is recorded only after `message_stop`, and an answer that reports zero output tokens is never recorded. The translators close a turn with zero output and an estimated input when the upstream never sent its usage.
- 2026-12-24: Whether a pin has expired is not checked when a usage record is written. A pin past its TTL but not yet swept still takes the record, but no reader can see it: reads skip expired pins, and the next commit starts a new history.
- 2026-12-24: The comparison is written on amounts (`switch > max(stay, limit × same_usage)`, with a small relative tolerance) instead of a ratio, so a free destination cannot divide by zero and a move exactly at the limit is allowed.
- 2026-12-24: When the newest record is not from the pinned tier, there is no estimate and the move goes through. The pinned tier's last answer went unrecorded, so its cache state is unknown.
- 2026-12-24: A blocked move is a stayed turn with its own `cache_stay` source, which does not count as signal evidence.
- 2026-12-24 (review): While the latest turn has no recorded reply, there is no estimate and the move goes through. A reply the user interrupts therefore pauses the check for one turn. A call after a missing one is used for its size only.
- 2026-12-24 (review): Each record names the upstream that served it. After a reload that changes a tier's first upstream, only later calls count. The pin stays, because the router table did not change.

## Surprises & Discoveries

- 2026-12-24: The translated adapters (Responses, Cursor, Antigravity) send `cache_read_input_tokens: 0` when the upstream reported no cache count. For those tiers "not reported" is recorded as an explicit zero, which T003 must not read as a cold cache.
- 2026-12-24: What a false zero from a translated adapter does to the check: on the current tier it makes staying look uncached, so the check blocks too little; on the destination it makes the return look fully uncached, so the check can block too much.
- 2026-12-24: The predictor needs at least three calls per model, and two earlier stays or returns that match the move. A session's first moves between tiers are therefore never blocked.
- 2026-12-24: A blocked verdict leaves the session on the picker's default tier, so the next undecided turn asks the judge again until `max_judge_calls` is spent. A verdict that is followed pins the other tier, and later undecided turns are then `sticky` without a judge call.
- 2026-12-24: The first visit to a tier and the first two returns to it always go through, because the first visit is not a sample for the predictor. The guide states the count this way.

## Outcomes & Retrospective

### What Was Shipped

- `cache_aware` (default `false`) and `max_cache_penalty` (default `2.5`) on `type = "stage_router"`. A move that loses too much prompt cache is not made, and the turn reports the route source `cache_stay`.
- The check covers scorer moves and judge verdicts in both directions. A move that a hard signal forces is exempt.
- A bounded usage history per session and agent, read from served replies through the hook that spend tracking uses. It holds tiers and numbers, never text.
- The stage router guide, the configuration reference, and the metrics guide in four languages, notes under `docs/`, and an ADR-0005 amendment.

### What Went Well

- Builds of `main` and `1a78f953` answered 746 identical requests the same way without the new keys, across seven configurations: same headers, bodies, upstream requests, and billed amounts. With the keys on, the same script reported differences, so it can fail.
- Taking the predictor from `switchyard-costs` left only the comparison and the prices to write.

### What Could Improve

- Review, not T002, found that Cursor's constant one-in, one-out usage entered the history and made staying look free. When a feature starts to rely on a reported number, read each adapter that produces it first.
- Several review findings were guide or comment sentences that claimed more than the code does, such as a token count always naming the same tier as its turn. Check each such sentence against the code when writing it.
- The review loop did not end clean. It was stopped after its last documentation fixes, so no engine reviewed `1a78f953`.
- greptile did not run in any round: the local Node is missing a library.
- No live provider was called, and savings on real traffic are not measured.

### Tech Debt Created

- TD-047: two source files grew past the 500-line guideline.
- TD-048: three comments still say that a token count reaches the same tier as its turn.
- TD-049: auxiliary requests can enter the usage history.
- TD-050: the stage router example in `shunt.toml.example` uses a removed table. It was already wrong on `main`.

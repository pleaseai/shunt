# Plan: Tune how the LLM classifier treats unmatched requests and images

> Track: classifier-judge-options-20261223
> Spec: [spec.md](./spec.md)

## Overview

- **Source**: /please:plan
- **Track**: classifier-judge-options-20261223
- **Issue**: #942
- **Created**: 2026-12-23
- **Approach**: Pass both keys through to libsy, which already implements them, and give the one new failure, a turn over the image limit, its own judge outcome.
- **Plan Depth**: lightweight
- **Planned At**: 7f88f9d

## Purpose

After this change, an operator can send unmatched requests to the strong target and keep images away from the judge. They can verify it with `x-gateway-routed-model`, `x-gateway-route-source`, and the `shunt.router.judge_calls` outcomes.

## Context

### Problem

libsy 0.5.0 checks the image limit before it calls the judge and before its own fail-open handling, so the whole drive ends with `LibsyError::InvalidRequest`. shunt already turns any such error into the entry's fail-open target; only the recorded outcome is wrong today (`invalid_reply`).

### Non-Goals

The spec's Out of Scope list applies. Considered and not built:

- A startup warning when `unmatched_steps` is set while `threshold_step` is 0. The setting then does nothing, which is harmless and documented. Reports of confusion would change the call.
- Splitting `src/config/router/classifier.rs` (494 lines) to stay under the preferred 500. A few lines over is cheaper to review than a move in the same PR.

## Architecture Decision

**Keys.** Upstream's names, on shunt's own config types like every other key. `unmatched_steps` goes on the capability table only. `judge_max_images` goes on the capability, custom, and subagents custom tables, and through the construction the last two share. A setting on any other table is already an unknown-key error at load.

**Absent keys write nothing.** Both are left out when the config is written back, so the text and fingerprint of an existing config do not change.

**Range check.** libsy's constructor, which `shunt check` already runs, rejects `unmatched_steps` above 2 with a message that names the key. A second check in shunt would repeat it.

**Outcome label.** `input_rejected`, chosen when a drive ends with `InvalidRequest`. In libsy 0.5.0 only the image limit produces that error on this path. The label says what happened, not which key caused it, so it stays true if upstream adds another input check. The warning log line names the same kind.

**Rejected:** counting images in shunt before the drive. It would copy libsy's rules for which message counts and could disagree with them after an upgrade.

## Tasks

- [x] T001 Let a capability classifier set `unmatched_steps` (file: src/config/router/classifier.rs) [FR-1, FR-6, NFR-1, AC-001, AC-002, AC-010, AC-011]
  Validation: with a threshold step set, one unmatched verdict between the one-step and two-step bars goes to the weak target when the key is absent and to the strong target when it is 2; 3 is refused at load with a message naming the key; the key on a custom, escalation, composite, or subagents table is refused at load; a config without the key is written back without it.
  Method: `cargo test --lib config::` and `cargo test --test driven_lane`
- [x] T002 Let the capability, custom, and subagents classifiers set `judge_max_images` (file: src/routing/driven/build.rs) [FR-2, FR-3, FR-4, FR-5, FR-6, NFR-1, NFR-2, AC-003, AC-004, AC-005, AC-006, AC-007, AC-008, AC-009, AC-012]
  Validation: at 0 the judge gets the text and a placeholder, the turn follows the verdict, and the answering model gets the original image; at exactly the limit the judge gets every image; over it no judge call is made, the turn is served by `strong_target` or by `default_target`'s first model with source `classifier_fail_open` and outcome `input_rejected`, no judge allowance is spent, and a `new_session` session is judged on its next turn within the limit; an image inside a tool result does not count; the key on an escalation or composite table is refused at load; a config without the key is written back without it.
  Method: `cargo test --lib config::`, `cargo test --lib routing::driven`, and `cargo test --test driven_lane`
- [x] T003 Document both keys and the new outcome (depends on T001) (depends on T002) (file: site/src/content/docs/guides/llm-classifier.mdx) [FR-7, AC-013, AC-014, AC-015]
  Validation: the classifier guide, configuration reference, subagents guide, and metrics guide, each with its ko, ja, and zh-cn copy, and the routing design notes state the keys, their defaults, AC-013 to AC-015, every behavior the spec's Assumptions section says is documented, why composite takes neither key, and the `input_rejected` outcome.
  Method: `bun run build` in `site/`, then search every listed page for `judge_max_images` or `input_rejected`

## Key Files

### Modify

- `src/config/router/classifier.rs`: the capability and custom tables
- `src/config/subagents/classifier.rs`: the overlay's custom table
- `src/routing/driven/build.rs`: libsy construction, shared by the custom forms
- `src/routing/driven/drive.rs`: the outcome of a drive that ends in an error
- `src/routing/driven/gated.rs`: `libsy_error_kind`, the log name of an error
- `benches/stage_router.rs`: builds the capability table by literal, so it needs the new fields
- `docs/routing-algorithms.md`: the config forms and the closed outcome set, listed in two places
- `site/src/content/docs/reference/configuration.md`: key tables, with three translations

### Reuse

- `tests/driven_lane/budget.rs`: how a test proves the judge allowance
- `tests/judge_harness/driven.rs`: router tables and captured judge replies

## Verification

- [x] `cargo fmt --all --check`
- [x] `cargo clippy --all-targets --all-features -- -D warnings` and `cargo test --all-features --workspace`, both with `PYO3_PYTHON` set
- [x] One live run against loopback mocks, `shunt check` included: a turn at 0, a turn over a limit of 1, and the same turns with the keys absent
- [x] No test failures beyond the three in `tests/responses_chain_stream.rs` already tracked in #614

## Review Focus

- T002: an image inside a tool result, as when Claude Code reads an image file, does not count toward the limit.

## Progress

- [x] (2026-12-23 18:22 KST) T001
  Evidence: `cargo test --all-features --lib -- config:: routing::driven` → 535 passed; `cargo test --all-features --test driven_lane` → 32 passed; hard-coding the default step in build.rs turned `unmatched_steps_moves_the_bar_for_an_unmatched_verdict` red; live, one 0.75 unmatched verdict went to weak without the key and to strong at 2, and `shunt check` refused 3 naming the key
- [x] (2026-12-23 18:22 KST) T002
  Evidence: same two test runs; dropping the pass-through or the outcome label turned 4 of the 7 `judge_options` tests red; live in JSON and stream, 0 sent the judge `[image omitted]` twice while the answering model got both images, and two images at a limit of 1 went to strong with no judge call and outcome `input_rejected`
- [x] (2026-12-23 18:34 KST) T003
  Evidence: `bun run build` in `site/` → 225 pages, exit 0; the 16 listed pages mention `judge_max_images` or `input_rejected`; 44 links into the new and overlay sections resolve
- [x] (2026-12-23 19:38 KST) Review-stage commits (SHA: `fb25f280`, `21c90630`)

## Decision Log

- 2026-12-23: Composite takes neither key. Over the image limit it would drop the session's held tier and skip the scorer.
- 2026-12-23: The subagents overlay takes `judge_max_images`, because it shares the custom classifier's construction.
- 2026-12-23: T001 and T002 landed in one commit, because they change the same files and share a test module.

## Surprises & Discoveries

- With `recent_turn_window` set, images in other messages inside the window, tool results included, still reach the judge at `judge_max_images = 0`. The spec named only the opening message; the guide now says both.

## Outcomes & Retrospective

### What Was Shipped

- `unmatched_steps` on the capability classifier: how strictly an unmatched verdict is treated.
- `judge_max_images` on the capability, custom, and subagents classifiers: how many images from the latest user message may reach the judge.
- The judge outcome `input_rejected` for a turn over the image limit, which makes no judge call and spends no judge allowance.
- Load errors that name either key when its value is malformed.
- The guides and configuration reference in four languages, and `docs/routing-algorithms.md`.

### What Went Well

- libsy already implemented both settings, so shunt passes them through and has no image-counting rule of its own to keep in step.
- The old and the new build answered 224 identical requests the same way when neither key was set. The same script reported 40 differences in 128 requests when both keys were set, so it can detect one.

### What Could Improve

- FR-6 was reported as met before malformed values were tried. A negative, quoted, or too large value was refused without naming the key; the first review round found it. Try each way a value can be wrong, not only the range check.
- Most confirmed review findings were statements in the docs that left out a condition, such as what `recent_turn_window` lets through at a limit of `0`.
- greptile did not run in any round: the local Node 26.4.0 is missing `libada.3.dylib`. Earlier tracks recorded the same gap.

### Tech Debt Created

- TD-044: the doc comment on `RouteSource::DrivenFailOpen` does not mention a turn over `judge_max_images`.

Found during this track and also present on `main`: TD-043 (older router keys are not named in the load error for a malformed value).

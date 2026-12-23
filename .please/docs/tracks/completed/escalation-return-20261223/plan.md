# Plan: Return escalated sessions to the weak model

> Track: escalation-return-20261223
> Spec: [spec.md](./spec.md)

## Overview

- **Source**: /please:plan
- **Track**: escalation-return-20261223
- **Issue**: #940
- **Created**: 2026-12-23
- **Approach**: Turn on libsy's own return policy and keep its counters as the only authority. shunt answers libsy's calls so that those counters stay right when a judge call cannot be made.
- **Plan Depth**: standard
- **Planned At**: 7ac1c00

## Purpose

After this change, an operator can let an escalated session return to the weak model. They can verify it by watching `x-gateway-routed-model` go back to the weak target after the release or the hard limit.

## Context

### Problem

libsy 0.5.0 already implements the policy (`DeescalationConfig`); shunt passes `deescalation: None`. Three shunt assumptions break when it is on: the first call of a gated drive is always the weak turn, a served escalation turn is always a judged weak turn, and any outcome that is not a latch clears the probe record.

Two libsy behaviors shape the design:

- A judge call that returns an error ends the drive before the strong-turn counter is written. A judge reply that does not parse is counted, resets the release streak, and keeps the strong model.
- A due strong turn asks the host for the strong response before it asks for the judge. The hard limit is applied at the start of the turn after the limit, so nothing in the last strong turn's outcome says that the next one starts weak.

### Non-Goals

The spec's Out of Scope list applies. Considered and not built:

- A shorter wait for turns queued behind a held strong turn. The queue exists today for weak turns, and the drive deadline includes the wait, so a queued turn can end in a `502`. A report of that happening would change the call.

## Architecture Decision

**Keys.** `[models.router.escalation.deescalation]` with `strong_min_calls`, `strong_max_calls`, `confirmations`, and `weak_cooldown_calls`: upstream's names, nesting, and defaults, so its examples carry over. The table is shunt's own type, like its parent, and libsy's constructor validates the values.

**A failed or refused judge call on a strong turn is answered with a reply that does not parse, not with an error.** libsy then counts the turn, restarts the release streak, and serves the strong turn. The real failure label still reaches the metrics. Weak turns keep today's error path.

**With the judge allowance spent, a due strong turn is dispatched live.** shunt answers libsy's strong call with a placeholder, makes no upstream call for it, and answers the judge call as above. libsy's counters advance, so the hard limit still works, and shunt sends the turn live to the strong model.

**The probe record counts strong turns.** It drops the latch on a confirmed release and on the last turn the hard limit allows. Only probes read it.

**Labels.** One new route source, `escalation_strong`: a strong turn that was held, judged, and replayed.

| Turn | Route source | Judge outcome |
|---|---|---|
| Strong, not yet due | `escalation_latch` | `retained` |
| Strong, judged | `escalation_strong` | `decided` |
| Strong, judge call failed | `classifier_fail_open`, strong target | the failure's label |
| Strong, allowance spent | `escalation_latch` | `budget_exhausted` |
| Strong, cut off | `escalation_fallback`, weak target | none |
| Weak, cooldown | `escalation_weak` | none |

**Rejected:** a second counter in shunt that forces the return itself. It would have to clear libsy's private state and re-create the cooldown. **Rejected:** holding strong turns after the allowance is spent; the user chose live streaming.

## Tasks

- [x] T001 Accept and validate the return policy (file: src/config/router/classifier.rs) [FR-1, FR-2, FR-3, AC-002, AC-003]
  Validation: a config with the table loads and round-trips through `shunt check`; a missing or zero `strong_min_calls` or `confirmations`, and a `strong_max_calls` below `strong_min_calls`, are refused with the key named; a config without the table serializes as before.
  Method: `cargo test --lib config::router`
- [x] T002 Serve judged strong turns and release the session (depends on T001) (file: src/routing/driven/gated.rs) [FR-4, FR-5, FR-8, FR-9, NFR-1, NFR-2, AC-001, AC-004, AC-005, AC-006, AC-007, AC-008, AC-009, AC-015, AC-016, AC-018, AC-022]
  Validation: over HTTP, a session escalates, streams live until `strong_min_calls`, then replays judged strong turns, returns to weak after the confirmed release or the hard limit, serves the cooldown without a judge call, and can escalate again; a cut strong turn yields only the weak answer and the next turn is strong; an upstream error on a held strong turn is relayed and names the strong target; each turn carries the label in the table above; streaming and non-streaming callers behave alike; without the table, no strong turn is held or judged.
  Method: `cargo test --test buffer_replay` and `cargo test --lib routing::driven`
- [x] T003 Keep the return working when the strong turn cannot be judged (depends on T002) (file: src/routing/driven/gated.rs) [FR-6, AC-010, AC-011, AC-019, AC-020, AC-021]
  Validation: a judge error, timeout, or unusable reply serves the completed strong turn, counts it, and restarts the release streak; with the allowance spent, a due strong turn reaches the upstream once, streams live, makes no judge call, and the hard limit still returns the session; when a concurrent turn takes the last judge call, the held strong turn is still served.
  Method: `cargo test --test buffer_replay`
  STOP: libsy does not advance its strong-turn counter for a placeholder response followed by an unparseable verdict
- [x] T004 Answer probes with the model the next turn starts on (depends on T002) (file: src/routing/driven/retention.rs) [FR-7, AC-012, AC-013, AC-014]
  Validation: `count_tokens` names strong after an unreleased strong turn, a cut strong turn, and a failed judge call, and weak after a confirmed release and after the last strong turn the hard limit allows, including when the hard limit equals `strong_min_calls`; a delegated child's turn counts for the parent's session; an idle-expired record starts its count again; probes make no model call and change nothing.
  Method: `cargo test --test driven_lane` and `cargo test --lib routing::driven::retention`
- [x] T005 Document the policy and its costs (file: site/src/content/docs/guides/escalation.mdx) [FR-10, AC-017]
  Validation: the guide and configuration reference, in all four languages, `docs/routing-algorithms.md`, and a dated amendment in ADR-0005 cover the four keys, the label table, the loss of live streaming on judged turns, queued turns, the added judge instructions, the uncounted cut turn, the session id requirement, and the need to raise `max_judge_calls`; the site builds with no dead links.
  Method: `cd site && bun run build`, then compare the key and label lists across the four languages

## Key Files

### Modify

- `src/config/router/classifier.rs` — the policy table and its conversion to libsy
- `src/routing/driven/gated.rs` — first-call handling, evidence map, outcome; at 575 lines, so move the evidence map to a submodule
- `src/routing/driven/retention.rs` — the probe record
- `src/routing/driven/budget.rs` — a read of the remaining allowance
- `src/routing/driven/build.rs` — the record's policy
- `src/routing/serve.rs` — a judge call that answers a failure with an unparseable reply
- `src/routing/outcome.rs` — the new route source
- `site/src/content/docs/guides/escalation.mdx` — and its ko, ja, zh-cn copies
- `site/src/content/docs/reference/configuration.md` — and its ko, ja, zh-cn copies
- `docs/routing-algorithms.md`
- `.please/docs/decisions/0005-routing-algorithm-extensions.md`

### Reuse

- `tests/buffer_replay/harness.rs` — `post_as`, tier mocks
- `tests/buffer_replay/confirmation.rs` — verdict-by-verdict session tests

## Verification

### Automated Tests

- [x] `cargo fmt --all --check`
- [x] `cargo clippy --all-targets --all-features -- -D warnings`
- [x] `cargo test --all-features --workspace` — CI on `d892f7fb`: 5052 passed, 0 failed, 2 ignored. The development Mac fails some `tests/responses_chain_stream.rs` tests on its own network behavior (see Surprises)

### Observable Outcomes

- With mock upstreams, one session through `/v1/messages` shows weak, strong, and weak again in `x-gateway-routed-model`, and `count_tokens` names the weak target right after the release
- The same session without the policy table stays on the strong target

## Review Focus

- A concurrent turn takes the last judge call after a strong turn is held: that turn is still served (T003)
- A non-streaming caller on a judged strong turn gets one JSON message (T002)
- `strong_max_calls` equal to `strong_min_calls`: the only judged turn is also the last (T004)
- A delegated child advances the shared session (T004)
- The session goes idle past the latch lifetime while strong (T004)

## Progress

- [x] (2026-12-23 14:17 KST) T001
  Evidence: `cargo test --lib config::router` → 44 passed; `shunt check` accepts a valid table and refuses zero, missing, and too-low values with the key named
- [x] (2026-12-23 14:36 KST) T002
  Evidence: cargo test --test buffer_replay 42 passed; cargo test --lib routing::driven 27 passed; real gateway against a mock upstream: escalate, judged strong turn, release, weak turn (stream and JSON)
- [x] (2026-12-23 14:46 KST) T003
  Evidence: cargo test --test buffer_replay 44 passed; cargo test --lib routing::driven 28 passed; real gateway: a failed judge call serves and counts the strong turn, a spent allowance streams live and the hard limit still returns the session; STOP condition not met
- [x] (2026-12-23 14:56 KST) T004
  Evidence: cargo test --test driven_lane 25 passed; cargo test --lib routing::driven 29 passed (retention included); cargo test --test buffer_replay 44 passed with a probe before every turn; real gateway probes match the next turn
- [x] (2026-12-23 15:00 KST) T005
  Evidence: cd site && bun run build → 225 pages; bun run lint:docs → 134 files clean; no dead link or fragment in the changed pages; the escalation key and label lists match across en, ko, ja, zh-cn
- [x] (2026-12-23 17:11 KST) Review-stage commits (SHA: `831a7e6b`, `64e1a4d6`, `f62d1856`, `e55f4e3b`, `2b2cd6e5`, `4e98cbb9`, `d892f7fb`)

## Decision Log

- 2026-12-23: The user chose live streaming for strong turns once the judge allowance is spent.
- 2026-12-23: The user chose to count a strong turn whose judge call failed and restart the release streak, and not to count a cut strong turn.
- 2026-12-23: The user chose no option to fail the request on a judge failure.

## Surprises & Discoveries

- 2026-12-23: `refused_port_is_deterministically_refused` (`tests/responses_chain_stream.rs`, unchanged by this track) fails on the development Mac. A connection to a bound, non-listening loopback port times out there instead of being refused; a standalone Python probe shows the same, 5 of 5.
- 2026-12-23: Seven deliberate faults in the return-policy code were each caught by at least one test.
- 2026-12-23: `a_body_error_after_message_stop_ends_the_relay_silently` and `a_body_error_before_message_stop_still_emits_the_terminal_error_event` (same file, unchanged by this track) are flaky on the development Mac: 20 of 30 runs fail on `main` and 25 of 30 on this branch, with the same symptom. CI passes them.

## Outcomes & Retrospective

### What Was Shipped

- An optional `[models.router.escalation.deescalation]` table that returns an escalated session to the weak model, after consecutive release verdicts or at a hard limit on strong turns. Without the table, no strong turn is held or judged.
- Judged strong turns are held, judged, and replayed under the new route source `escalation_strong`.
- A failed judge call still serves and counts the completed strong turn. With the judge allowance spent, strong turns stream live and the hard limit still returns the session.
- `count_tokens` and other probes name the model that the next turn starts on.
- The guides and configuration reference in four languages, `docs/routing-algorithms.md`, and an ADR-0005 amendment.

### What Went Well

- Keeping libsy's counters as the only authority avoided a second state machine in shunt. The unparseable-reply answer to a failed judge call was checked against libsy before the design relied on it.
- `tests/buffer_replay/returning.rs` drives whole sessions over HTTP and probes before every turn, so routing and probe answers are checked together.
- Seven deliberate faults in the return-policy code were each caught by at least one test.
- Seven review rounds confirmed no runtime defect.

### What Could Improve

- The confirmed review findings were about wording: statements in the docs and comments that were broader than the code. Check each general statement against the label table before the first review round.
- The last review-stage commit, `d892f7fb`, changes only rustdoc and was not reviewed again.
- greptile did not run in any round: the local Node 26.4.0 is missing `libada.3.dylib`. The same gap was recorded for `wif-token-exchange-20261121`.
- The development Mac was too loaded to finish a full local run on the final commit before submission, so CI is the evidence for it.

### Tech Debt Created

- TD-039: `src/routing/driven/gated.rs` is 558 lines, over the 500-line guideline. It was already over before this track.
- TD-040: a turn queued behind a held turn can lose its completed answer to a `502` when the drive deadline ends during its judge call.

Found during this track and also present on `main`: TD-041 (flaky tests on macOS) and TD-042 (guide wording).

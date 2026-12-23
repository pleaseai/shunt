# Skip stage router switches that cost more than they save

> Track: cache-aware-stage-20261224

## Overview

A stage router moves a conversation between a capable and an efficient model as the work gets harder or easier. Each provider keeps a cache of the prompt per model, so a move makes the destination model read most of the conversation again at full price. The router does not consider that cost today. In a long session, one unnecessary move can cost more than it saves.

This feature adds an optional check, off by default. Before a move that no hard signal forces (FR-4), the router estimates what the next call would cost on each model from the session's own past usage. If moving costs more than staying, and the lost cache makes the call more than a set number of times dearer, the session stays where it is.

Two settings control it: `cache_aware` (default `false`) and `max_cache_penalty` (default `2.5`). The cache penalty is the estimated cost of the next call on the destination model, divided by what that call would cost at the destination's prices with the current model's predicted tokens. A penalty of 1 means the move loses no cache.

Source: issue #941. Related: #588, #782.

## Requirements

### Functional Requirements

- [ ] FR-1: accept an optional `cache_aware` and an optional `max_cache_penalty` on a stage router
- [ ] FR-2: with `cache_aware` on, keep a session on its current model when a move would cost more than staying and its cache penalty is above `max_cache_penalty`
- [ ] FR-3: apply the check to every discretionary move, in both directions, whether the signal scorer or the judge model asked for it
- [ ] FR-4: exempt a move to the capable model that a hard signal asks for (a critical error, a repeated failure, or a compacted conversation)
- [ ] FR-5: estimate from usage recorded separately for each session, each agent in it, and each model, and discard that usage when the session's routing state expires
- [ ] FR-6: let the router's original choice stand when the usage history of either model is missing or too short to estimate from, or the price of either model is missing
- [ ] FR-7: price the estimate with the same prices that spend tracking uses, including the operator's price overrides, whether or not spend tracking is on; a model that spend tracking can only charge at its unknown-model rate counts as having no price
- [ ] FR-8: treat a blocked move as a turn that stayed: start no capable hold, add no handoff note, and count no tier change
- [ ] FR-9: report a blocked move under its own route source, `cache_stay`, in the route-source response header and the routing metrics
- [ ] FR-10: reject an invalid `max_cache_penalty`, and either setting on a router type that does not support it, when the configuration loads, naming the setting at fault
- [ ] FR-11: record the integration approach and the reasons for it in the routing design record
- [ ] FR-12: document both settings and their limits (including each behavior the Assumptions section says is documented) in the stage router guide, the configuration reference, the metrics guide, every maintained translation of those pages, and the affected engineering notes under `docs/`

### Non-functional Requirements

- [ ] NFR-1: route exactly as before, and record no usage history, when `cache_aware` is absent or `false`
- [ ] NFR-2: keep the memory used by the usage history bounded, however many sessions arrive and however long one session runs
- [ ] NFR-3: deliver responses to the client unchanged and undelayed while recording their usage
- [ ] NFR-4: keep prompt and response text out of the usage history and the logs

## Acceptance Criteria

- [ ] AC-001 (FR-2): When no hard signal is present, a move costs more than staying, and its cache penalty is 3 with `max_cache_penalty` at 2.5, the system shall serve the turn from the session's current model.
- [ ] AC-002 (FR-2): When a move's cache penalty equals `max_cache_penalty`, the system shall let the move go through.
- [ ] AC-003 (FR-2): When a move costs no more than staying, the system shall let it go through whatever its cache penalty is.
- [ ] AC-004 (FR-3): When the judge model picks the other tier and that move is over the limit, the system shall serve the turn from the session's current model.
- [ ] AC-005 (FR-4): When a critical error asks for the capable model and that move is over the limit, the system shall serve the turn from the capable model.
- [ ] AC-006 (FR-5): When a subagent shares its parent's session, the system shall not use the parent's cache history to estimate the subagent's cache reuse.
- [ ] AC-007 (FR-5): When a caller asks only for a token count, the system shall not add that request to the usage history.
- [ ] AC-008 (FR-6): If the session has never used the destination model, then the system shall let the move go through.
- [ ] AC-009 (FR-6): If the destination model has no known price, then the system shall let the move go through.
- [ ] AC-010 (FR-6): If a request carries no session id, then the system shall route it as it does without the check.
- [ ] AC-011 (FR-7): When the operator overrides a model's price, the system shall use the override in the estimate.
- [ ] AC-012 (FR-8): When a move to the capable model is blocked while `capable_hold_turns` is set, the system shall not hold the next turn on the capable model.
- [ ] AC-013 (FR-8): When a move is blocked while handoff notes are set, the system shall forward the prompt without a note.
- [ ] AC-014 (FR-10): If `max_cache_penalty` is below 1 or is not a finite number, then the system shall refuse to load the configuration.
- [ ] AC-015 (FR-10): If either setting is on a composite or an auto router, then the system shall refuse to load the configuration.
- [ ] AC-016 (FR-10): If `max_cache_penalty` is set while `cache_aware` is off, then the system shall refuse to load the configuration.

## Out of Scope

- The check on the composite and auto routers. Upstream turns it off for both.
- The check on routers that do not move a session between tiers, and on the escalation classifier's return to the weak model.
- Keeping the usage history across a restart of the gateway.
- Estimating more than one call ahead.
- Measuring cost as subscription quota instead of money.
- Built-in prices for models that spend tracking cannot price today.
- Turning the check on by default, or recommending a limit other than the upstream default.

## Assumptions

- FR-4 matches upstream, which also skips the check when a critical error, a repeated failure, or a compacted conversation forces the capable model. The issue asks to block discretionary moves, and a session that keeps failing should not stay on the weaker model to save cache.
- On subscription accounts, the check uses list prices as a stand-in for quota use. The operator pays no such bill, so the result is only an approximation. The setting is opt-in, and the documentation says so.
- The check does nothing early in a session. It needs several recorded calls on both models, including earlier returns to the destination, so the first few moves always go through. The documentation says so and gives the counts.
- Models without a built-in price, which today include the GPT models, need a price override for the check to work. Overrides live under the spend settings, and adding them turns spend tracking and spend-limit enforcement on and requires the admin credential to be configured. The documentation says so.
- The estimate looks at the next call only. A session can therefore stay on the capable model although several calls on the efficient one would have repaid the move. A blocked move also adds no new usage for the destination, so the estimate for it changes only with the prompt and the current model's usage. The documentation says so.
- The estimate assumes the current model's cache is still warm. After a pause long enough for the provider to drop it, staying looks cheaper than it is. Upstream has the same limit. The documentation says so.
- AC-016 is stricter than upstream, which ignores the limit while the check is off. A limit that does nothing is most likely a mistake.
- The `cache_stay` route source is an added value. No existing value changes meaning.

# Use a decision model as the routing judge

> Track: decision-model-judge-20261223

## Overview

A classifier entry asks a judge where a turn should go. Every judge today is a chat model that writes its verdict as text, so each judged turn waits for that text and pays for its output tokens, and a verdict that does not match the expected shape is lost.

A decision model works differently. It gets a question with fixed choices and returns a probability for each choice. This feature lets an operator name a decision model as the judge of a composite router or a capability classifier. The judge picks the capable model when the probability of the capable choice is above a cutoff, and the efficient model otherwise. On a composite router that pick is only the tier used when the stage signals do not decide the turn.

The feature is off unless an operator configures it, and an entry that keeps a chat model as its judge sees no change.

Source: issue #943. Related: #588.

## Requirements

### Functional Requirements

- [ ] FR-1: let an operator register a decision model, with its service address and its own credential, as a target that can judge but cannot answer a turn
- [ ] FR-2: accept a decision model as the judge of a composite router and of a capability classifier
- [ ] FR-3: judge a turn as capable when the probability of the compared choice is strictly above the cutoff, and as efficient otherwise; a capability classifier serves the turn from that tier's target, and a composite router uses it as the tier the stage signals fall back to
- [ ] FR-4: ask a default question with a capable and an efficient choice, and use a default cutoff of 0.92 on a composite router and 0.6 on a capability classifier, when the operator sets none
- [ ] FR-5: accept an optional `cutoff`, `instructions`, `choices`, and `apply_cutoff_to` that replace the default question and policy
- [ ] FR-6: treat a decision call that fails or returns no usable probability as a failed judge call, with the same fallback a chat-model judge has on that entry
- [ ] FR-7: hold decision calls to the entry's existing judge limits: `judge_timeout_ms`, `judge_max_response_bytes`, and `max_judge_calls`
- [ ] FR-8: charge a decision call to the spend of the caller whose turn it judged, and count it in the judge metrics
- [ ] FR-9: reject an invalid decision setting or combination when the configuration loads, naming the setting at fault
- [ ] FR-10: document the setup, the default question and cutoffs, and the limits in the classifier and composite guides, the configuration reference, the routing decision record, and every maintained translation

### Non-functional Requirements

- [ ] NFR-1: route exactly as before, and send a chat-model judge the same request as before, on an entry that names no decision model
- [ ] NFR-2: make a decision call only for a request that passed the gateway's access checks
- [ ] NFR-3: send the decision service only its own configured credential, never one the caller presented

## Acceptance Criteria

- [ ] AC-001 (FR-3): When the cutoff is 0.7 and the compared probability is 0.71, the system shall serve the turn from the strong target of a capability classifier.
- [ ] AC-002 (FR-3): When the compared probability equals the cutoff, the system shall serve the turn from the weak target of a capability classifier.
- [ ] AC-003 (FR-3): When the service selects the efficient choice but reports a capable probability above the cutoff, the system shall route the turn as capable.
- [ ] AC-004 (FR-4): When no cutoff is set and the capable probability is 0.8, the system shall route the turn as capable on a capability classifier.
- [ ] AC-005 (FR-4): When no cutoff is set and the capable probability is 0.8, the system shall set the efficient tier on a composite router.
- [ ] AC-006 (FR-2): When a composite router's stage signals are decisive, the system shall route by those signals whatever tier the decision model set.
- [ ] AC-007 (FR-5): When custom choices are set and `apply_cutoff_to` names one of them, the system shall compare that choice's probability with the cutoff.
- [ ] AC-008 (FR-6): If the decision service does not answer within `judge_timeout_ms` on a capability classifier, then the system shall serve the turn from the entry's fallback.
- [ ] AC-009 (FR-6): If the decision service answers with an error status on a capability classifier, then the system shall serve the turn from the entry's fallback.
- [ ] AC-010 (FR-6): If the reply on a capability classifier declines the question, omits the compared probability, or gives one outside 0 to 1, then the system shall serve the turn from the entry's fallback.
- [ ] AC-011 (FR-6): If a decision call fails or returns no usable probability on a composite router, then the system shall use the tier the session already holds, or the efficient tier when it holds none, as the tier the stage signals fall back to.
- [ ] AC-012 (FR-7): When a session has used up `max_judge_calls`, the system shall route its next turn without calling the decision service.
- [ ] AC-013 (FR-8): When the decision service reports token usage and the model has a price, the system shall add that cost to the caller's spend.
- [ ] AC-014 (FR-9): If `base_threshold`, `threshold_step`, `unmatched_steps`, `prompt`, or `max_output_tokens` is set next to a decision model judge, then the system shall refuse to load the configuration.
- [ ] AC-015 (FR-9): If decision settings are present on an entry whose judge is a chat model, then the system shall refuse to load the configuration.
- [ ] AC-016 (FR-9): If the cutoff is outside 0 to 1, a choice is repeated, the list of choices is empty, or `apply_cutoff_to` names no choice, then the system shall refuse to load the configuration.
- [ ] AC-017 (FR-1): If a decision model is named as an answering target, then the system shall refuse to load the configuration.
- [ ] AC-018 (FR-1): The system shall not list a decision model among the models it offers to clients.
- [ ] AC-019 (FR-10): The guides shall state that the probability is not calibrated and that the cutoff needs tuning on the operator's own traffic.
- [ ] AC-020 (FR-10): The guides shall not recommend a decision model over a chat-model judge until latency, cost, and routing agreement have been compared on real traffic.
- [ ] AC-021 (FR-9): If a decision model is named as the judge of any entry other than a composite router or a capability classifier, then the system shall refuse to load the configuration.

## Out of Scope

- Decision models as the judge of an escalation classifier, a custom classifier, the subagents overlay, or a plain stage router, or as the reviewer of an advisor router. Escalation is excluded by the issue; the others are not in its suggested scope.
- A second decision service format. The first version supports one.
- Letting the decision service pick among more than two model groups.
- Running the comparison of latency, cost, and routing agreement with a chat-model judge. It needs paid calls and real traffic. The issue requires it before the documentation recommends the feature, so AC-020 holds the recommendation back instead.
- Trying a second decision service when the first one fails.

## Assumptions

- The first format is System One, the one the issue's example address uses. OpenAI Decisions can follow without changing the settings of this version.
- The two default cutoffs are Switchyard's own values for each router. The routing library itself defaults to 0.6 on both; Switchyard's composite route sets 0.92 outside the library, so the gateway has to set it too. The defaults differ, so moving a judge between router types changes how often the capable model is chosen. The documentation says so.
- On a composite router the decision model sets only the tier the stage router falls back to, as the chat-model judge does today.
- `judge_max_images` keeps its current meaning and stays available on a capability classifier.
- `classify_trigger`, `message_hash_fallback`, and `recent_turn_window` keep their current places and meanings. When a capability classifier sets no window, the decision model sees the opening task and the last 10 turns, the routing library's default, while a chat-model judge sees only the opening task and the latest user message. A composite router has no window setting for its judge (`stage.recent_turn_window` feeds only the stage signals), so its decision model always gets that default. The documentation says so.
- The judged part of the conversation is sent to the decision service, as it is to a chat-model judge. The documentation says so.

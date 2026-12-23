# Tune how the LLM classifier treats unmatched requests and images

> Track: classifier-judge-options-20261223

## Overview

An LLM classifier entry asks a judge model where a turn should go. Two parts of that judgment are fixed today and an operator cannot change them:

- How strict to be with a request that matches none of the judge's capability rules. It is always treated like an uncertain one, even where the operator would rather send it to the strong model.
- How many images reach the judge. Every image in the latest user message is sent, so an image-heavy turn makes the judge call larger, and the call can fail on a judge that does not accept images.

This feature adds one optional setting for each, `unmatched_steps` and `judge_max_images`. An operator who sets neither sees no change.

Source: issue #942. Related: #588.

## Requirements

### Functional Requirements

- [ ] FR-1: accept an optional `unmatched_steps` of 0, 1, or 2 on a capability classifier, which sets how many times the existing `threshold_step` is added for a request that matches no capability rule
- [ ] FR-2: accept an optional `judge_max_images` on a capability classifier, a custom classifier, and the classifier form of the subagents overlay
- [ ] FR-3: leave the images of the latest user message out of the judge call when `judge_max_images` is 0
- [ ] FR-4: route a turn that would otherwise be judged to the entry's existing fallback target, without a judge call, when the latest user message is among the messages the judge sees and has more images than a positive `judge_max_images`
- [ ] FR-5: report a turn that went over the image limit under its own judge outcome, `input_rejected`, instead of one that blames the judge's reply
- [ ] FR-6: reject an invalid value, and either setting on an entry that does not support it, when the configuration loads, naming the setting at fault
- [ ] FR-7: document both settings, their limits (including each behavior the Assumptions section says is documented), and the new outcome in the classifier guide, the configuration reference, the subagents guide, the metrics guide, the routing design notes, and every maintained translation

### Non-functional Requirements

- [ ] NFR-1: route exactly as before, and send the judge the same request as before, when both settings are absent
- [ ] NFR-2: send the answering model the caller's request with all its images, whatever `judge_max_images` is

## Acceptance Criteria

- [ ] AC-001 (FR-1): When a request matches no capability rule and its solve probability is at or above `base_threshold` plus one `threshold_step` but below `base_threshold` plus two, the system shall serve it from the strong target if `unmatched_steps` is 2.
- [ ] AC-002 (FR-1): When the same request arrives and `unmatched_steps` is absent, the system shall serve it from the weak target.
- [ ] AC-003 (FR-3): When `judge_max_images` is 0 and the latest user message holds text and an image, the system shall send the judge the text and a placeholder instead of the image.
- [ ] AC-004 (FR-3): When `judge_max_images` is 0 and the judge returns a verdict, the system shall route the turn by that verdict.
- [ ] AC-005 (FR-4): If the latest user message on a capability classifier has two images and `judge_max_images` is 1, then the system shall serve the turn from `strong_target`.
- [ ] AC-006 (FR-4): If the latest user message on a custom classifier has two images and `judge_max_images` is 1, then the system shall serve the turn from the first model of `default_target`.
- [ ] AC-007 (FR-4): When the latest user message has exactly as many images as a positive `judge_max_images`, the system shall send all of them to the judge.
- [ ] AC-008 (FR-4): If a turn goes over the image limit under `classify_trigger = "new_session"`, then the system shall ask the judge again on the session's next turn that is within the limit.
- [ ] AC-009 (FR-4): The system shall not charge `max_judge_calls` for a turn that goes over the image limit.
- [ ] AC-010 (FR-6): If `unmatched_steps` is 3, then the system shall refuse to load the configuration.
- [ ] AC-011 (FR-6): If `unmatched_steps` is set on a custom classifier, an escalation classifier, a composite router, or the subagents overlay, then the system shall refuse to load the configuration.
- [ ] AC-012 (FR-6): If `judge_max_images` is set on an escalation classifier or a composite router, then the system shall refuse to load the configuration.
- [ ] AC-013 (FR-7): The classifier guide shall state that a positive `judge_max_images` does not trim the images.
- [ ] AC-014 (FR-7): The classifier guide shall state that `unmatched_steps` has no effect while `threshold_step` is 0.
- [ ] AC-015 (FR-7): The classifier guide shall state that a judged turn over a positive `judge_max_images` goes to the fallback target.

## Out of Scope

- Either setting on the composite router. Over the image limit, a composite turn would skip both the signal scoring and the tier the session already holds, and go to the efficient target, even in a session held on the capable one. Every other judge failure there keeps the held tier. `unmatched_steps` has nothing to multiply there, because a composite has no `threshold_step`. Both can be added later without breaking a configuration.
- Either setting on the escalation classifier or on the judge of a plain stage router. The escalation judge does not take them, and the issue does not ask for the stage router.
- Trimming or sampling images down to the limit. The routing library treats an excess as an error.
- Counting images in earlier messages or in tool results.
- Recommending values, or turning either setting on by default.

## Assumptions

- The subagents overlay takes `judge_max_images` because it is the same custom classifier under another table; leaving it out would make the two forms differ for no reason.
- FR-5 goes further than the issue. Without it, a turn over the limit would be counted as `invalid_reply`, although no judge was asked. The new outcome is an added value on an existing metric; no existing value changes meaning.
- Only images placed directly in the latest user message count. When that message is not the first one, images in the opening message still go to the judge, also with `judge_max_images = 0`. The documentation says so.
- Tool calls that follow an image-heavy user message are judged against the same message, so while each turn is judged they go to the fallback target too, until a new user message arrives. With `recent_turn_window` set, a message other than the opening one stops counting once it falls outside that window, and the judge is asked again. The documentation says so.
- Over the limit, nothing is retained for the session, in capability mode too, unlike other judge failures there. Under `user_turn`, a target kept from an earlier user turn still applies to the tool calls that follow. The documentation says so.
- The strong target as fallback in capability mode means a low positive limit sends image-heavy turns to the more expensive model. The documentation says so.

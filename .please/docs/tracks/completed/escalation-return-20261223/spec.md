# Return escalated sessions to the weak model

> Track: escalation-return-20261223

## Overview

An escalation router starts a session on the weak model and moves it to the strong model when a judge confirms that the session is in trouble. Today that move is permanent: once the trouble is solved, routine turns still run on the strong model until the session has been idle for an hour. Long active sessions, which cost the most, never go back.

This feature adds an optional return policy. An operator who turns it on lets the judge read strong-model turns too, and the session goes back to the weak model once the judge confirms that the hard part is over. The operator can also cap how long a session may stay on the strong model. An operator who does not turn it on sees no change.

Source: issue #940. Extends ADR-0005.

## Requirements

### Functional Requirements

- [ ] FR-1: accept an optional return policy on an escalation router, and route exactly as before when it is absent
- [ ] FR-2: accept four settings in the policy: the strong turn from which the judge may release the session, the number of consecutive release verdicts needed, an optional hard limit on strong turns, and an optional number of weak turns served without judging after a forced return
- [ ] FR-3: reject an invalid policy when the configuration loads, naming the setting at fault
- [ ] FR-4: judge completed strong turns after the one that escalated, from the configured turn onward, and return the session to the weak model after enough consecutive release verdicts
- [ ] FR-5: return the session to the weak model when it reaches the hard limit, then serve the configured number of weak turns without judging them
- [ ] FR-6: serve the completed strong turn when its judge call fails or is refused, count that turn toward the hard limit, and start the run of release verdicts again from zero
- [ ] FR-7: answer token-count requests and other probes with the model that the session's next turn starts on, without a model call and without changing the session
- [ ] FR-8: report a judged strong turn separately from a weak turn, an unjudged strong turn, and a judge failure, in the response headers, logs, and metrics that already report the routing reason
- [ ] FR-9: serve the turn live from the weak model when a strong turn that is being held for judging is cut off or exceeds the limits on held turns, and keep the session on the strong model for the next turn without counting the turn toward the hard limit
- [ ] FR-10: document the new settings and their costs in the escalation guide, the configuration reference, the routing design notes, and every maintained translation

### Non-functional Requirements

- [ ] NFR-1: keep live streaming for every strong turn that is not due to be judged or cannot be judged because the judge allowance is spent, and for all strong turns when the policy is absent
- [ ] NFR-2: charge each judge call on a strong turn to the existing per-session judge allowance, with no second allowance

## Acceptance Criteria

- [ ] AC-001 (FR-1): Where the return policy is absent, the system shall serve every turn after escalation live from the strong model with no judge call.
- [ ] AC-002 (FR-3): If the first judged strong turn or the number of release verdicts is missing or zero, then the system shall refuse to load the configuration.
- [ ] AC-003 (FR-3): If the hard limit is lower than the first judged strong turn, then the system shall refuse to load the configuration.
- [ ] AC-004 (FR-4): While a strong turn's number, counting the turn that escalated as number one, is lower than the configured first judged turn, the system shall serve that turn live with no judge call.
- [ ] AC-005 (FR-4): When the last needed release verdict arrives, the system shall serve that completed strong turn.
- [ ] AC-018 (FR-4): When the last needed release verdict has arrived, the system shall start the session's next turn on the weak model.
- [ ] AC-006 (FR-4): When the judge rules that a session with an unfinished run of release verdicts still needs the strong model, the system shall start that run again from zero.
- [ ] AC-007 (FR-4): When a released session gets into trouble again while its judge allowance is not spent, the system shall escalate it under the same rules as the first time.
- [ ] AC-008 (FR-5): When a session has had as many strong turns as the hard limit allows, the system shall start its next turn on the weak model.
- [ ] AC-009 (FR-5): While weak turns after a forced return remain in the configured number, the system shall serve them without a judge call.
- [ ] AC-010 (FR-6): If the judge call on a strong turn fails, times out, or returns an unusable answer, then the system shall serve the completed strong turn.
- [ ] AC-019 (FR-6): If the judge call on a strong turn fails, times out, or returns an unusable answer before the hard limit is reached, then the system shall start the session's next turn on the strong model.
- [ ] AC-020 (FR-6): If the judge call on a strong turn fails, times out, or returns an unusable answer during an unfinished run of release verdicts, then the system shall start that run again from zero.
- [ ] AC-011 (FR-6): If the session's judge allowance is spent, then the system shall still return the session to the weak model at the hard limit.
- [ ] AC-021 (FR-4): While the judge allowance that a strong turn draws on is spent, the system shall serve that turn live with no judge call.
- [ ] AC-012 (FR-7): When a probe arrives after a confirmed release, the system shall name the weak model.
- [ ] AC-013 (FR-7): When a probe arrives after the last strong turn the hard limit allows, the system shall name the weak model.
- [ ] AC-014 (FR-7): When a probe arrives after a strong turn that was judged but not released and the hard limit is not reached, the system shall name the strong model.
- [ ] AC-015 (FR-8): When a weak turn is served without judging after a forced return, the system shall not report a judge decision for it.
- [ ] AC-016 (FR-9): If a held strong turn is cut off before it completes, then the system shall send the client only the weak model's answer.
- [ ] AC-022 (FR-9): If a held strong turn is cut off before it completes, then the system shall start the session's next turn on the strong model.
- [ ] AC-017 (FR-10): The escalation guide shall state that a judged strong turn reaches the client only after it is complete and judged.

## Out of Scope

- Turning the policy on by default, or recommending values.
- Return policies for other routers. The stage and composite routers have their own.
- An option to fail the request when the judge call on a strong turn fails. The verdict decides the next turn's model, not whether this answer is good, and the weak turn has no such option either. It can be added later without breaking a configuration.
- Judging strong turns while they stream. The judge needs the completed turn.
- Keeping session state across a restart or a configuration reload.
- Separate escalation state for a parent and its delegated agents. They keep sharing one, as today.

## Assumptions

- The two settings that upstream leaves without a default, the first judged strong turn and the number of release verdicts, stay required, so an operator who writes the policy chooses both. The hard limit defaults to none and the unjudged weak turns to zero, as upstream.
- FR-6 goes further than the issue. Upstream does not count a strong turn whose judge call failed, so a session with a spent judge allowance could never reach its hard limit. This spec reads "hard limit" as one that holds in that case too, because the client did receive a strong answer. A cut-off strong turn is not counted, as upstream, because the client received the weak model's answer instead.
- The turn that escalates is served live and never judged, so a first judged strong turn of 1 behaves like 2.
- Judge calls on weak and strong turns share one allowance, 8 calls by default and never refunded, with a separate one for each delegated agent as today. Once every allowance in the session is spent, no verdict can escalate or release it: a session on the weak model stays there, and one on the strong model returns only at the hard limit. The documentation says so.
- A confirmed release takes effect on the next turn, because the strong turn that was judged is already complete.
- A strong model's own error answer reaches the client unchanged, as it does for an unjudged strong turn.
- Turning the policy on adds return instructions to the judge's prompt on weak turns as well, a custom prompt included. The documentation says so.
- As with escalation today, a session identifier is needed. Without one each turn starts on the weak model.
- Turns of one session wait for each other while a turn is held and judged. This is already true of weak turns, and with the policy on it also applies to judged strong turns, including those of delegated agents. The documentation says so.

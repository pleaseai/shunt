## Request received

Hello, and thank you for the request in issue #940. This is how we understand it.

**Request**: Once an escalation router moves a session to the strong model, the session stays there even after the problem is solved. You want an optional setting that returns the session to the weak model.

**Current status**: Accepted and being planned. The Switchyard 0.5.0 upgrade it depends on is merged.

**Impact**: Long active sessions keep paying for the strong model on routine turns. Nothing changes for anyone who leaves the new setting out.

**What to expect when it is on**:

- The session returns to the weak model after the judge confirms, on enough turns in a row, that the hard part is over.
- You can also set a hard limit on strong-model turns.
- A strong-model turn that the judge reads arrives only once it is complete, instead of streaming live.
- Judging strong-model turns uses the same per-session judge allowance as today, so you may need to raise it.

**Next step**: We will write the implementation plan, then start the work in this repository.

Please tell us if any of this does not match what you need. Thank you.

## Resolution report

Hello. The work for issue #940 is finished and is now in review.

**What the problem was**: Once an escalation router moved a session to the strong model, the session stayed there even after the hard part was solved. Routine turns in long sessions kept running on the more expensive model.

**What we changed**: There is a new optional setting, `[models.router.escalation.deescalation]`. When you add it, the session returns to the weak model after the judge confirms, on enough turns in a row, that the hard part is over. You can also set a hard limit on strong-model turns.

**How to check it**: Add the setting and run a session that escalates. The `x-gateway-routed-model` response header goes back to your weak model on the turn after the release or the hard limit. If you leave the setting out, sessions stay on the strong model as before.

**What to know before you turn it on**:

- A strong-model turn that the judge reads arrives only once it is complete, instead of streaming live. Other turns of the same session wait for it.
- Judging strong-model turns uses the same judge allowance as before, so you may need to raise `max_judge_calls`.
- Remove the setting before you go back to an older version of shunt. Older versions do not know it and refuse to load the configuration.

**Release status**: PR #946 is in review. The setting will be available in the first release after it is merged.

Please tell us if you find any problem. Thank you.

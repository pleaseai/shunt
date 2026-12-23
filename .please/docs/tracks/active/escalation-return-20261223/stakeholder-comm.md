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

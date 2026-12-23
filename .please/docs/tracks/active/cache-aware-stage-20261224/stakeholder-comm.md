## Acknowledgment

Thank you for the request. This is how we understand it.

**Request**: Let a stage router skip a change of model when losing the prompt cache would make the next call cost much more than staying.

**Current status**: Confirmed. The router does not consider cache cost today. We are planning an optional check, off by default.

**Impact**: Long conversations on a stage router can cost more than they need to. Nothing changes for anyone who does not turn the check on.

**What to expect**:

- The check needs some history in a conversation first, so the first few changes of model still go through.
- A change that a serious error forces always goes through.
- The check relies on model prices. A model with no known price is left alone until you set one.
- On subscription accounts the result is an approximation, because list prices stand in for quota.

**Next step**: We will report back on the issue when the change is ready.

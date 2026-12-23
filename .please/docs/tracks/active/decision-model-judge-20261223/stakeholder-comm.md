## Request received

Hello, and thank you for the request in issue #943. This is how we understand it.

**Your request**: Let a routing entry use a decision model as its judge. A decision model answers a question with fixed choices and gives a probability for each one, so the gateway does not have to wait for, or pay for, a written verdict.

**Current status**: The scope is defined and the implementation is being planned. Nothing has been released yet.

**What it will cover**: The composite router and the capability mode of the LLM classifier. You will be able to set the cutoff and replace the question. If the decision model fails or gives no usable answer, the turn is routed the same way it is today when a judge fails. Entries that do not use a decision model will not change.

**What it will not cover yet**: Judging escalation, and a second decision service format. We will also not recommend a decision model over a chat-model judge until the two have been compared on real traffic for latency, cost, and how often they agree.

**Next step**: We will link the pull request on the issue when it is ready for review.

If we have misunderstood any part of this, please tell us on the issue. Thank you.

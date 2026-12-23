## Request received

Hello, and thank you for the request in issue #943. This is how we understand it.

**Your request**: Let a routing entry use a decision model as its judge. A decision model answers a question with fixed choices and gives a probability for each one, so the gateway does not have to wait for, or pay for, a written verdict.

**Current status**: The scope is defined and the implementation is being planned. Nothing has been released yet.

**What it will cover**: The composite router and the capability mode of the LLM classifier. You will be able to set the cutoff and replace the question. If the decision model fails or gives no usable answer, the turn is routed the same way it is today when a judge fails. Entries that do not use a decision model will not change.

**What it will not cover yet**: Judging escalation, and a second decision service format. We will also not recommend a decision model over a chat-model judge until the two have been compared on real traffic for latency, cost, and how often they agree.

**Next step**: We will link the pull request on the issue when it is ready for review.

If we have misunderstood any part of this, please tell us on the issue. Thank you.

## Resolution report

Hello. The work for issue #943 is finished and is now in review.

**What the problem was**: The gateway could only ask a chat model where a turn should go. Each judged turn waited for a written verdict and paid for it, and a verdict in the wrong shape was lost.

**What we changed**: You can now register a decision model and name it as the judge of a composite router or a capability classifier. It returns a probability for each choice, and the turn counts as needing the strong model when the probability of that choice is above the cutoff. A composite router uses this result only when the turn's own signals do not decide. You can set the cutoff and replace the question.

**How to check it**: The LLM classifier guide has a complete example. Set the service address, the name of the environment variable that holds its key, and the model, then run `shunt check`. If the service fails, the turn is routed the way it is today when a judge fails.

**What to know before you use it**:

- The decision service receives part of the conversation: the opening task and the last 10 turns by default, including tool results and images.
- The probability is not calibrated. Start with the default cutoff and tune it on your own traffic.
- We tested against a simulated service only, not a live one. We have not compared latency, cost, or agreement with a chat-model judge, so we do not recommend one over the other.
- Before you go back to an older version of shunt, put the chat-model judge back. Older versions refuse to load a configuration that uses a decision model.

**What is not included**: Judging escalation, and a second decision service format.

**What changes if you keep a chat-model judge**: Routing stays the same. On a composite router, a judge call that fails is now counted as a failure in the judge metric even when the turn's own signals decide the route, so those numbers may rise.

**Release status**: PR #953 is in review. The feature will be available in the first release after it is merged.

Please tell us if you find any problem. Thank you.

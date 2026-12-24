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

## Resolution report

Hello. The work for issue #941 is finished and is now in review.

**What the problem was**: Each provider keeps a cache of the prompt for each model. When a stage router moved a conversation to its other model, that model had to read most of the conversation again at full price. The router did not consider this cost.

**What we changed**: A stage router can now check the cost before it changes models. If the move would cost more than staying, and losing the cache makes the next call more than a set number of times dearer, the conversation stays on its current model.

**How to turn it on**: Set `cache_aware = true` on the stage router. The limit is `max_cache_penalty`, with a default of `2.5`. A higher limit lets more moves through. When the check stops a move, the response header `x-gateway-route-source` says `cache_stay`, and the routing metrics use the same name.

**What to know before you use it**:

- The first few changes of model in a conversation always go through, because the check needs some history first.
- A move that a critical error or a compacted conversation forces always goes through.
- A model with no known price is never checked. GPT models need a price override, and adding one also turns on spend tracking.
- The check needs token counts that include cache use. It never stops a move to or from a Cursor model, or a Gemini or Antigravity model that shunt calls over the network, because shunt gets no such counts for them. On other providers that leave out cache use, it can block too little or too much.
- The result is an estimate for the next call only. It assumes the current model's cache is still warm. On subscription accounts, list prices stand in for quota.
- We tested against a simulated provider only. We have not measured savings on real traffic.
- Before you go back to an older version of shunt, remove both settings. Older versions refuse to load a configuration that contains them.

**What is not included**: The check on composite and auto routers.

**What changes if you do not turn it on**: Nothing. We sent the same 746 requests through `main` and this version without the new settings, and the results were identical.

**Release status**: PR #959 is in review. The feature will be available in the first release after it is merged.

Please tell us if you find any problem. Thank you.

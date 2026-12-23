## Request received

Hello. We received your request for two new LLM classifier settings, and this is how we understand it.

**Your request**: Let an operator choose how strictly the classifier treats a request that matches none of its rules, and limit how many images from the latest message go to the judge model.
**Current status**: Accepted. The scope is defined and the work is being planned.
**Impact**: Both settings are optional. A deployment that sets neither keeps today's behavior.
**What to expect**: A limit above zero does not drop the extra images. A message over the limit goes to the classifier's fallback model without asking the judge. A limit of zero leaves the images out and still asks the judge. The model that answers always receives every image.
**Not included**: The composite router will not take either setting. Over the limit, it would drop the model level that the session already holds.
**Next step**: We will post an update when the change is ready for review.

Please tell us if any of this does not match what you need. Thank you.

## Resolution report

Hello. The work for issue #942 is finished and is now in review.

**What the problem was**: The LLM classifier always treated a request that matched none of its rules the same way, and it sent every image in the latest message to the judge model. Operators could not change either one.

**What we changed**: There are two new optional settings.

- `unmatched_steps` sets how strictly an unmatched request is treated. `2` favors the strong model, and `0` adds no extra strictness. It has an effect only when `threshold_step` is above zero.
- `judge_max_images` limits the images the judge receives. `0` sends the judge the text without the images. With a higher limit, a message over the limit goes to the fallback model without asking the judge.

**How to check it**: Set `judge_max_images = 1` and send a message with two images. The `x-gateway-route-source` response header says `classifier_fail_open`, and `x-gateway-routed-model` names your fallback model. If you leave both settings out, routing works as before.

**What to know before you use them**:

- In `capability` mode the fallback is the strong model, so a low image limit sends messages with many images to the more expensive model.
- The composite router does not take either setting.
- Remove both settings before you go back to an older version of shunt. Older versions do not know them and refuse to load the configuration.

**Release status**: PR #950 is in review. The settings will be available in the first release after it is merged.

Please tell us if you find any problem. Thank you.

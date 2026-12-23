## Request received

Hello. We received your request for two new LLM classifier settings, and this is how we understand it.

**Your request**: Let an operator choose how strictly the classifier treats a request that matches none of its rules, and limit how many images from the latest message go to the judge model.
**Current status**: Accepted. The scope is defined and the work is being planned.
**Impact**: Both settings are optional. A deployment that sets neither keeps today's behavior.
**What to expect**: A limit above zero does not drop the extra images. A message over the limit goes to the classifier's fallback model without asking the judge. A limit of zero leaves the images out and still asks the judge. The model that answers always receives every image.
**Not included**: The composite router will not take either setting. Over the limit, it would drop the model level that the session already holds.
**Next step**: We will post an update when the change is ready for review.

Please tell us if any of this does not match what you need. Thank you.

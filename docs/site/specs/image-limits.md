# Images in long sessions: shrinking, byte limits, and refusals

Status: **implemented** (2026-12-18; the user chose this plan that day,
after a survey of other harnesses, section 2). Client protocol 5.2.0 and
plugin protocol 4.7.0 add one event and one replay-cut cause. There is no
session history or `config.toml` change.

## 1. Problem

Every model with image input had a limit of 20 images and 20 MB an image
for every provider. The models crate (`capabilities_from_catalog`) set it
when it added models.dev discovery; no provider's documentation gave it.
Anthropic takes 600 images a request (100 on a model with a 200k-token
context window); 20 a message is claude.ai's limit, not the API's.

The engine kept each request within that count by replacing the oldest
images with a placeholder. A session that read a few screenshots past 20
changed the start of its prompt. The engine checked whether reasoning could
be replayed before that replacement ran. Anthropic then dropped the earlier
thinking (`input_transformations`, `prefix_binding_mismatch`) and read the
whole prompt again without the cache. That is the mid-run "earlier thinking
no longer sent" of 2026-12-01 that led to this spec.

## 2. What other harnesses do

Surveyed on 2026-12-18:

- **No count.** None caps images at 20. Codex, Cline, and gemini-cli cap
  no count. pi keeps each provider's documented count (Anthropic 600 or
  100, OpenAI 1,500). opencode learns a count from a provider's refusal.
- **Shrinking once.** Codex (2048 px), opencode (2000 px, 5 MB), and pi
  (2000 px, 4.5 MB) shrink an image once, when it comes in, so its bytes
  never change afterwards.
- **Old images.** opencode removes the oldest once a request's images pass
  25 MiB, down to 15 MiB, and the placeholder says to read it again. Cline
  drops the newest past 8 MB. Codex and gemini-cli drop images only when
  they compact.

## 3. Decisions

The user's rule: shrink images and keep requests within byte limits; when
a model says a request has too many images or too many bytes, read the
limit from its refusal and remove the oldest images.

1. **The engine removes no image for a count of its own.** Each model's
   image `max_count` is the provider's documented count:
   - Anthropic 600, or 100 at a context of 200k tokens or less;
   - OpenAI 1,500, Bedrock 20, Azure Chat 10 and Responses 50;
   - Cohere 20, Gemini 3,600, Vertex 3,000.

   A client checks one message's attachments against it. Its `max_bytes`
   is the provider's limit for one image: Anthropic 7.5 MiB (10 MB of
   base64), Bedrock 3.75 MiB, Vertex 20 MiB, the rest 20 MiB. Cookie's own
   Vertex settings no longer cap a request at 20 images and 7 MiB an image
   (3,000 and 30 MiB). PDFs, audio, and video keep their counts.
2. **An image is sent as a copy of at most 2000 px a side and 3.75 MiB**
   (`crates/engine/src/model_image.rs`):
   - The copy is a JPEG when the image was one, and a PNG otherwise.
     New copies apply the original’s EXIF orientation to their pixels.
     Copies already kept for replay do not change.
   - While the copy is still over 3.75 MiB, it becomes a JPEG if it has no
     transparent pixel, and is then made smaller by a quarter at a time,
     down to 256 px.
   - The session tree keeps the copy beside its blobs, in `model-images/`,
     named after the original's digest and the 2000 px edge. Every later
     request sends the same bytes, even with a newer `image` crate.
   - The original is left as it was, for the user and for `read_artifact`.
   - An image that does not decode, or that no copy can fit, is sent as it
     is (marked `.none`, so it is not tried again).
   - Collecting an unreferenced blob removes its copy or `.none` marker too.
   - 2000 px stays within Anthropic's stricter size for each image of a
     request of more than 20, which 2,576 px would not.
3. **A request's images stay within 18 MiB of file bytes** (24 MiB of
   base64, under Anthropic's 32 MiB request):
   - Over that, the oldest images go in whole chunks of at least 7 MiB.
   - The chunks are counted from the oldest image, so they never change as
     images are added. The boundary therefore moves once per 7 MiB added,
     not on every request.
   - The latest user message's images go last.
   - A removed image reads `[image removed to fit the request; read it again
     with a tool if you need it]`.
4. **A refusal for the request's images teaches a limit**
   (`image_limit_from_error`). It counts only for a request with no reply
   output yet, an `invalid_request`, `context_length`, or `unsupported`
   refusal, or an HTTP 413:
   - **Too many images.** The limit is the number the refusal names before
     "images", or after "max"/"maximum"/"limit", when it is less than the
     number sent. A refusal that names no number teaches half the count
     sent. Anthropic's "many-image requests" teaches 20.
   - **A request too large.** HTTP 413, a vendor code with `too_large`, or
     a message naming the request's (or the payload's, or the total's)
     size teaches three fifths of the image bytes sent. A refusal about
     tokens does not count.
   - **One image too large** teaches nothing, since removing older images
     does not mend it.

   The engine records `image_limit_learned { attempt_id, resolved_model,
   max_count?, max_bytes? }` after the attempt's `attempt_abandoned`. The
   limit is the tighter of what this refusal and earlier ones taught. The
   attempt is then sent again, up to 3 times an entry; these retries do not
   count against the retry budgets.

   Every request to the same provider model whose context holds the record
   stays within the limit. Its oldest images go in chunks of half a learned
   count, or two fifths of learned bytes. The record lives in the session
   log, so a restarted daemon builds the same request. A compaction ends
   the context the record is in, and with it the learned limit, as opencode
   clears its own then.
5. **The prefix is fingerprinted after the media pass.** The images that do
   not fit the model, and those removed, are placeholders before the engine
   compares a replayed turn's prefix. A removal is then a cut the engine
   finds itself.

   When a cut's prefix changed only by the images removed (the history
   without the removal would not have cut it), its cause is the new
   `media_trimmed`. Its row reads "earlier thinking no longer sent · older
   images were removed to fit the request".

## 4. Changes on upgrade

The first request of a session after the upgrade changes the start of the
prompt once, and cuts the earlier thinking of a model that binds it, when
the session has:

- an image over 2000 px or over 3.75 MiB, now sent as its copy;
- more than 20 images, which are no longer removed by count;
- or an image that did not fit the model, whose placeholder now counts in
  the fingerprint.

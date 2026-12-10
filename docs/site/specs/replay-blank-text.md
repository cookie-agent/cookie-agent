# Blank assistant text: history, display, and native replay

**Status: proposal.** The witnessed OpenAI Responses case has a tested SDK fix. The change to how Cookie commits and displays turns, and the remaining provider work below, are proposed, not implemented.

## Problem

Cookie's completed-turn accumulator drops whole whitespace-only `Text` parts when at least one other part survives. A continuation marker counts as a surviving part. This started as a fix for blank transcript rows; it also changes the normalized history passed back to models. The provider artifact is separately persisted, unchanged. Both can be intact and still disagree.

In the reported turn, the Responses message was `final_answer` with an empty `output_text`. The normalized turn held only the SHA-256 witness of that message. A fallback was harmless there, but an otherwise identical mismatch on a tool continuation can lose or invalidate required provider state. It is not safe to turn off validation.

## Adapter audit (oven-sdk d209b8b)

| Source format | Behavior with Cookie-filtered history |
| --- | --- |
| OpenAI, compatible, and Azure Chat Completions | The shared Chat codec already tolerates the blank-content case. Keep its existing regression and reasoning/tool checks. |
| OpenAI Responses (including ChatGPT) | Ordered part comparison rejects an omitted `output_text`. A message with a phase, annotations, or logprobs has a whole-item hash that can prove what was omitted. Not every message has one. |
| Azure Responses | Compares semantic text as well as an artifact fingerprint and witness. A nonempty whitespace block removed by Cookie can fail the text comparison despite an intact fingerprint. Both Responses targets read both source formats. |
| Anthropic Messages family (including Claude on AWS and MiniMax) | Matches native blocks against normalized parts in order. Nonempty whitespace before a tool call can misalign the sequence. With required replay, reasoning, a tool call, and no later user turn, invalid replay can stop request encoding. Also check the source codec's treatment of exactly empty blocks, independent of Cookie's filter. |
| Bedrock Converse | Compares text blocks exactly. Mismatch can cause reconstruction without native reasoning. Converse and ConverseStream share capture semantics. |
| Gemini and Vertex | Both native codecs and the shared cross-format decoder compare text. A mismatch can discard thought signatures. A Vertex call marked as requiring its captured signature fails locally rather than dispatching without it. |
| Cohere v2 Chat | Both a fingerprint and content equality are checked. The fingerprint alone can survive Cookie's filter; reconstructing that turn may emit no assistant message. |
| Open Responses (SDK only) | Combines a fingerprint with semantic comparison. Annotations are positional: a source beside an omitted text part must not be rebound to a neighboring part. Not currently wired into Cookie. |

These are source-level trigger conditions, not a count of production incidents. The failure follows the artifact's source format, not just the model selected for the next request.

## Recommended design

1. **Do not edit a completed model turn to suppress a transcript row.** Commit the ordered parts the collector received, including blank `Text` and its metadata. Keep the native artifact unchanged. No protocol field, format bump, or session-log migration is needed. This prevents new Cookie-induced mismatches even in adapters without a whole-message hash. The SDK collector already retains these blocks. Keep partial/aborted-turn salvage a separate policy: it is not a completed, replayable turn.
2. **Filter at presentation.** When building visible children, suppress the standalone blank text child. Continue using original content indices for attachments, citations, media, cache markers and tool ownership. Do not trim text containing any visible character, and do not filter individual deltas (a space can become `" hello"`). Check live streaming, sealed full/reduced transcripts, and reload. The saved turn can be all blank without producing a phantom visible answer.
3. **Support already-filtered histories where the source format can prove the original.** Validate the envelope and the provider-specific witnesses; compare an exact or narrowly defined projected sequence. The only permitted omission is the old *whole blank text part* rule. Do not ignore reasoning, refusal, sources, tools, missing witnesses, or ordering. Bind the omitted slot to its original message, not a hash elsewhere in the turn. Return the original native items, not their comparison projection. For an unwitnessed omission that is indistinguishable from an inserted native block, retain existing fallback or fail closed for required continuation state. No rewrite-on-read and no guessed signatures.
4. **Keep source-specific checks where they belong.** Use `is_semantic_text` for the definition of a blank, not as a license for every codec to accept more artifacts. Azure/Cohere/Open Responses have fingerprint paths to examine; check exactly what each fingerprint binds. A Vertex signature witness for a call is not a fingerprint of its neighboring text. Where a codec uses positional metadata (Anthropic cache markers, Open Responses citations), map back to the validated native position. For Anthropic verify that even an unfiltered, exactly empty captured block round-trips; fix the codec if it does not.

### Why not skip blanks on both sides everywhere?

OpenAI's existing negative test inserts an empty `output_text` between `"a"` and `"b"` in a bare native message. A broad whitespace exception makes that mutation replay successfully. Keeping exact new history and allowing only verifiable omissions in old history solves the reported case without giving up that test. A hash calculated only from the artifact and stored beside it is not independent evidence.

## Rollout and acceptance

- First, land the witnessed OpenAI Responses compatibility fix and update the SDK pin. The saved turn must decode to its original item unchanged. Unknown fields, forged or missing witnesses, changed substantive text, and inserted bare blank slots must still fail.
- Next, change Cookie's completed-turn accumulator and its display projection together. Show with fixtures that signed reasoning + blank text + tool call survives commit, reload and next-request encoding, without displaying a blank row or moving a tool or attachment index. Retain all-blank histories and whitespace embedded in real text verbatim.
- Exercise each codec through capture → commit → restore → next request. Assert native replay disposition **and actual outgoing blocks** for exact lossless histories and witness-verifiable old histories. Cover same-format and supported cross-format targets, optional vs required replay, empty and newline-only text, changed tool arguments, invalid signatures, and orphaned annotations. For old histories lacking evidence, test the documented fallback or refusal explicitly. No live-provider call is needed to verify local encoding.

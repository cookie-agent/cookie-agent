# Streaming large files between machines

**Status: implemented (runtime protocol 1.24.0).** A large file can travel in one streaming upload and one simultaneous streaming download through Cookie's existing daemon address. WebSocket still controls the operation; only the file bytes take a different route. Neither machine needs an inbound port. There is no new tool, permission, or user setting for streaming.

## Which transfers change?

| Transfer | Route |
|---|---|
| A regular file copied on one runtime | Keep the local copy. |
| A known-size regular file of **1 MiB or larger** between two dial-in runtimes that both advertise HTTP streaming and can reach the listener | Use the HTTP relay below. |
| A small file, an unknown size, an older runtime, or no usable HTTP route | Keep the existing relay. |
| Folders, artifact sources, and browser uploads or downloads | Unchanged in the first version. |

The [existing transfer](../engine/machines.md#transfer) already reads one chunk while writing the previous one. Its cross-machine path still sends a request and reply for each chunk of up to 1 MiB on each leg, with the bytes encoded as base64. The HTTP path removes that encoding and those round trips. It does not change how much data the user is allowed to transfer.

## A copy from A to B

1. **Approve the same operation as today.** Over the existing control connection, the daemon prepares the source and destination, checks the known size against `[transfer] max_bytes`, obtains any required permission, and reserves the destination using the existing overwrite rules. The HTTP requests never choose a filesystem path.
2. **Connect the reader first.** The daemon gives B a short-lived, download-only ticket. B opens a `GET` and the daemon signals over the control connection that the reader is waiting. This signal does not depend on a first body byte. The download is a single response even when its body arrives in many pieces. The daemon then gives A an upload-only ticket and A opens a `PUT`. Both use the same daemon host, port and configured base path as their WebSocket connection (`wss` → `https`, `ws` → `http` where plaintext is already permitted). No TLS downgrade or redirects.
3. **Pass the bytes as they arrive.** A reads a bounded piece at a time; the daemon forwards raw bytes; B writes them to a temporary file. These are **pieces of one HTTP body**, not separate requests. Reads and writes can have different sizes and need no per-piece acknowledgement. A slow B must slow A down rather than fill daemon memory. Bound both the bytes buffered per transfer and the number of active relays. Do not spool the file on the daemon or depend on HTTP/2, HTTP trailers, or a proxy buffering the whole upload. A proxy deployment must allow streaming on these routes.
4. **Verify, then publish.** A reports the count and SHA-256 of the bytes it actually sent over the control connection. The daemon enforces the approved length and byte limit as bytes pass. B checks its count and digest against the source summary. Only then may B commit the temporary file using the existing destination checks and atomic publish. An HTTP success or end-of-body alone is **not** a successful transfer: the tool reports success only after B confirms the commit. Progress and cancellation stay on the control connection.

## Failure and access rules

- Tickets are single-use, one per leg, and bound to the approved transfer, direction, and runtime connection. Send the secret in an authorization header, never a query string or logs. Do not reuse daemon-wide credentials, browser cookies, or share links. Expiry limits starting a leg; a healthy large copy must not expire merely because it takes a long time.
- **Before any file bytes flow**, if streaming is unavailable, tear down both legs and use the existing relay under the same approval and limits. Never turn a permission or size refusal into a fallback. Start the source only after B is attached; bound the time spent waiting for either side.
- **After bytes start**, a disconnect, stalled peer, cancellation, size change, or checksum mismatch aborts both legs and discards the uncommitted destination. Do not automatically resend from zero. If B committed but the acknowledgement was lost, report that the outcome is unknown rather than claiming the old file was preserved or retrying over it. Release relay slots, handles and tickets on every exit; a lost control connection cannot leave an authorized relay running.
- Resuming from a saved offset, direct machine-to-machine connections, and mixing HTTP on one leg with WebSocket on the other are out of scope. Buffering in chunks does not imply resumability.

The native daemon accepts up to eight HTTP relays at a time. Each has four
64 KiB slots for queued payload (256 KiB per copy, excluding socket and HTTP
library buffers). A new relay has 15 seconds for both legs to attach; once
attached, it can stay open as long as bytes keep moving, with a 30-second
idle timeout. When all slots are in use, a new transfer can use the existing
chunk route instead.

## Why start at 1 MiB?

We timed copies between two real coding-runtime processes on Linux using debug
builds, an in-process daemon, and a loopback proxy. Each cell below is the
median tool time of three copies (seconds), old WebSocket → HTTP. The delayed
proxy adds 20 ms each way to both runtimes, including to WebSocket control
messages. The 256 KiB row used a provisional lower cutoff to measure that case.

| File | Loopback, no added delay | Simulated 40 ms round trip per runtime |
|---|---:|---:|
| 256 KiB | 0.155 → 0.070 | 0.400 → 0.368 |
| 1 MiB | 0.409 → 0.187 | 0.633 → 0.448 |
| 4 MiB | 1.414 → 0.390 | 1.773 → 0.723 |
| 16 MiB | 4.511 → 1.543 | 6.323 → 1.856 |

At 256 KiB the delayed-link advantage was only about 8%; at 1 MiB and above
it was at least 29% in both setups. We chose **1 MiB** rather than paying for
two HTTP connections on smaller copies. This is a tuning decision, not a
protocol constant or a promise about every network.

At 16 MiB on the delayed link, throughput rose from **2.5 to 8.6 MiB/s**.
Across the daemon, test proxy and both runtimes, median CPU time fell from
7.50 to 3.39 CPU-seconds. Median sampled daemon/proxy RSS growth was about
8.1 vs 1.1 MiB; this is not a hard process-memory bound. Both routes wrote
about 76 KiB of daemon-side metadata, not 16 MiB of payload. The median of
each run's p95 for an independent directory-list request was 87 vs 52 ms.
These are shared-host measurements, not release builds, TLS timings or a
physical WAN test. The proxy closed HTTP connections between requests and
did not simulate connection-handshake latency or packet loss.

To reproduce, run the ignored Linux integration test
`remote_runtime::stream_bench::linux::compare_streaming_file_transfers` with
`--ignored --nocapture`. Set `COOKIE_STREAM_BENCH_LEGACY` to the path of a
pre-1.24 debug `cookie` binary to use the chunk route; leave it unset to
use the current runtime. `COOKIE_STREAM_BENCH_DELAY_MS` sets one-way delay.
Each sample verifies the destination digest outside the timer. Small-file
samples on the current build use WebSocket by design.

## Correctness checks

Two real transfers can write temporary destination bytes before either upload
finishes; an independent chat completes while they are held there. Integration
tests cover local and small-file routing, overwrite refusal, pre-byte fallback,
interruption after bytes arrive, and a lost commit acknowledgement after the
file has actually been published. Lower-level tests cover slow-receiver
backpressure, ticket reuse and direction, incorrect length/digest, idle
expiry, cancellation, and listener shutdown. The large-file integration case
also checks that the daemon's data directory contains none of the payload.

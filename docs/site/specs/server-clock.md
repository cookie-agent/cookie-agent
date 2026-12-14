# Server clock: times by the daemon's clock

Status: **implemented** (2026-12-14; client protocol 4.3.0). The design is
the UX review of 2026-12-12 (finding 46), approved by the user on
2026-12-13 via the UX review.

## 1. Problem

Every event, session, and job time a client shows comes from the daemon's
clock, but the web page measured "5m ago", "running for 12s", and the
other relative times and timers against the browser's own clock
(`Date.now()`). One of the user's devices ran 35–115 s ahead of the daemon
from 2026-11-02 to 2026-12-10, so its labels were off by up to two minutes:
a run that had just started read "running for 1m 55s", and a session that
had just finished read "2m ago".

## 2. Design

- The `handshake` reply adds `server_time`: the daemon's clock when it
  answered (`jiff::Timestamp`, RFC 3339). It is optional, so an older
  daemon simply sends none.
- The web page notes its own clock just before the handshake and when the
  reply arrives, and takes the daemon's clock to be `server_time` at the
  midpoint of the two: the offset is `server_time − midpoint`. The error
  is at most half the round trip, a fraction of a second, far below the
  skews seen.
- Every time the page measures against "now" (relative times, elapsed
  timers, the session list's sort clock, "ago" labels in the views) reads
  the corrected clock, `browser::now_ms()` and `clock::now()`, which add the
  offset. Each new connection measures it again; without a `server_time`
  the offset stays 0.
- Times the page only stores or sends (outbox keys, retry deadlines, the
  WebSocket's own timers) keep the browser's clock: they are compared with
  each other, never with the daemon's.

## 3. Decisions

Approved by the user on 2026-12-13 via the UX review:

- Correct times by the server's clock from the handshake, rather than
  asking the user to fix the device's clock.

Made while implementing:

- The offset is applied below a threshold too: there is no reason to show
  a known-wrong time, and the correction is cheap.
- The TUI runs on the daemon's machine or one that keeps its clock with
  the system, so it does not use the field.

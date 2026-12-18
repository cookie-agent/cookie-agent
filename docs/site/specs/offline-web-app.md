# The web app offline: cached files, cached sessions, and fetching on push

Status: **implemented** (2026-12-17; the user took every recommendation in
section 7; all three phases landed that day, section 10 has the notes). Three phases, each shipped on its own:
the app opens without a network (phase 1), recent sessions are kept in the
browser (phase 2), and the service worker fetches a notified session's new
events when the push arrives (phase 3). Client protocol minor bumps in
phases 1 and 2, a new daemon HTTP route and push payload field in phase 3;
no session history or `config.toml` change.

## 1. Problem

The installed web app is only a window onto a live connection:

- **It does not open without a network.** The service worker caches nothing
  ([web client](web-client.md) section 9), so with no network, or a daemon
  that does not answer, tapping the app or a notification shows the
  browser's own error page.
- **A first connection that fails stops there.** A launch that cannot reach
  the daemon ends on the connect screen's error. Only a connection that
  dropped after working redials by itself.
- **Nothing of a session outlives the page.** Sessions live in the page's
  memory. When a phone closes the page in the background, which it does
  often, the next launch reads the session list and the open session from
  the daemon again before it shows anything.
- **A notification's news is not on the phone.** The push says a run
  finished, with a 160-character preview, but the turn itself is read only
  after the tap, the app's start, the connection, and the session's read.

Since 3542c110f, a page still alive in the background shows a clicked
notification's session at once and redials at once after 30 seconds hidden
([push notifications](push-notifications.md) section 9.3). This spec covers
the page that is gone, and the network that is.

## 2. Goals and non-goals

Goals:

- The app opens with no network, from its own files, and connects by itself
  once the daemon answers.
- The session list and recently viewed sessions show at once on launch,
  online or not, read-only until the connection is back.
- Back online, the page reads only what is new since its copy.
- A tapped notification opens with the turn it announced already on the
  phone, when the service worker could fetch it as the push arrived.
- The page never runs a build other than its daemon's for longer than one
  reload.

Non-goals:

- Sending, approving, or anything else that changes the daemon while
  offline. The composer keeps what is typed (drafts already outlive the
  page); sending waits for the connection as it does now.
- Older history the user scrolled back to, beyond the newest window (D4).
- Files and folders shown in a transcript (assets, attachments, cut tool
  results): they are read from the daemon as now, and say so offline.
- The TUI, and share guests' pages, which cache nothing.
- Background sync on a schedule (Periodic Background Sync): only a push
  wakes the service worker.

## 3. Phase 1: the app opens offline

### 3.1 The service worker caches the app's files

`sw.js` keeps one Cache Storage cache per build, named `cookie-app-<build>`
(the stamp `scripts/build-web.sh` already writes on its last line).

- **Hashed files** (the WebAssembly, JS, CSS, and other files whose names
  carry their content's hash, which the daemon serves `immutable`): cache
  first. A miss is fetched, stored, and returned. They never go stale.
- **`index.html`** (the navigation request): **D1** decides between network
  first with a timeout, and cache first.
- **Unhashed files** (`sw.js` itself, the manifest, icons, screenshots):
  network first, falling back to the cache, as `index.html` with the
  network-first choice.
- Still left to the browser, as now: other origins, `/ws`, `/runtime`,
  `/plugins/`, `/s/`, the new phase 3 route, and anything that is not
  `GET`.
- **Install** stores `index.html` and the hashed files it names, so the
  first launch after an install or update works offline. `build-web.sh`
  stamps the list of those files into `sw.js` beside the build, the same
  way it stamps the build.
- **Activate** deletes every `cookie-app-*` cache but its own.

The worker still calls `skipWaiting` and `clients.claim`, and the page
still registers it with `updateViaCache: "none"`, so a new build's worker
replaces the old one on the next check.

### 3.2 The page and its daemon stay on one build

The daemon embeds the web bundle it serves, so it knows that build's stamp.

- **`ServerHello.web_build`** (client protocol, next minor): the stamp of
  the bundle the daemon serves; absent when it serves none. `build-web.sh`
  writes the stamp into `index.html` as `<meta name="cookie-web-build">`
  too, after computing it from the unstamped file, so the page knows its
  own.
- When the page connects to the daemon that serves it (`plugins::serves_page`
  already tells) and the two stamps differ, it is running a cached old
  build. It asks its worker to update (`registration.update()`), waits for
  the new worker to take over or two seconds, and reloads once. The reload
  is remembered in `sessionStorage` by the pair of stamps, so a daemon whose
  bundle is broken cannot make the page reload in a loop.
- A page connected to another daemon (a notification's `push_daemon_url`)
  does not compare: that daemon does not serve it.
- Client protocol versions are backward compatible, so the old build talks
  to the new daemon safely until the reload.

### 3.3 A first connection that fails waits for the daemon

A launch with a stored URL and token (`connects_by_itself`) that cannot
reach the daemon (the socket does not open, or the handshake times out)
goes to `Reconnecting` with the shared backoff, as a dropped connection
does, instead of `Failed`. The `online` event, the tab showing again, and
**Retry** redial at once, as now. The connect screen shows the reconnect
state over the daemon's URL with a **Change** link to the form.

A refused token, or a daemon that refuses the protocol, still ends on
`Failed`: waiting would not change either.

Before phase 2, an offline launch shows this waiting screen; with phase 2,
the cached workspace (section 4.4).

## 4. Phase 2: recent sessions are kept in the browser

### 4.1 What is kept

The page keeps, per daemon, in one IndexedDB database (`cookie-cache`):

- **The session list:** the `session.list` answer the sidebar shows, with
  the session trees of the cached sessions (section 4.2), so their rows,
  titles, projects, pins, and unread marks show.
- **Sessions:** for each session of the **8 most recently viewed trees**
  (the trees the page already keeps subscribed, `RECENT_SUBSCRIBED_TREES`;
  **D2**), its newest window and everything after it:
  - the `from: "tail"` answer the page opened it with: `window` (`header`,
    `older_cursor`, `gap`), `events`, `cut`, and `spans`;
  - every stored event that arrived after it, with its `cut` and `spans`;
  - `last_seq` and `last_event_at`, the cursor to read on from;
  - its size, and when it was last viewed.
- **Not kept:** live deltas of a reply still streaming (the next read has
  them), older pages read by scrolling (**D4**), and whole cut results read
  with `event.read`.

Events are kept as the protocol sends them (JSON of `StoredEvent` and the
answer's types), not as the page's projection: the protocol is versioned
and stable, so a cache written by one build is read by the next.

**Limits (D3):** 2 MiB per session and 32 MiB per daemon. A session over
its limit drops its copy and opens from a fresh tail read next time (it is
not trimmed from the old end, which would leave its `header` wrong). Over
the daemon's limit, the least recently viewed trees go first.

### 4.2 Writing

- The page writes a session's copy when its tail answer arrives, and appends
  events as they arrive, batched: at most once a second, and at once when
  the page is hidden (`visibilitychange`) or leaves (`pagehide`), since a
  phone may close a hidden page without warning.
- A tree leaving the 8 recent ones, a session deleted or archived, or
  `stale_cursor` drops that copy.
- Two tabs of the page write the same database: a write never replaces a
  copy with one whose `last_seq` is older.
- **Forget** (Settings › This browser) deletes the daemon's whole cache, as
  it deletes its token. A share guest's page writes nothing.

### 4.3 The daemon's identity

- **`ServerHello.store_id`** (client protocol, next minor): a random id the
  daemon makes once and keeps in its data root. A cache is kept under the
  daemon URL and this id; a connection that answers with another id (a
  different daemon now at that address, or a data root started afresh)
  deletes the cache for that URL before anything of it is shown again.
- Until the first connection answers, the page shows the copy kept under
  its URL: the id cannot be checked before then.

### 4.4 Launching from the cache

1. Before connecting, the page reads the cached list and the session it is
   about to open: a notification's `#session=`, else the last one open.
   Other cached sessions are read when opened.
2. It folds them into the store as it folds a tail answer (`header`, then
   events), and shows the workspace with the reconnecting pill: the same
   screen as a dropped connection today, so everything that needs the
   daemon is already disabled or waits.
3. A session opened from the cache that has none shows the transcript's
   loading skeleton until it is read.

### 4.5 Reading on from the copy

When the connection is up, each cached session the page subscribes reads
on from its copy: `event.subscribe` with `cursor: last_seq`,
`cursor_timestamp: last_event_at`, the display view, and a byte budget.

- **Resume or tail** (client protocol, next minor; **D6**): `cursor` with
  `max_bytes`, which today only `from: "tail"` takes, means "the events
  after the cursor if they fit in `max_bytes`, else a tail answer". The
  answer to the second case carries `window`, and the page replaces the
  copy with it. Without it, a phone offline for a day would read the whole
  day's events of every cached session to catch up.
- `stale_cursor` (a revert since): the copy is dropped and the session
  reads its tail, as now.
- A session whose copy shows a run going reads its tail instead, as a
  reconnect already does: only a fresh read gets the reply streaming now.
- The session list is read again whole, as now (**D7**).

## 5. Phase 3: the service worker fetches on push

### 5.1 A ticket in the push

The push payload gains `fetch`, for the session it names:

```json
{
  "v": 1,
  "kind": "settled",
  "session": "01JB…",
  "fetch": { "ticket": "q9Zk…", "expires": "2026-12-17T14:12:11Z" },
  "…": "the other fields, as now"
}
```

- `ticket` is `HMAC-SHA256(daemon token, "cookie-push-events/1" ‖ session
  ‖ expires)`, cut to 128 bits, base64url: derived like the page ticket
  and folder keys ([folder artifacts](folder-artifacts.md) section 6.1).
  Nothing is stored; rotating the token revokes every ticket.
- It opens one session's display view, read-only, until `expires`: the
  push's own lifetime (the push service's TTL: a day, or an approval's
  deadline) and 10 minutes more for delivery retries and the fetch
  (**D8**). A push can arrive hours late (a phone that was off, Android
  holding normal-urgency pushes), and the ticket must still work then.
- The payload stays under its 3 KiB cap: the ticket adds about 80 bytes.
- A worker that does not know `fetch` ignores it.

### 5.2 The route

`GET /push-events/<session>?expires=…&cursor=…&cursor_timestamp=…`, with
the ticket in the `cookie-push-ticket` request header, on the daemon's
listener (not the `[public]` one; **D9**). The ticket is not in the URL, so
access logs on the way (a reverse proxy's, a tunnel's) do not keep it:

- Answers what `event.subscribe` would, as JSON: the display view, resume
  or tail within 256 KiB (`HISTORY_WINDOW_DEFAULT_BYTES`), or a tail
  without `cursor`. It registers no live tail and takes no ownership.
- Refuses with 404 an expired or wrong ticket, a ticket for another
  session, or an archived or deleted session, without saying which.
- Sends `Access-Control-Allow-Origin: *` and no credentials: the ticket is
  the whole authority, and the worker's origin may differ from the daemon's
  (a page served by one daemon receives another's pushes). The header makes
  a cross-origin request preflighted: `OPTIONS` answers 204 allowing `GET`
  and `cookie-push-ticket`, and says nothing about the session.
- `Cache-Control: no-store`, the same `Referrer-Policy` as `/s/`.

### 5.3 The worker

On a push with `fetch`:

1. It shows the notification first, as now: the fetch never delays or
   prevents it.
2. Inside the same `waitUntil`, it reads the session's cursor from the
   cache (section 4.1) and the daemon URL the page mirrored for it (the
   page writes `push_daemon_url` to IndexedDB too, since a worker cannot
   read `localStorage`), and fetches the route with a 20-second timeout.
3. It writes the answer as it came to an `inbox` store, keyed by session,
   without decoding events: only the page folds events.
4. A failure (offline, expired, refused) is dropped silently: the page
   reads the session itself on open, as without this phase.

The page merges a session's inbox entries when it opens that session or
reads its copy: events after its `last_seq` are appended, a tail answer
replaces the copy, and entries older than the copy are discarded.

A push for the session open in a visible page needs no fetch, but the
daemon does not push to a user who is watching (push notifications
section 8), so the worker does not check.

## 6. Security and privacy

- **Transcripts are stored on the device, unencrypted,** in the page's
  origin storage, as the token already is (**D5**). Anyone with the
  unlocked device and the browser's developer tools, or with the device's
  storage, can read the cached sessions: tool output, file contents, and
  commands included. **Forget** deletes them; clearing the site's data in
  the browser does too.
- Only the page's origin reads the cache, and whatever can read the
  origin's storage can already read the daemon token beside it: the cache
  adds no new reader. A share guest's page writes none.
- The push ticket travels inside the end-to-end encrypted payload: the
  push service cannot read it. Push notifications section 11's "the
  service worker has no token and makes no daemon request" becomes: it
  has no token, and makes one request, with a ticket for one session's
  display view that expires when the push could no longer arrive.
- `preview = "status"` keeps the lock screen free of content; it does not
  stop the fetch, which only reaches the device's storage.

## 7. Decisions (approved 2026-12-17)

The user approved every recommendation below on 2026-12-17.

**D1: how `index.html` is served.**
(a) **Network first, 1-second timeout,** then the cache. With a working
network the page always matches its daemon, and a daemon update needs no
reload; offline or on a slow network it opens from the cache within a
second. (b) **Cache first,** fetching in the background: always instant,
but every first launch after a daemon update starts the old build and
reloads once (section 3.2). Recommended: **(a)**; the daemon here updates
often.

**D2: which sessions are kept.** (a) **The sessions of the 8 most
recently viewed trees,** matching what the page keeps subscribed.
(b) Every session opened in the last N days. Recommended: **(a)**.

**D3: limits.** 2 MiB per session and 32 MiB per daemon (a tail window is
256 KiB, so a session's copy holds several days of its newest work).
Recommended as written.

**D4: older history.** Pages read by scrolling up are not kept, and an
offline transcript ends at its newest window's top. Recommended as
written: keeping them makes the copy's size and its `header` harder to
keep right.

**D5: transcripts on the device.** Stored unencrypted in the browser, as
the token is; deleted by **Forget**. Encrypting them with a key the page
holds would protect nothing the token does not already open. Recommended:
accept, and say so on the guide's install page.

**D6: resume or tail.** A protocol addition so catching up after a long
time offline costs at most one window per session. Recommended: **add it**
in phase 2.

**D7: the session list.** Read whole on every connection, as now, rather
than adding `session.list` "changed since". The list is small and the
cached copy already shows at once. Recommended: **leave the list read as
it is**.

**D8: the push ticket.** One session, display view, derived from the token.
Recommended as written. *Revised 2026-12-17:* the ticket lasted 10 minutes,
which failed for pushes delivered late; it now lasts as long as the push
(plus 10 minutes), and travels in a request header instead of the URL so
the longer lifetime is not left in access logs.

**D9: where the route listens.** The daemon's own listener only, not
`[public]`, with `Access-Control-Allow-Origin: *`. Recommended as written.

**D10: which pushes fetch.** Every push with a session: `settled`,
`approval`, and `question` (an approval's session shows the command
waiting). Recommended as written.

## 8. Tests

- **Phase 1:**
  - Web unit tests: the worker caches hashed files and stores the build's
    files on install, serves `index.html` network first and falls back to
    the cache, deletes old builds' caches, and leaves `/ws`, `/runtime`,
    `/plugins/`, `/s/`, and `/push-events/` alone (replacing
    `the_service_worker_is_network_only`).
  - Server tests: `web_build` matches the embedded bundle's stamp; the
    existing "caches nothing" test is updated.
  - Page scenarios: with the daemon stopped, a reload opens the page from
    the cache and shows the waiting screen, and it connects once the
    daemon starts; a page whose build differs from the daemon's reloads
    once, and not twice.
- **Phase 2:**
  - `client_state` tests: a session folded from a kept copy and then read
    on from its cursor ends equal to one read whole; a `stale_cursor` and a
    resume-or-tail answer replace the copy; limits drop the least recently
    viewed trees.
  - Protocol and server tests: `cursor` with `max_bytes` answers events
    when they fit and a tail answer when they do not; `store_id` is stable
    across restarts.
  - Page scenarios: after a reload with the daemon stopped, the session
    list and the last session show, read-only, under the reconnecting
    pill; once the daemon answers, only events after the copy are read
    (counted on the socket); **Forget** empties the database; a different
    `store_id` drops the copy.
- **Phase 3:**
  - Server tests: the route answers with a valid ticket, and 404 for an
    expired one, another session's, a wrong one, and after token rotation;
    it registers no tail; the payload stays under its cap.
  - Page scenario: a push with a ticket, delivered with the page closed,
    leaves an inbox entry; opening the session with the daemon stopped
    shows the announced turn.

## 9. Documentation

- The guide's [web client page](../clients/web.md) "Installing as an app":
  the app opens offline, keeps recent sessions on the device, and what
  **Forget** deletes.
- [Web client](web-client.md) section 9 and [push
  notifications](push-notifications.md) sections 5.2, 9.2, and 11: notes
  pointing here for what changed.
- The client protocol reference for `web_build`, `store_id`, and resume or
  tail.

## 10. Implementation notes (phase 2, daemon and protocol)

Landed as client protocol 4.8.0 (`ServerHello.store_id`, resume or tail).
What the spec left open, and where it was settled:

- **`store_id`** is 32 hex digits in `<data_root>/store_id`, made once
  (linked into place, so two starting daemons agree) and set on the
  listener before the daemon takes connections, so a hello sent while the
  daemon starts carries it too. **Guests get none**: their page caches
  nothing, and the id is the daemon's. A daemon whose data root cannot hold
  the file logs it and sends none; a page then keeps nothing it cannot
  check.
- **Resume or tail** needs `cursor` and `max_bytes` and no `from`. It also
  refuses a `limit` (`validate`), since paging and a budget ask two
  things. The daemon checks the fit by reading the log after the cursor and
  summing each event's size in the request's view, as the tail window
  measures it, stopping at the first event over the budget; it loads no
  tree and registers no tail for that check. A log that grows between the
  check and the answer can make a "fits" answer a little over the budget;
  it is still only events after the cursor.
- **Client library**: `Client::subscribe_events_resuming(session, cursor,
  cursor_timestamp, max_bytes)`. It asks the new form only of a daemon from
  `RESUME_OR_TAIL_SINCE` (4.8.0), for a client reading with
  `HistoryReading::Newest` and a nonzero cursor; otherwise it is
  `subscribe_events_at`. An answer that is a tail is delivered as a rebuild
  (`ClientDelivery::ReplayStart { rebuild: true, history: Some(window) }`)
  in the next generation of the subscription, which `client_state` folds as
  it folds any tail answer; one that is not continues the held session
  (`rebuild: false`). A recovery replay after a dropped connection still
  pages from the cursor as before.

## 10. Implementation notes (phase 2, web page)

Landed with no protocol change. The pure decisions are
`cookie_agent_client_state::offline_cache` (the `Recorder`, the limits and
which copies go, the `store_id` verdict, the keys); the storage is
`crates/web/src/offline_store.rs`; the joining is
`crates/web/src/workspace/offline.rs`. Where it differs from sections 4.1 to
4.5, or settles what they left open:

- **Database layout** (`cookie-cache`, version 1): `daemons` (key: the
  daemon URL; `store_id`, `last_open`, `list` as JSON), `sessions` (key: URL,
  newline, session id; the copy's JSON), `index` (the same keys; session,
  root, bytes, `last_seq`, `viewed_at`, small enough to read whole when
  choosing what to evict), and the empty `inbox` (key: session) for phase 3.
  A daemon's keys are one key range, which a URL that starts another's
  (`:1`, `:10`) is not in.
- **`spans` are not kept.** The client folds an answer's `spans` back into
  its events before it delivers them, so the copy holds the events whole as
  the page received them (a tail answer's cut results stay cut, and listed
  in `cut`). Live events a copy appends are cut the way the display view cuts
  them (`display_view::cut_result`). A copy's cursor is its newest event
  kept: an event of a kind the build cannot read is not kept, and a resume
  reads it again.
- **A copy is folded as a tail answer of generation 0** (`CachedSession::
  deliveries`), so resuming it needs nothing the store did not have. A new
  connection counts subscription generations from the first again
  (`StateStore::restart_generations`, called by `Workspace::adopt`): a
  session a tail answer rebuilt in generation 1 would otherwise fail the
  catch-up of the next connection.
- **Every resubscribe from a cursor is resume-or-tail**, not only the first
  after a launch: a reconnect after a long absence also reads at most one
  window, and a tail answer replaces what the page held (older pages read by
  scrolling are not kept then, D4).
- **Which trees are kept** is decided in the database, by `viewed_at` and
  size (`offline_cache::evictions`, run after a write): the 8 most recently
  viewed trees, and past 32 MiB the least recently viewed first. A write of
  a session whose tree is no longer recent (`Workspace::is_recent`) deletes
  its copy instead. `viewed_at` is set when the page opens the session and
  when its copy is first written; appends do not move it.
- **`stale_cursor` replaces rather than deletes.** The protocol client
  answers it with a full replay in the next generation, which the recorder
  sees as a tail answer and writes over the copy; a revert the page sees
  live (`rewound`) drops the copy at once. A tail with a lower `last_seq`
  than the stored copy still loses to it (two tabs), and a stale copy is
  caught by the next resume's `cursor_timestamp` check.
- **A copy over 2 MiB** is deleted when it would be written, and the session
  is recorded again from its next tail answer; it is never trimmed.
- **The launch** reads the daemon's record before dialing. When it holds a
  list, the page shows the workspace and goes to `Reconnecting` at once (a
  new "connecting to the daemon" reason; the pill's countdown text is the
  same) instead of waiting out the 10-second connect attempt. The first
  connection then reads the open session on as a reconnect does
  (`Workspace::adopt`'s `resumed`): from its cursor when the copy shows no
  run going, from a fresh tail when it does. A refused token still ends on
  the connect screen (`connected_once`, which `attached` no longer stands
  for).
- **`store_id` mismatch** deletes the daemon's records and, when the page
  was showing them, reloads once afterwards, rather than clearing the live
  store: the reload shows nothing of the old daemon and the new one's id is
  kept before it. A hello with no `store_id` keeps the copy; a copy written
  with none takes the first id announced.
- **Which list is kept:** only the default list (no filter), written once
  the daemon's own list has been read this page load, with the trees of the
  recent roots and the open one.
- **The last session** is written to the daemon's record when the page opens
  one (the Archived page and the new-session form do not change it).
- **`spawn_local`ed writes are best effort.** A write that fails (disk full,
  no IndexedDB) is dropped silently and the page keeps nothing from then on;
  a page unloaded mid-write may leave the previous copy, which resume checks.

## 10. Implementation notes (phase 1)

Landed as client protocol 4.9.0. Where it differs from section 3:

- **Install keeps more than `index.html` and the hashed files.** The page's
  first load runs before the worker controls it, so the manifest, icons,
  fonts, and the wasm-bindgen snippet module it draws its first screen with
  were never kept, and a launch with no network stalled on them.
  `build-web.sh` stamps those into the worker's list too (`PRECACHE`); every
  other file is kept as it is used.
- **A connection attempt gives up after 10 seconds.** A daemon that holds the
  socket open and never answers the handshake (paused, or behind a dead
  route) otherwise left the first connection on "Connecting"; it now counts
  as not answering and the page waits for it (section 3.3).
- **Only a first connection stops on a refusal.** A refused token or protocol
  on a launch ends on `Failed`; once the workspace has been shown, a redial
  keeps trying through any error, as before.
- **The build stamp is parsed by the embedding crate.** `web_assets` reads
  `<meta name="cookie-web-build">` from the bundle's `index.html` at compile
  time, so `ServerHello.web_build` needs no separate file.

## 10. Implementation notes (phase 3)

Landed with no client protocol change: the route and the payload's `fetch`
are outside the protocol's schemas. Where it differs from section 5, or
settles what it left open:

- **The ticket** is `HMAC-SHA256(token, "cookie-push-events/1" 0x00 session
  0x00 expires)`, as the content keys separate theirs; `expires` is the
  string the payload carries (RFC 3339, whole seconds, UTC), signed as
  written, so a stretched expiry fails the comparison. The route compares in
  constant time, then checks that `expires` parses and is in the future.
  Every push that names a `session` has one: `settled`, `approval`,
  `question`, and `goal_blocked`.
- **The token is the listener's.** The push service takes it from the
  listener's shared state when it builds a payload (`PushService::use_token_of`);
  a daemon whose listener has none yet sends the push without `fetch`.
- **The route's answer** is read by the same code as `event.subscribe`'s
  snapshot path (`Server::snapshot_for_push`, sharing `wants_tail` and
  `snapshot_subscription` with it): with a `cursor` it asks for resume or tail
  with the default 256 KiB budget, without one for a tail. A `cursor` that
  no longer matches `cursor_timestamp` answers `stale_cursor`, which the
  page discards. The answer keeps the display view's texts whole: the
  transport's `spans` optimisation is applied only on a WebSocket
  connection, and the page reads either form.
- **One request per push, one entry per session.** The inbox key is the
  page's key for the copy (`url`, newline, `session`), not the bare session:
  it keeps one daemon's entry from being read as another's, and one range
  delete removes a daemon's. A later push replaces an earlier entry: both ask
  from the page's cursor, so the later answer holds all of the earlier. The
  entry is `{ session, daemon, cursor, cursor_timestamp, answer,
  fetched_at }`, `answer` the response text, not decoded.
- **What the worker reads from the page** is in `daemons` under the key
  `push_daemon`, `{ url, base }`: the daemon URL as the page connects and
  the address of its page, from which the route is `base` + `push-events/…`.
  The page writes it when Settings turns notifications on or switches
  daemon, removes it when they are turned off, and writes it again on a
  launch that finds `cookie.push_daemon_url` equal to its daemon. The
  cursor is the session's `index` entry (`last_seq`, and `last_event_at`,
  new in this phase); a session with none is fetched as a tail.
- **The worker never creates the database.** Opening a missing one at
  version 1 would leave the page without its stores, so the worker aborts
  the upgrade it sees. It starts the notification before the read, and ends
  the event when both have settled, so a notification that fails to show does
  not cut the read short.
- **Merging** (`offline_cache::merge_inbox`) runs when the page seeds a
  session from its copy, which is how a launch from a notification opens
  one. A resume answer continues the copy only if its cursor is not beyond
  the copy's and, at the copy's end, names the same event (a revert
  between them discards it); a tail answer replaces the copy unless the
  copy is as new, and makes one where none was kept; the merged copy is
  written (within the 2 MiB limit) and the entry deleted. An entry for a
  session the page already holds from a live connection stays until the
  next seeding discards it as old; deleting a session's or a daemon's copies
  deletes their entries too.
- **Tests.** The route's tests make a session through a webhook; the
  archived-session branch (`Engine::archived_session`) has no test of its
  own, as a session cannot be archived while a run is going and the test
  daemon's provider never answers; a session the daemon does not have is
  tested. The page scenario `push_fetch` delivers the push through
  DevTools (`ServiceWorker.deliverPushMessage`) on the page's own endpoint,
  with a ticket computed from the daemon's token.

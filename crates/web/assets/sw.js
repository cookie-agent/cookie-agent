// The cookie agent page's service worker. It makes the page installable
// as an app, keeps the page's files so the app opens without a network, and
// shows push notifications (offline web app spec, section 3.1).
//
// It lives beside index.html, so its scope is the page's directory, and it
// takes over at once, so a new build replaces it on the next load.
// scripts/build-web.sh stamps the build, the files to keep on install, and
// the build again on the last line, which changes this file whenever the
// page does.
const BUILD = "source";
const PRECACHE = [];

// One cache per build; activating deletes the others.
const CACHE_PREFIX = "cookie-app-";
const CACHE = CACHE_PREFIX + BUILD;
// How long the network gets to answer a file that may have changed before
// the kept copy is used.
const NETWORK_FIRST_MS = 1000;

// A file whose name carries a hash of its content (`name-<hex>.ext`, up to
// 16 digits as Trunk drops leading zeros,
// which the daemon serves `immutable`) never changes.
const hashed = (url) => /-[0-9a-f]{8,16}[._][^/]*$/.test(url.pathname);

// The page's navigations are all one document, kept under the scope's URL.
const pageKey = () => self.registration.scope;

// The bundle's own files, by their path below the scope. Only these and the
// page itself are kept: the daemon serves other pages on this origin
// (folder artifacts, forwards, files, plugins, shares), which are never
// kept, and never kept as the page.
const OWN = new Set(PRECACHE);
const ownPath = (url) => {
  const scope = new URL(self.registration.scope).pathname;
  return url.pathname.startsWith(scope) ? url.pathname.slice(scope.length) : null;
};

// Install keeps index.html, the hashed files the build names, and the
// manifest, icons, fonts, and snippets of the first screen (the page's first load
// runs before this worker controls it), so the
// first launch after an install or an update works offline. A failure (the
// network went) leaves the install standing: the files are kept as they are
// used.
async function precache() {
  const cache = await caches.open(CACHE);
  // The first page already downloaded the immutable files. Let the HTTP
  // cache supply them on install, but still refresh names that may change.
  const fetched = (url) => fetch(url, { cache: hashed(new URL(url)) ? "default" : "reload" })
    .then((response) => (response.ok ? response : Promise.reject()));
  await Promise.all([
    fetched(pageKey()).then((response) => cache.put(pageKey(), response)),
    ...PRECACHE.map((path) => {
      const url = new URL(path, self.registration.scope).href;
      return fetched(url).then((response) => cache.put(url, response));
    }),
  ]);
}

self.addEventListener("install", (event) => {
  self.skipWaiting();
  event.waitUntil(precache().catch(() => {}));
});

self.addEventListener("activate", (event) =>
  event.waitUntil(
    (async () => {
      for (const name of await caches.keys()) {
        if (name.startsWith(CACHE_PREFIX) && name !== CACHE) await caches.delete(name);
      }
      await self.clients.claim();
    })(),
  ),
);

const kept = async (key) => (await caches.open(CACHE)).match(key, { ignoreVary: true });

// Keeps a copy of an answer and returns the answer; a copy that cannot be
// kept (storage full) costs only the copy.
const keep = async (key, response) => {
  if (response.ok) {
    try {
      await (await caches.open(CACHE)).put(key, response.clone());
    } catch (_) {}
  }
  return response;
};

// Hashed files: from the cache, else fetched and kept.
async function cacheFirst(request) {
  const found = await kept(request.url);
  if (found) return found;
  return keep(request.url, await fetch(request));
}

// Everything that may change: the network when it answers within a second,
// else the kept copy; with no copy, the network however long it takes, and
// a failure is the network error the browser would show anyway.
async function networkFirst(request, key) {
  const network = fetch(request).then((response) => keep(key, response));
  network.catch(() => {});
  const timeout = new Promise((resolve) => setTimeout(() => resolve(null), NETWORK_FIRST_MS));
  try {
    const first = await Promise.race([network, timeout]);
    if (first) return first;
  } catch (_) {
    // The network failed outright: the kept copy, if any.
  }
  const found = await kept(key);
  if (found) return found;
  try {
    return await network;
  } catch (_) {
    return Response.error();
  }
}

self.addEventListener("fetch", (event) => {
  const request = event.request;
  // Only the page's own files: anything else is left to the browser.
  if (request.method !== "GET") return;
  const url = new URL(request.url);
  if (url.origin !== self.location.origin) return;
  // The daemon's WebSocket endpoints are never touched. A browser sends no
  // fetch event for a WebSocket; this keeps a plain request off them too.
  if (/\/(ws|runtime)$/.test(url.pathname)) return;
  // Plugin pages are the plugins' own, served through the daemon
  // (docs/site/specs/plugin-web-ui.md): the browser fetches them itself.
  if (/\/plugins\//.test(url.pathname)) return;
  // Share links are public pages of their own (docs/site/specs/share-links.md).
  if (/\/s\//.test(url.pathname)) return;
  // The push fetch route answers a ticket, never a kept copy
  // (offline web app spec, section 5.2).
  if (/\/push-events\//.test(url.pathname)) return;
  const path = ownPath(url);
  if (path === "" || path === "index.html") {
    event.respondWith(networkFirst(request, pageKey()));
  } else if (path !== null && OWN.has(path) && hashed(url)) {
    event.respondWith(cacheFirst(request).catch(() => Response.error()));
  } else if (path !== null && OWN.has(path)) {
    event.respondWith(networkFirst(request, request.url));
  }
  // Anything else goes to the network as the browser sends it, unkept.
});

// Push notifications (push notifications spec section 9.2). The daemon
// sends a small JSON payload: a root session settled, or an approval or a
// question waits. Every push shows a notification: Safari revokes a
// subscription whose pushes show nothing, and Chrome shows its own.
self.addEventListener("push", (event) => {
  let payload = {};
  try {
    payload = event.data ? event.data.json() : {};
  } catch (_) {
    payload = {};
  }
  const title = typeof payload.title === "string" && payload.title ? payload.title : "Cookie Agent";
  const options = {
    body: typeof payload.body === "string" ? payload.body : "",
    icon: "icons/icon-192.png",
    badge: "icons/icon-192.png",
    data: { session: typeof payload.session === "string" ? payload.session : null },
  };
  // A newer notification with the same tag replaces the older one: one per
  // session tree, one for the daemon's restarts.
  const tag =
    typeof payload.tag === "string" ? payload.tag : typeof payload.root === "string" ? "session:" + payload.root : null;
  if (tag) {
    options.tag = tag;
    options.renotify = true;
  }
  if (payload.kind === "approval" || payload.kind === "question" || payload.kind === "goal_blocked") {
    options.requireInteraction = true;
  }
  // The notification is shown first; a push that names a session and carries
  // a ticket then reads the session's news into the page's database, within
  // the same event, so the page opens with it (offline web app spec,
  // section 5.3). The read never delays the notification and never fails the
  // event: whatever goes wrong with it is dropped.
  const shown = self.registration.showNotification(title, options);
  const fetched =
    typeof payload.session === "string" && payload.fetch
      ? fetchSessionEvents(payload.session, payload.fetch).catch(() => {})
      : Promise.resolve();
  // Both settle before the event ends, so a notification that fails to show
  // (no permission) neither cuts the read short nor is hidden.
  event.waitUntil(
    Promise.allSettled([shown, fetched]).then(([showing]) => {
      if (showing.status === "rejected") throw showing.reason;
    }),
  );
});

// The page's database (crates/web/src/offline_store.rs), which this worker
// only reads and leaves answers in. It is never created here: a database the
// page has not made yet has no stores, and creating it at version 1 would
// leave the page without them.
const CACHE_DB = "cookie-cache";
const FETCH_TIMEOUT_MS = 20000;

function openCache() {
  return new Promise((resolve, reject) => {
    const request = indexedDB.open(CACHE_DB);
    request.onupgradeneeded = () => {
      // There was no database: undo creating it.
      request.transaction.abort();
      reject(new Error("no database"));
    };
    request.onsuccess = () => resolve(request.result);
    request.onerror = () => reject(request.error);
  });
}

const idb = (request) =>
  new Promise((resolve, reject) => {
    request.onsuccess = () => resolve(request.result);
    request.onerror = () => reject(request.error);
  });

// Reads `session`'s events after what the page has kept of it from the
// daemon that pushes here, and leaves the answer, as it came, in the inbox
// store under the key of the page's copy: the daemon's address, a newline, and
// the session. A later push's answer replaces an earlier one: both ask from
// the page's cursor, so the later holds all of the earlier.
async function fetchSessionEvents(session, fetchInfo) {
  if (typeof fetchInfo.ticket !== "string" || typeof fetchInfo.expires !== "string") return;
  const db = await openCache();
  try {
    const read = (store, key) => idb(db.transaction(store, "readonly").objectStore(store).get(key));
    const daemon = await read("daemons", "push_daemon");
    if (!daemon || typeof daemon.url !== "string" || typeof daemon.base !== "string") return;
    const key = daemon.url + "\n" + session;
    const kept = await read("index", key);
    // The ticket goes in a header, so access logs on the way do not keep it.
    const query = new URLSearchParams({ expires: fetchInfo.expires });
    let cursor = null;
    let cursorTimestamp = null;
    if (kept && typeof kept.last_seq === "number" && kept.last_seq > 0 && typeof kept.last_event_at === "string") {
      cursor = kept.last_seq;
      cursorTimestamp = kept.last_event_at;
      query.set("cursor", String(cursor));
      query.set("cursor_timestamp", cursorTimestamp);
    }
    const url = new URL("push-events/" + encodeURIComponent(session), daemon.base);
    url.search = query.toString();
    const controller = new AbortController();
    const timer = setTimeout(() => controller.abort(), FETCH_TIMEOUT_MS);
    let answer;
    try {
      const response = await fetch(url.href, {
        headers: { "cookie-push-ticket": fetchInfo.ticket },
        credentials: "omit",
        cache: "no-store",
        referrerPolicy: "no-referrer",
        signal: controller.signal,
      });
      if (!response.ok) return;
      answer = await response.text();
    } finally {
      clearTimeout(timer);
    }
    const transaction = db.transaction("inbox", "readwrite");
    transaction.objectStore("inbox").put(
      {
        session,
        daemon: daemon.url,
        cursor,
        cursor_timestamp: cursorTimestamp,
        answer,
        fetched_at: Date.now(),
      },
      key,
    );
    await new Promise((resolve, reject) => {
      transaction.oncomplete = resolve;
      transaction.onabort = () => reject(transaction.error);
    });
  } finally {
    db.close();
  }
}

// A click opens the session: in a window of the app already open, else in
// a new one at `#session=<id>`.
self.addEventListener("notificationclick", (event) => {
  event.notification.close();
  const session = event.notification.data && event.notification.data.session;
  event.waitUntil(
    (async () => {
      const windows = await self.clients.matchAll({ type: "window", includeUncontrolled: true });
      const open = windows.find((client) => client.url.startsWith(self.registration.scope));
      if (open) {
        await open.focus();
        if (session) open.postMessage({ type: "open-session", session });
        return;
      }
      const url = new URL(self.registration.scope);
      if (session) url.hash = "session=" + session;
      await self.clients.openWindow(url.href);
    })(),
  );
});

// build: source

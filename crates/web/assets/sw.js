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

// A file whose name carries a hash of its content (`name-<16 hex>.ext`,
// which the daemon serves `immutable`) never changes.
const hashed = (url) => /-[0-9a-f]{16}[._][^/]*$/.test(url.pathname);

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
  const fetched = (url) => fetch(url, { cache: "reload" }).then((response) => (response.ok ? response : Promise.reject()));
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
  event.waitUntil(self.registration.showNotification(title, options));
});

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

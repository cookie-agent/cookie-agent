# Server and clients

Where the daemon listens and the tokens it takes, the public address of
share links and webhooks, push notifications, and voice input. How tables
inherit and when a change applies is on [config.toml](configuration.md).

## Server [server] {#server}

Configure the separate [server/client mode](../daemon/persistent.md#separate-server-and-client).
Complete `config.toml`:

```toml
[server]
host = "127.0.0.1"
port = 7419
token = "<43-char base64url>"
runtime_token = "<another 43-char base64url>"
url = "ws://127.0.0.1:7419/ws"
page_url = "https://cookie.example.com/"
session_idle_eviction_after = "30m"
```

The port accepts `0` through `65535`; `0` asks the OS for an available
port, so clients must use the actual bound port. `cookie daemon --port <N>`
overrides the configured port for that run (including `--port 0`).

By default the daemon binds IPv4 loopback at the configured port. Its bearer
token is `[server] token`: when the configuration has none, the daemon
generates one at its first start and writes it there, so it stays the same
across restarts. Its first stdout line (`daemon-ready {"url":...}`) carries
only the URL it listens at, not the token. Clients on this machine read it from
the same `config.toml`; elsewhere, pass `--token`, set `COOKIE_DAEMON_TOKEN`, or
copy it into that machine's `[server] token`. See the
[security contract](../daemon/security.md#daemon-authentication-token).

Runtimes that dial in present `[server] runtime_token` instead, which opens
`/runtime` and nothing else, so a machine that serves as a runtime never
holds the client token. The daemon creates it the same way, and
`cookie machine runtime-token` prints it; on the runtime's machine, pass it as
`--token`, set `COOKIE_RUNTIME_TOKEN`, or copy it into `[server] runtime_token`.
See
[Runtimes that dial in](../runtimes/dial-in.md).

Plain `cookie` on this machine uses a daemon listening at
`ws://<host>:<port>/ws` of this table, when `token` is set, instead of
starting an engine of its own; it never reads `url` for that. See
[A daemon already running](../daemon/persistent.md#a-daemon-already-running).

For clients and runtimes on other machines, `cookie daemon` takes `--listen`
and TLS options; see [Remote access](../daemon/remote-access.md). The daemon
also serves the [web client](../clients/web.md) on its listener; see
[The web page](../daemon/security.md#the-web-page) for what it answers.

| Key | Type | Default | Description |
|---|---|---|---|
| `host` | string | `"127.0.0.1"` | Interface the daemon listens on. Must be non-empty and at most 255 characters. The `cookie` binary additionally requires exactly `"127.0.0.1"` at startup; use `--listen` to bind another address. |
| `port` | integer | `7419` | TCP port for the WebSocket daemon. |
| `token` | string | *(none)* | The daemon's bearer token, exactly 43 base64url characters. The daemon writes a fresh one here when there is none; clients and dial-in runtimes on this machine use it when given no `--token`. |
| `runtime_token` | string | *(none)* | The token [runtimes that dial in](../runtimes/dial-in.md) present on `/runtime`: exactly 43 base64url characters, different from `token`. It opens `/runtime` and nothing else; `/runtime` takes `token` too. The daemon writes a fresh one here when there is none; a dial-in runtime on this machine uses it, else `token`, when given no `--token`. Change or remove it and restart the daemon to rotate it. |
| `url` | string | `ws://<host>:<port>/ws` | The daemon clients and dial-in runtimes on this machine connect to when given no `--url` (or URL after `--daemon`): a `ws://` or `wss://` URL whose path is `/ws`. Set it on a machine whose daemon runs elsewhere. The daemon itself ignores it. |
| `page_url` | string | *(none)* | Where this daemon's web page can be reached, such as a tunnel's address: an `http://` or `https://` URL with no credentials, query, or fragment. The daemon reads it and sends it to clients in the handshake, and the TUI builds its links to [assets](../sessions/assets.md) from it. Unset, clients build links from the URL they reached the daemon at. Clients on this machine do not read it, unlike `url`. |
| `session_idle_eviction_after` | duration string | `"30m"` | How long a root session's tree sits unused (no new event, nobody watching it, no pending work) before it is paged out of memory. Using the session again reloads it from disk. Compact `ms`, `s`, `m`, `h`, and `d` suffixes are accepted; `"0s"` pages a tree out at the next check, made every minute, once nobody watches it. Unlike the rest of the table, a change applies at once, from the next check. |

## Update checks [update] {#update}

A release build of `cookie daemon` checks GitHub for a newer release on
its own channel about a minute after startup and then daily. The
[web client](../clients/web.md#updating-cookie) offers to install it. The
daemon never installs an update or restarts on its own.

`check` is a boolean, `true` by default. To disable the checks, set it to
`false` and restart the daemon. This does not affect `cookie update`.

```toml
[update]
check = false
```

## Public address [public] {#public}

The address the internet reaches the daemon's public paths at, and a port
that serves those paths alone. The public paths are share links (`/s/…`)
and [webhooks](../sessions/webhooks.md) (`/hooks/…`). Complete `config.toml`
for a tunnel at `https://share.example.com`:

```toml
[public]
url = "https://share.example.com"
listen = "127.0.0.1:7420"
```

| Key | Type | Default | Description |
|---|---|---|---|
| `url` | string | *(none)* | The public address share links and webhook URLs are built on: an `http://` or `https://` URL with no credentials, query, or fragment. Unset, they use `[server] page_url`, and without that the address the client reached the daemon's page at. |
| `listen` | socket address | *(none)* | A second listener, such as `"127.0.0.1:7420"`, that serves the public paths and nothing else, over plain HTTP. Port `0` is refused. A change takes effect as it is applied. A port that cannot be opened then is named in the configuration's diagnostics, and the daemon keeps trying; at start, it stops the daemon. |

See [Remote access](../daemon/remote-access.md#public-share-links) for
putting the public port behind a tunnel.

## Share links [share] {#share}

```toml
[share]
enabled = true
```

| Key | Type | Default | Description |
|---|---|---|---|
| `enabled` | boolean | `true` | Whether the daemon serves share links and makes new ones. Off, every link answers as gone and no link is made; links are kept, and work again once it is on. |

A share link is a public URL for one [asset](../sessions/assets.md) or
conversation; see [Share links](../sessions/sharing.md). The address links
are built on is [`[public]`](#public).

## Push notifications [notifications] {#notifications}

Control the Web Push notifications the daemon sends to the phones and
browsers you turned notifications on in (see the
[push notifications spec](../specs/push-notifications.md)). Complete
`config.toml`:

```toml
[notifications]
enabled = true
preview = "reply"
approvals = true
cron_sessions = true
contact = "mailto:you@example.com"
```

The daemon pushes when a root session settles: its run ended `completed` or
`failed`, and nothing but a recurring cron job can start another run. With
`approvals`, it also pushes when an approval or an ACP agent's question
waits for you anywhere in a session's tree. Whether a run settles is
decided as it ends: a turn that ends while something else can still wake
the session (a background call or command, a subagent, a one-time cron job)
is never pushed, even once that is gone; the turn it wakes is, when it
settles. The persistent daemon also pushes when it goes down for a restart
a client asked for (not to the device that asked) and when it is up again.
Nothing is pushed for a session a client shows you at that moment.

The subscriptions themselves live in `push/` in the data directory, not in
the configuration.

A push that names a session also carries a ticket for the daemon's
`GET /push-events/<session>` route, which the web app's service worker uses
to read the session's new events as the push arrives. The ticket is an HMAC of
the daemon token, the session, and an expiry: as long as the push service
keeps the push (a day, or an approval's deadline) and 10 minutes more, so a
push that arrives late still reads its session. The route stores nothing,
and rotating the token ends every ticket. The ticket travels in the
`cookie-push-ticket` request header, not the URL, so access logs on the way
do not keep it. The route
answers what `event.subscribe` would, in the display view, read-only and
with no live tail, with `Access-Control-Allow-Origin: *`, no credentials, and
`Cache-Control: no-store`. An expired, wrong, or another session's ticket,
and an archived or deleted session, all get the same 404. The route is on the
daemon's own listener, not on `[public]`.

| Key | Type | Default | Description |
|---|---|---|---|
| `enabled` | boolean | `true` | Whether the daemon sends pushes. With `false`, nothing is pushed; turning notifications on, the device list, and test pushes keep working. |
| `preview` | string | `"reply"` | What a notification shows on the lock screen: `"reply"`, the start of the final reply, the error, the tool call, or the question; or `"status"`, only `Finished.`, `Failed.`, `Approval waiting`, or `Question waiting`. |
| `approvals` | boolean | `true` | Push approvals and ACP agents' questions that wait for you. |
| `cron_sessions` | boolean | `true` | Push when a root session a new-session cron job created settles. Its approvals and questions are pushed either way. |
| `contact` | string | the repository URL the daemon was built from | The contact push services see for this daemon (the VAPID `sub` claim): an `https:` URL or a `mailto:` address. Nothing checks it but its form; set it when you want to be the one a push service writes to. |

## Voice input [speech] {#speech}

Complete `config.toml` turning on voice input, with OpenAI first and a local
Whisper server when OpenAI fails:

```toml
[speech]
language = "en"
prompt = "cookie, UniEnv, UCMA, Leptos"

[[speech.backends]]
provider = "openai"
model = "gpt-4o-mini-transcribe"

[[speech.backends]]
name = "local-whisper"
endpoint = "http://127.0.0.1:8000/v1"
model = "Systran/faster-whisper-large-v3"
```

Without a `[speech]` table voice input is off, and clients show no
microphone. The web client's Settings › Configuration edits it under
**Voice input** (see [the web client](../clients/web.md#managing-the-daemon)).

| Key | Type | Default | Description |
|---|---|---|---|
| `backends` | array of 1 to 8 tables | *(required)* | The transcription backends, tried in order (below). |
| `language` | string | *(none)* | A language hint such as `en`; omitted, the backend detects the language. |
| `prompt` | string | *(none)* | At most 1,000 characters: names and terms the backend should spell as written. |
| `max_seconds` | integer | `300` | The longest recording a client makes; it stops recording there and transcribes what it has. `0` or less means no limit. |
| `max_bytes` | integer | `25165824` | The largest recording the daemon accepts. `0` or less means no limit. |
| `recording` | string | `"compressed"` | How clients record. `"compressed"`: what the browser records, WebM or Ogg with Opus, else MP4 audio, about 0.25 MB a minute; some services cannot read WebM (a gateway that measures the audio's length may refuse it). `"wav"`: uncompressed 16 kHz mono WAV, about 1.9 MB a minute, which every backend reads. |

### Backends

Each backend speaks the OpenAI-compatible `POST /audio/transcriptions` API:
OpenAI (`gpt-4o-transcribe`, `gpt-4o-mini-transcribe`, `whisper-1`), Groq
(`whisper-large-v3-turbo`), Mistral (Voxtral), and local servers such as
speaches, faster-whisper-server, whisper.cpp's server, vLLM, and LocalAI.

| Key | Type | Default | Description |
|---|---|---|---|
| `provider` | string | *(none)* | Any provider of `[providers]` or one connected with `/connect`. The backend uses its API URL and the credentials its models use. |
| `endpoint` | string | *(none)* | An OpenAI-compatible base URL; requests go to `<endpoint>/audio/transcriptions`. `https`, or `http` to a loopback address. Interpolates `${env:NAME}`. |
| `auth` | table | `no-auth-v1` | With `endpoint` only: `{ method, values }` as for [custom providers](../extend/providers.md#authentication-and-adaptors), one of `no-auth-v1`, `bearer-api-key-v1` (`api_key`), or `api-key-header-v1` (`api_key`, and `parameters.header_name`). Values interpolate `${env:NAME}`. |
| `model` | string | *(required)* | The model the request names. It is not looked up in the model catalog. |
| `name` | string | the provider, else the endpoint's host | What errors and the daemon log call the backend. |
| `headers` | table | empty | Request headers after the global and the provider's own, as [request headers](models.md#headers) are written. |
| `timeout_secs` | integer | `0` | How long one request may take before the next backend is tried. `0` or less means no limit. |

A backend names exactly one of `provider` and `endpoint`. Cookie does not
check which providers offer transcription: a provider without the route, a
bad key, an unknown model, a timeout, or any other failure hands the
recording to the next backend. When every backend fails, the client is told
each one's reason. A provider whose credentials cannot be sent as a header
(ChatGPT sign-in, Bedrock's AWS signatures) always fails over.

A local model runs as its own server; cookie does not start one. For
example, on a machine with a GPU:

```sh
docker run --gpus all -p 127.0.0.1:8000:8000 ghcr.io/speaches-ai/speaches:latest-cuda
```

A server on another machine is reached over `https`, or through an SSH
tunnel to a loopback port.

### What is kept

Nothing. The recording stays in the daemon's memory while it is
transcribed and is dropped when the answer comes, when the client cancels,
or when its connection closes. It is never written to a session, its
history, or the log. The daemon's log gets one line per backend tried: its
name, model, the recording's size and type, the time taken, and the
outcome, never the audio or the words.

Guests of a [shared conversation](../sessions/sharing.md) who may send
messages may dictate too; their transcriptions use these backends.

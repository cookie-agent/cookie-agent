# Assets and attachments

An agent can give you a file: a chart, a diagram, an HTML page, a Markdown
report, or anything else.

- **An attachment** is a file it shows you once, where it writes it in its
  reply: `<attach src="runs/loss.png"/>`. The file is read once from the
  machine and kept with the conversation. See
  [Attachments](#attachments-in-a-reply).
- **An asset** is a file it saves to keep, which it can replace and you
  can find in the Assets view; it shows one with
  `<attach asset="asset_3f9a1c2e"/>`, always as the asset is now.

To show an asset to someone outside cookie, give them a
[share link](sharing.md).

## Attachments in a reply

An agent writes a tag where a file should show:

| Tag | Shows |
|---|---|
| `<attach src="runs/loss.png"/>` | A file of the session's workspace machine; add `machine="name"` for another machine. `src` may name a [folder](#folders) |
| `<attach artifact="<sha256>"/>` | An artifact of the conversation, such as tool output kept aside |
| `<attach asset="asset_3f9a1c2e"/>` | An asset, live |

`title="…"` names it. A tag in code is text. When the agent's message
ends, each tag is resolved once:

- **A file** is read as the agent's `read` rules allow: allowed, it is
  attached; denied, it fails; when the rule asks, its card asks you, with
  *Allow* and *Deny*. Up to 25 MiB, and 12 attachments a message.
- **An artifact** is attached as it is, and **an asset** shown as the
  `asset` rules allow.
- **A failure** says why on its card, and the agent is told before its
  next request, in a line the transcript shows.
- **Save as asset** on a file's card keeps it as an asset of the session
  or the project.

ACP agents (Claude Code, Codex) attach files the same way, from their own
machine.

## How an agent uses them

The `assets` tools ([reference](../reference/tools.md#asset-tools)) are a
[deferred](../reference/tools.md#deferred-tools) group, so an agent loads
them when it needs them:

- **`asset_write`** saves a file from one of the session's machines, up to
  25 MiB, and returns its handle, such as `asset_3f9a1c2e`. Given a handle,
  it replaces that asset instead. The agent shows it with
  `<attach asset="…"/>` in its reply.
- **`asset_read`**, **`asset_list`**, and **`asset_delete`** read, list,
  and delete them.

The model gets one line back from each call, never the file, so showing
an asset costs almost nothing of its context.

## Folders

An attachment or an asset can be a folder: a page with its images,
scripts, and data beside it, or a Markdown report with its figures. It
shows as its **main file**: `index.html`, else `README.md`, else
`index.md`, else its only file at its top. `main="…"` on a tag, or `main`
on `asset_write`, names another.

```markdown
<attach src="runs/report/" title="Run 14 report"/>
<attach src="runs/report" main="summary.md"/>
```

- **Limits:** 200 MiB and 2000 files per folder, and 25 MiB per file.
- **Reading one:** `asset_read` lists a folder asset's files and reads its
  main file, and `path` reads another of them; `read_artifact` does the
  same for an attached folder, by the digest its `[folder …]` label names.
- **Copying one:** `transfer` of a folder artifact writes the folder at
  the destination, its files with mode `0644`.
- **In the web client** a folder shows as its main file, a page with its
  relative references working, and the side panel's *Files* tab lists its
  files, each opening in a tab of its own. *Download* saves a `.zip`.

The web client reads every file it shows from the daemon over HTTP, so a
video seeks and plays as it arrives and the browser caches what it read,
and over its WebSocket connection when HTTP does not work, such as behind
a proxy that forwards only `/ws`. A folder's page needs HTTP for its other
files.

A [share link](sharing.md) to a folder asset shows its main file and lists
its files, each at the link's `raw/<path>`, and downloads as a zip.

See the [folder artifacts spec](../specs/folder-artifacts.md).

## Session and project assets

An asset belongs to the session tree that saved it (`scope: "session"`,
the default): every session of the tree can use it, and it is deleted with
the tree. An agent saves something the project should keep with
`scope: "project"`: every session of the project can then use it, and it
stays when the session is deleted. Sessions in no project share one store
for those.

There are no versions. Writing an asset again replaces it, and everywhere
it shows, it shows the new content and says it was updated. Where a
deleted asset showed, it says it was deleted.

```text
~/.cookie-agent/
  projects/<project-id>/assets/     a project's assets
  assets/                           the assets of sessions in no project
  session-assets/<root-id>/          a session tree's own
```

## Permissions

The tools check the `asset` action, whose resource is what a call does:
`read` (`asset_read` and an `<attach asset/>` tag), `write`
(`asset_write`), or `delete` (`asset_delete`). `asset_list` declares no
action: it is offered with the other asset tools, never asks, and lists
assets only when `read` is allowed or asks. A root run is allowed them
all by default, and a subagent is denied them, so its asset tools are
hidden unless its agent document grants them:

```yaml
permissions:
  asset:
    read: allow
    write: allow
```

`asset_write` also checks its file as `read` on the machine it reads it
from, so your `read` rules decide which files can become assets. See
[Permissions](../concepts/permissions.md).

## In the web client

Each tag of a reply is a card where it is: images, video, HTML pages, and
Markdown documents as a gallery (a page or document opens beside the chat,
an HTML page in a sandboxed frame with no access to the page or the
daemon), audio as a player, and other files as downloads. Every card can
copy its asset's handle, to give the asset back to an agent. The Assets
view lists every project's and session's assets, with thumbnails the
daemon draws ([Thumbnails](media.md#thumbnails)). See
[the web client](../clients/web.md#assets).

## In the TUI

A tag shows as `📎` and its name in the text, and under the text each
attachment has a line with a link into the daemon's web page, such as
`http://127.0.0.1:7419/#session=<id>&asset=asset_3f9a1c2e` (an asset) or
`…#session=<id>&attachment=<sha256>` (an attached file), or *Allow* and
*Deny* while it waits for you. Click a link, or
press Enter on it, to open it in your browser. The link is the daemon's
[`[server] page_url`](../engine/server.md) when set, for a tunnel, or the
page at the address the TUI reached the daemon at. It carries no token. A
TUI running its own daemon has no web page, so it says to open the web
client instead. See [the TUI](../clients/tui.md#assets).

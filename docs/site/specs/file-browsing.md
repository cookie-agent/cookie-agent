# Browsing and managing a machine's files

Status: **implemented** (2026-11-30; 784d214bd), every phase of
[section 9](#9-phases), with a [preview](file-browsing/preview.html)
of where browsing and file management go in the web page and the TUI. The
user's decisions are in [section 10](#10-decisions), and what waits for a
later spec is in [section 11](#11-later).

## 1. Problem

The user can see a file from a machine only when an agent hands it over:
an `<attach src>` tag, a `write_asset`, or a tool result that returns it.
To look at `runs/r12/loss.png`, the training log, or the report folder a
sim run wrote, the user asks an agent to attach it, waits for a turn, and
pays for it. Nothing in either client lists a folder, and a path in a
`read` or `edit` row is text.

Changing a file is the same. Fixing one line of a config, dropping a
dataset from the laptop onto the lab machine, copying a checkpoint from one
machine to another, or renaming a run folder means asking an agent or
opening a terminal on that machine.

Everything needed already exists underneath:

- **Runtimes read and write files for the daemon.** A runtime that reports
  `files: true` answers `fs/prepare`, `fs/read_*`, `fs/write_*`, and
  `fs/copy` (runtime protocol 1.13.0), a file or a whole folder as a tar
  stream. The daemon uses them for `<attach src>`, `write_asset`, and
  `transfer`, which already copies between machines by relaying the bytes
  ([machines on demand](machines-on-demand.md) section 6).
- **Clients already upload** in chunks (`artifact.upload.*`).
- **The web page has a viewer for every common kind**: the media viewer for
  pictures and video, the PDF reader, the `viewer.html` sandbox for HTML,
  rendered Markdown, highlighted text and code, and a download for the rest
  ([asset opening](asset-opening.md), [folder artifacts](folder-artifacts.md)).
- **The daemon serves files over HTTP** with ranges and the sandbox headers,
  on the `/f/` route of [folder artifacts](folder-artifacts.md) section 6.

What is missing is a listing, a read that starts in the middle of a file,
rename and delete on the runtime, a way for a client to ask for all of it,
and a place in the clients to do it.

## 2. Goals and non-goals

Goals:

- **Browse any folder** of any connected machine whose runtime can, from the
  web page and the TUI, with no setting to turn it on (section 3).
- **Open any file** in the viewer the web page already has for its kind,
  without an agent and without copying it into a store first.
- **Edit text files** in place, with a save that never overwrites a change
  made on disk since the file was opened (section 7.6).
- **Upload** files and folders from the user's computer into any folder
  (section 7.7).
- **Copy, cut, and paste** files and folders within a machine and between
  machines, with the daemon relaying the bytes as `transfer` does
  (section 7.8).
- **Rename, delete, and create** files and folders (section 7.9).
- **Paths become links**: a path in a `read`, `write`, or `edit` row, and a
  session's workspace in the bottom bar, open the file or folder.
- **Pages work as they are**: an `index.html` in a run folder loads its
  `figs/` and `data.json` from beside it, and a video seeks.
- **From a file to the conversation**: copy its path, mention it in the
  composer, download it, or save it as an asset.
- **Choosing a workspace by browsing**: every field that takes a runtime's
  workspace path gets a folder button that opens a folder picker, starting
  at the path already in the field (section 7.5).

Non-goals:

- **Permissions and ownership.** No `chmod`, `chown`, or making links. A
  copy keeps what `transfer` keeps; a new file gets the runtime user's
  default mode.
- **Archives.** No compressing or extracting. Folder downloads as `.zip`
  wait for a later spec (section 11).
- **Editing binary files**, and editing text past the editor's limit
  (section 7.6).
- **Collaborative editing.** One save wins and the other is told
  (section 7.6). No live cursors, no merging.
- **History and undo.** No versions of a file, no trash, and no *Undo*: a
  delete is permanent once confirmed (section 7.9).
- **Watching.** A listing and a preview are read when opened and on
  *Refresh*; nothing follows a growing log live in this spec (section 11).
- **Searching a tree.** The listing filters the folder it shows. Finding a
  file below it is what agents and `grep` are for.
- **Share guests.** A conversation share's guest never browses or changes
  files, and the routes are not on the public port.
- **Agents.** No new tool: agents already have `read`, `write`, `edit`,
  `bash`, and `transfer`. A session is not told when the user changes a
  file it works on (section 3).

## 3. Who may browse and change what

**The owner may browse and change every folder of every machine** whose
runtime can, with no setting, flag, or rule. A runtime with a `bash` tool
already lets the owner's agents read and write anything its user can, so
the Files view adds no access that a session does not already have. The
runtime acts as the user it runs as, and what that user cannot do fails with
the system's error.

- **Who is the owner:** a client connected with the daemon's token, the
  same connections that may attach runtimes and change the configuration.
  A share guest (`/s/<id>/ws`) is refused by the guest guard's fail-closed
  method list, and the `/m/` routes of section 6 are not served on the
  `[public]` port.
- **The agent's `read` and `write` rules do not apply.** They decide what
  agents may do; the user browsing is the user acting.
- **Nothing is recorded in a session.** Mentioning a file or saving it as an
  asset records what those always record. A session whose agent works on a
  file the user changes is not told: its `edit` tool already fails when the
  text it expects is no longer there, and `read` reads the file as it is
  now.
- **Every change is written to the daemon log**, one line per operation
  (what, where, by which connection, how it ended), so a surprise can be
  traced.
- **Mistakes are hard to make:** a save checks the file is still the one
  that was opened, nothing is replaced without asking, a delete names what
  it removes and asks once, and a cut deletes its source only after the
  copy is complete and checked (section 7).
- **Which runtimes:** those that report `browse: true` at initialize
  (section 4). Today that is cookie's coding runtime, wherever it runs:
  spawned, over SSH, or dialled in. A runtime that does not report it is
  listed greyed with "This runtime cannot list files".

## 4. Runtime protocol

Runtime protocol 1.20.0 adds four requests and widens three (numbers final at implementation). A runtime that
implements them reports `browse: true` in `runtime/initialize`, beside
`files`, so the daemon never sends a request a runtime does not know.

With `browse` it also reports **`filesystem`**, an opaque ID of the files it
sees: on Unix a hash of the machine ID with the device and inode of `/`,
on Windows with the volume serial number of the system drive. Runtimes of
one machine that report the same `filesystem` see the same files. Those
that report different ones do not. That happens with the containers of a
[temporary runtime](temporary-runtimes.md) section 6, which are all placed
on one machine named after their template, and with an image that bakes in
`/etc/machine-id`. A container's root is its own overlay, so its `/` has
its own device. The daemon keeps the ID on `RuntimeListing.filesystem` and
groups by it (section 5).

Reading:

- **`fs/list`** (new), daemon → runtime:

  ```json
  { "path": "~/runs/r12", "hidden": false, "filter": "loss", "limit": 5000 }
  ```

  `path` is absolute or starts with `~`. The answer:

  ```json
  {
    "path": "/home/yc/runs/r12",
    "entries": [
      { "name": "figs", "kind": "folder", "modified": "2026-11-29T21:04:11Z" },
      { "name": "loss.png", "kind": "file", "size": 48211, "modified": "…" },
      { "name": "latest", "kind": "link", "target_kind": "folder", "target": "../r13" }
    ],
    "total": 3,
    "truncated": false
  }
  ```

  - `kind` is `file`, `folder`, `link`, or `other` (device, socket, FIFO).
    A link carries what it points at (`target_kind`, absent when broken)
    and its target as written. Opening a link follows it.
  - Entries come sorted, folders and links to folders first, then by name
    in byte order. Sorting by size or time is the client's.
  - `hidden: false` leaves out names starting with `.`. `filter` keeps names
    that contain it, case-insensitive. Both apply before `limit`, so a
    folder of 200 000 files is still searchable by name. `total` counts
    what matched; `truncated` says entries were cut at `limit`.
  - An entry the runtime cannot stat is listed by name with `kind: other`.
    A folder it cannot read fails with `fs_failed` and the system's reason.
  - `folders_only: true` leaves out everything but folders and links to
    folders, and `total` still counts the files it left out, for the
    workspace picker (section 7.5). With `marks: true` each folder entry
    also says whether it holds `.git` or `AGENTS.md`
    (`"marks": ["git", "agents"]`), one `stat` per mark, so the picker can
    point at project roots.
- **`fs/prepare`** takes no `instance` when `path` is absolute or starts with
  `~`. Without an instance, a relative path is refused. (The coding
  runtime needs an instance today only to resolve against its workspace.)
  Its result gains the file's `modified` time and, for a file of at most
  8 MiB, its `sha256`, which the editor's save checks against (section 7.6).
- **`fs/read_open`** takes `offset` and `length` for a file, so the daemon
  reads a range: an HTTP range request, and the first megabyte of a large
  log. For a folder both are refused. `fs/read_chunk`'s summary then
  describes the range.

Changing:

- **`fs/write_open`** takes **`expect`**: `{ "sha256": "…" }`, the file
  must still have that content, or `{ "absent": true }`, nothing may be at
  the path. The runtime checks it again at `fs/write_commit`, just before
  the file is put in place, and a mismatch fails the commit with
  `fs_conflict` and removes what was written. A replaced file keeps its
  mode, and its owner where the runtime may set it.
- **`fs/mkdir`** (new): `{ "path": "~/projects/ucma-v2" }` creates one
  folder, with the runtime user's default mode and umask. Its parent must
  exist, and nothing may be at the path yet. It fails with `fs_failed` and
  the system's reason otherwise, including when the path exists. The answer
  is the folder's absolute path.
- **`fs/rename`** (new): `{ "from": …, "to": …, "replace": false }` renames
  or moves a file, folder, or link within the runtime's files, with one
  `rename(2)`. Without `replace` an existing `to` fails it with
  `fs_conflict`. Across devices, where `rename(2)` fails with `EXDEV`, it
  fails with `fs_cross_device`, and the daemon moves by copy and remove
  instead (section 5).
- **`fs/remove`** (new): `{ "path": … }` removes a file or link, or a
  folder with everything below it, permanently. A link is removed, never
  what it points at. When part of a folder cannot be removed, it removes
  what it can and fails with `fs_failed`, naming the first path that
  stayed and why.

## 5. Client protocol

Client protocol 1.112.0 (numbers final at implementation). Every method
names where to act as one of:

- `machine`: a machine name. The daemon uses that machine's first connected
  runtime that reports `browse`, in the order `machines.list` gives. When
  the machine's browsing runtimes report more than one `filesystem`,
  `machine` alone fails with `ambiguous_machine`, naming the runtimes, and
  the client names a `runtime` instead.
- `runtime`: a runtime ID. The Files view uses it for a machine whose
  runtimes do not share files (section 7.1), the session's Files tab
  always (section 7.2), and the workspace picker for its own card's runtime
  (section 7.5).

A **place to browse** is then one machine whose runtimes share files, or
one runtime of a machine whose runtimes do not. Clients build the list from
`machines.list` and `runtimes.list` with one shared rule
(`client_state::files::places`), so both clients list the same places.

Every `files.*` method is for owner connections only.

Reading:

- **`files.list`** `{ machine | runtime, path, hidden, filter?, folders_only?, marks? }` →
  `{ machine, runtime, path, home, parent, entries, total, truncated }`.
  The daemon asks with `limit` 5000. `home` is the runtime's home, so both
  clients show `~/…` with the shared `client_state::paths` rule.
- **`files.read`** `{ machine | runtime, path, offset, max_bytes }` →
  `{ data, size, modified, sha256?, media_type, eof }`, at most 1 MiB per
  call, the bytes base64. The TUI's preview, the editor's load, and the web
  page's fallback when HTTP does not work (section 6.3).
- **`files.urls`** `{ machine | runtime, items: [{ path, scope }] }` →
  `{ urls: [{ url, expires_at }] }`, the HTTP addresses of section 6.1.
  `scope` is `file`, or `folder` for an HTML page that loads files beside
  it.
- **`files.save_asset`** `{ machine | runtime, path, title?, project? }`
  saves a file or folder as an asset, through the same transfer
  `write_asset` uses.

Small changes, answered at once:

- **`files.write`** `{ machine | runtime, path, data, expect }` →
  `{ sha256, modified }`: the editor's save, and *New file*. `data` is the
  whole file, at most 8 MiB decoded; `expect` is `{ sha256 }` or
  `{ absent: true }` as in `fs/write_open`. A mismatch answers
  `fs_conflict` with the file's current `sha256` and `modified`.
- **`files.mkdir`** `{ machine | runtime, path }` → `{ path }`.
- **`files.rename`** `{ machine | runtime, from, to }` → `{ path }`, within
  one folder (a rename, not a move). An existing `to` answers
  `fs_conflict`.
- **`files.remove`** `{ machine | runtime, paths }` →
  `{ removed: [path], failed: [{ path, error }] }`, sent after the client
  has asked (section 7.9).

Operations, which take time and run in the daemon:

- **`files.copy`** and **`files.move`**
  `{ from: { machine | runtime, paths }, to: { machine | runtime, path } }`
  → `{ op }`. Each source goes into the destination folder under its own
  name.
  - Within one place, a copy is `fs/copy` and a move is `fs/rename`, so a
    move of a 40 GB folder on one disk is instant.
  - Between places, or a move that `fs/rename` answers `fs_cross_device`,
    the daemon relays each item as `transfer` does (`fs/read_*` on one
    runtime, `fs/write_*` on the other, the stream's SHA-256 checked at the
    commit), and a move removes each source (`fs/remove`)
    only after its copy is committed and checked.
- **`files.upload.begin`** `{ to: { machine | runtime, path }, items: [{ path, size }] }`
  → `{ op, urls }`: an upload of files from the client, each `path`
  relative to the destination folder, so a dropped folder keeps its tree.
  The bytes go by HTTP (section 6.4), or, when HTTP does not work, by
  **`files.upload.chunk`** `{ op, item, offset, data }`, 1 MiB at a time,
  as `artifact.upload.chunk` sends them. **`files.upload.finish`**
  `{ op, item }` commits one item.
- **Conflicts:** when an item's destination exists, the operation pauses on
  it with state `conflict`, and **`files.op.resolve`**
  `{ op, choice: replace | keep_both | skip, all }` answers. `keep_both`
  names the new item `name (2).ext`; `all` applies the choice to every
  later conflict of the operation. Replacing a folder merges into it, as
  `transfer` with `overwrite` does.
- **`files.ops`** lists the operations in progress and those that ended in
  the last hour; **`files.op.changed`** notifies every owner connection of a
  change (state, bytes and items done of the total, the current item, a
  conflict, failures by item), at most four times a second per operation;
  **`files.op.cancel`** `{ op }` stops one. A cancelled copy or upload
  removes its partly written item; items already committed stay. A
  cancelled move leaves each source that was not yet removed.
- **Operations belong to the daemon**, not to the connection: a closed tab
  does not stop a copy, and the next page sees it in `files.ops`. An upload
  is the exception, since its bytes come from the page: it fails when its
  connection closes, keeping the items already committed. A daemon restart
  ends every operation, as it ends `transfer` (its journal removes partial
  files).

`DaemonStatus` lists nothing new: a machine's runtimes already say whether
they browse (`RuntimeListing.browse`, from initialize).

## 6. Serving files over HTTP

### 6.1 The `/m/` route

```text
<page origin>/m/<runtime>/<expires>/<depth>/<key>/<path…>              inline
<page origin>/m/<runtime>/<expires>/<depth>/<key>/<path…>?download     as a download
```

- **`<path…>`** is the absolute path, one URL segment per path segment,
  each percent-encoded.
- **The key** is `HMAC-SHA256(daemon token, "cookie-browse/1" ‖ runtime ‖
  expires ‖ first <depth> segments of path)`, cut to 128 bits, base64url,
  computed as the `/f/` key is. Nothing is stored.
- **`<depth>` is the scope.** A file's URL has the file's own depth: it
  reaches that file and nothing else. A page's URL (`scope: folder`) has its
  folder's depth: it reaches every file below that folder, and a `../` that
  climbs out changes the first `<depth>` segments, so the key no longer
  matches.
- **`<expires>`** is a Unix time 12 hours after `files.urls` made it. The
  page asks again when a URL it holds is within a minute of expiring, and
  after a `404` on one it was just given. Unlike `/f/`, a URL here names a
  live path, not content, so it must not outlive the moment it was asked
  for.
- **The answer:** `GET` and `HEAD` with range requests, turned into
  `fs/prepare` and `fs/read_open` with `offset` and `length`. One `404` for
  every failure: a wrong or expired key, a path outside the scope, a file
  that is gone, a runtime that is not connected. Headers as `/f/` sends
  them ([folder artifacts](folder-artifacts.md) section 6.1), with
  `Cache-Control: private, no-store` instead of `immutable`, because the
  file may change, and `Last-Modified` from the runtime.
- **Read only.** The route answers every other method `405`.
- **Media type:** the daemon reads the first bytes and sniffs them as
  attachments are sniffed (`media_sniff`), then the extension.
- **Not on the `[public]` port**, and never handed to a share guest.

### 6.2 Pages

An HTML file opens in the `viewer.html` sandbox, with
`<base href="<its folder's /m/ URL>/">` inserted as folder artifacts insert
it (section 6.2 there), so its relative `src`, `href`, `fetch`, and `import`
reach the files beside it.

Because that page's scripts can read every file below its folder and the
sandbox lets them reach the network, the preview pane says so above the
page, "This page can read the files in `~/runs/r12/`", and a page whose
folder is the runtime's home or `/` opens with `scope: file`: it shows, and
its relative references fail. (Decided, section 10.) The route reads only,
so a page can never change a file.

### 6.3 Without HTTP

As for artifacts ([folder artifacts](folder-artifacts.md) section 6.6): the
page tries HTTP first and remembers a failure for the connection. Without
HTTP, pictures, video, audio, PDFs, and text are read with `files.read`
into a `blob:` URL, at most 25 MiB, and a page shows without its folder.
Uploads fall back to `files.upload.chunk`.

### 6.4 Uploads

```text
PUT <page origin>/m/up/<op>/<item>/<key>
```

- **The key** is `HMAC-SHA256(daemon token, "cookie-upload/1" ‖ op ‖ item)`,
  cut and encoded as above. `files.upload.begin` returns one URL per item.
  A URL works once, while its operation runs, and only on the connection's
  own operation; the daemon keeps nothing but the operation.
- **The body is streamed** to the runtime as it arrives
  (`fs/write_open` with `expect: { absent: true }`, or the conflict's
  choice, then `fs/write_chunk`), one chunk in memory at a time, never on
  the daemon's disk, and committed with the SHA-256 the daemon computed on
  the way. The answer is `201` with the item's path, or `409` while it
  waits on a conflict, after which the page sends it again once resolved.
- **No size limit** but the destination's free space. Progress comes from
  the browser's upload progress and `files.op.changed`.
- `Origin` must be the page's own origin, since this route changes files.
  Not on the `[public]` port.

## 7. The web page

The [preview](file-browsing/preview.html) shows each of these.

### 7.1 The Files view

A **Files** entry in the sidebar's Workspace views, after Assets.

- **Places to browse** (section 5) as chips across the top, the session's
  first. A machine whose runtimes share files is one chip, named after the
  machine. A machine whose runtimes do not gets one chip per runtime,
  `sandbox · sandbox_3f2a`, and for a temporary runtime's instance the title
  of the root session it serves, `sandbox · r12 eval`. A machine whose
  runtimes are offline or cannot list files is shown dimmed, with the
  reason in its tooltip.
- **Places** on the left on a desktop: the open session's workspaces, the
  machine's home, `/`, and the last folders opened on that machine (kept in
  the browser's local storage).
- **The path bar**: the folder as breadcrumbs, each a link. A click on the
  bar's empty space, or `Ctrl+L`, turns it into a text field for a path to
  type or paste, `~` included.
- **The toolbar**, beside the filter field, *Hidden files* toggle, and
  *Refresh*: **Upload** (files, or a folder), and **New** (folder, text
  file).
- **The listing**: icon, name, size, modified, sortable by each. Folders
  open on click, files show in the preview pane. Arrow keys move, Enter
  opens, Backspace goes up. A truncated folder says "Showing 5,000 of
  182,331. Type to filter."
- **Selection**: a checkbox on each row (shown on hover, and always once
  one is checked), `Ctrl`/`Cmd`-click and `Shift`-click, `Ctrl+A`. With a
  selection, the toolbar shows its count and **Copy**, **Cut**, **Download**
  (one file), **Rename** (one item), and **Delete**. A right-click on a row,
  or its ⋮, opens the same actions for that row (or the selection it is in)
  with *Open*, *Edit* (text files), *Copy path*, *Mention in chat*, and
  *Save as asset*.
- **The preview pane** on the right on a desktop. Its header holds the
  name, size, and modified time, with *Edit* for a text file (section 7.6),
  *Open*, *Download*, and the ⋮ menu. *Open* shows the file on the asset
  page (pictures and video in the media viewer, stepping through the
  folder's pictures and videos).
- **Viewers**, by kind, the ones assets use:

  | Kind | Shows as |
  |---|---|
  | Picture, SVG | The picture, fit to the pane |
  | Video, audio | A player, seeking with ranges |
  | PDF | The PDF reader |
  | HTML | The page in the sandbox, with its folder (section 6.2) |
  | Markdown | Rendered, relative images from beside it |
  | Text, code, JSON, CSV, logs | Highlighted, line numbers; the first 1 MiB, with *Load more* and *Go to end* |
  | Office files, archives, binaries | Kind, size, and *Download* |

- **Keys**: `F2` rename, `Delete` delete (after its confirm),
  `Ctrl+C` / `Ctrl+X` / `Ctrl+V` copy, cut, paste,
  `E` edit, `Ctrl+Shift+N` new folder. Keys do nothing while a text field
  has focus.
- **The URL** carries the place: `#files/<machine>/<path>`, or
  `#files/<machine>@<runtime>/<path>` for one runtime of a machine whose
  runtimes do not share files, so Back, a reload, and a link from the TUI
  open the same folder or file.
- **On a phone** the listing fills the page and a file opens as the asset
  page does, with Back to the listing. A long press selects; the selection
  bar takes the bottom of the screen.
- **After a change** the listing and the preview reread the folders it
  touched, so a rename, paste, or upload shows at once.

### 7.2 The session's Files tab

The session panel gains a **Files** tab beside its others. It opens at the
session's first workspace, on that workspace's runtime (a temporary
runtime's own container included), with the same listing, preview, and
actions, narrower: the preview and the editor take the tab's place with Back
to the listing, and *Open in Files* moves to the Files view at the same
file.

### 7.3 Paths as links

- **Tool rows**: the path in the header and argument block of `read`,
  `write`, `edit`, `transfer`, and an ACP agent's own read and edit calls
  is a link. A click opens the file in the session's Files tab, on the
  machine the call ran on ([tool call machines](tool-call-machines.md)).
  The relative path resolves against that call's workspace.
- **The bottom bar's places** (`labpc · ~/projects/UCMA`) open the Files tab
  at that workspace.
- **Attachment cards** of `<attach src>` get *Show in folder*, opening the
  Files tab at the source file's folder, as it is now.
- **Paths in bash output and in replies** stay text. Finding paths in free
  text guesses wrong too often.

### 7.4 The Machines view

Each machine's card gets a *Browse* button that opens the Files view on it.
On a machine whose runtimes do not share files, the button moves to each
runtime's row instead.

### 7.5 Choosing a workspace folder

A workspace path is typed today, from memory, in three places: the runtime
cards of a new session's *Where* panel, the same cards in a project's
default attachments, and the *Attach* form of the session's `/runtime`
sheet. Each of these fields gets a **folder button** at its end when its
runtime reports `browse` and is connected. The field stays a text field,
with its list of recent paths, for anyone who would rather type.

- **Where it starts:** the default workspace path. That is the path in the
  field. When the field is empty, it is the field's first suggestion: the
  workspace this browser last opened on that runtime, else the one its
  sessions attached there most recently (`cards::suggestions`). With no
  suggestion either, it is the runtime's home. When the path does not exist
  yet, the picker starts at the nearest folder above it that does.
- **The picker** is a popover under the field on a desktop and a sheet on a
  phone, with the path bar, filter, and hidden-files toggle of the Files
  view. It lists folders only (`folders_only`), with "and 14 files" under
  them, and marks folders that hold `.git` or `AGENTS.md`, since those are
  usually what a workspace is.
- **Choosing:** a click on a folder opens it. **Use this folder** at the
  foot chooses the folder shown, and a row's own *Use* button, on hover or
  as the row's second action on touch, chooses that row without opening it.
  The field gets the path in its `~/…` form, and the picker closes.
- **New folder:** a *New folder* button at the left of the foot adds a row
  at the top of the list with a name field, focused. Enter creates the
  folder in the folder shown (`files.mkdir`) and opens it, so **Use this
  folder** chooses it next. Esc, or emptying the name, drops the row. The
  name and its failures work as in section 7.9.
- **Nothing else changes:** the field's value is checked and attached as a
  typed path is today.

### 7.6 Editing text files

- **Which files:** text, code, Markdown, JSON, CSV, and logs, as the viewer
  tells them, up to **8 MiB**, valid UTF-8 without NUL bytes. A larger file
  or one that is not UTF-8 shows *Edit* disabled with the reason.
- **Editing in place:** *Edit*, or `E`, turns the preview into an editor in
  the same pane, and the header's buttons become **Save** (`Ctrl+S`) and
  **Cancel** (`Esc`, which asks first when there are changes). A dot on the
  name marks unsaved changes. A Markdown file gets *Preview* beside *Edit*
  to look at the rendered text before saving.
- **The editor is CodeMirror 6** (section 7.6.1): line numbers,
  highlighting while typing for the languages the viewer highlights, search
  and replace (`Ctrl+F`, `Ctrl+H`), multiple cursors, bracket matching,
  undo history while the file is open, and the page's light and dark
  colours. Indentation follows the file: tabs stay tabs, and `Tab` indents
  with what the file already uses.
- **What is kept:** line endings (LF or CRLF, as the file has them), a
  byte-order mark, and whether the file ends with a newline. Tabs stay
  tabs.
- **Saving** sends the whole file with `files.write` and
  `expect: { sha256 }` of what was opened, so a change on disk since then,
  by an agent or anyone, is never overwritten silently. On `fs_conflict`
  the editor keeps the user's text and says "This file changed on disk
  since you opened it", with **Reload** (drop my changes), **Compare**
  (the two side by side, line by line), and **Overwrite** (save mine over
  it).
- **Leaving with unsaved changes** (another file, another folder, closing
  the tab) asks first. Drafts are not kept anywhere.
- **New file** (toolbar *New*) asks for a name, creates the file empty with
  `expect: { absent: true }`, and opens it in the editor.

#### 7.6.1 Bundling CodeMirror

- **Vendored as one file**, as pdf.js and highlight.js are: CodeMirror's
  packages (`@codemirror/state`, `view`, `commands`, `search`, `language`,
  `autocomplete` for bracket closing, and the language packages the viewer
  highlights) are bundled with esbuild into
  `crates/web/assets/vendor/codemirror.min.mjs`, with
  `codemirror-LICENSE.txt` (MIT) beside it, copied by Trunk like the
  others and listed by `scripts/third-party-notices.py`.
- **A script makes the bundle**, `scripts/vendor-codemirror.sh`, from a
  `package.json` and lock file of pinned versions under
  `crates/web/assets/vendor/codemirror/`. It needs Node and is run by hand
  when the versions change; the build and CI use the committed file and
  never need Node.
- **Loaded on first use**, with a dynamic `import()` when an editor first
  opens, so the page's start is unchanged. It is about 150 KB compressed and
  cached by the service worker with the page's other files.
- **Wrapped in one small module** the WASM side calls through
  `wasm-bindgen` (create an editor in an element, get and set the text,
  set the language and theme, listen for changes and `Ctrl+S`), so the
  Leptos code never touches CodeMirror's API directly.
- **The other editors follow** (phase 7): the agent documents, the
  configuration file, and cron and webhook prompts move from their plain
  text areas to the same wrapper.

### 7.7 Uploading

- **From the toolbar:** *Upload* opens the browser's file picker; its
  menu's *Upload folder* opens the folder picker.
- **By dropping** files or folders from the computer onto the listing
  (into the folder shown) or onto a folder row (into that folder). The
  listing shows a drop outline naming the target: "Drop to upload to
  `~/data/`". A dropped folder keeps its tree.
- **Into the folder shown**, each item under its own name. An existing name
  asks (section 7.10).
- **On a phone**, *Upload* offers the camera and photos as the composer's
  attach does.

### 7.8 Copy, cut, and paste

- **The clipboard** is the page's own: *Copy* or *Cut* (or `Ctrl+C` /
  `Ctrl+X`) puts the selection there, with its place. A bar at the foot of
  the view says "3 items copied from labpc · `~/runs/r12`" with **Paste
  here** and ✕. It lasts until a paste of a cut, ✕, or a reload. It is not
  shared with other tabs or clients, and never reaches the system's
  clipboard.
- **Paste** (`Ctrl+V`, or the bar's *Paste here*) runs `files.copy` or
  `files.move` into the folder shown, which may be on another machine.
  Pasting a folder into itself or below itself is refused before anything
  is sent.
- **Dragging** rows onto a folder row, a place on the left, or a place chip
  at the top moves them within one place and copies them between places,
  as desktop file managers do; holding `Ctrl` copies within one place.
- **Cut and paste across machines** moves: each item is removed from its
  source only once its copy is complete and checked (section 5). If the
  copy fails or is cancelled, the source stays.

### 7.9 Rename, delete, and new

- **Rename** (`F2`, or the menu) edits the name in the row. Enter renames
  with `files.rename`, Esc cancels. A name is one path segment: not empty,
  not `.` or `..`, no `/` (and no `\` on Windows). The field says so before
  anything is sent. An existing name, or the system's refusal ("Permission
  denied"), stays on the row with the name still editable. The same rules
  hold for *New folder* and *New file*.
- **Delete is permanent, after one confirm.** The dialog names what goes
  and where, "Delete 3 items from labpc `~/runs/r12`? This cannot be
  undone.", with the items, their sizes when the listing knows them (a
  folder's item count otherwise), and **Delete** in red. Enter does not
  confirm it; the button must be clicked or reached with Tab. Nothing goes
  to a trash, and there is no *Undo*.
- **Many items:** the dialog lists up to 10 names and counts the rest.
  Items that fail are listed after with the reason; the others stay
  deleted.

### 7.10 Operations and conflicts

- **The operations tray** in the view's bottom corner lists running and
  finished operations (`files.ops`): "Copying 2 items to unicorn
  `~/ckpt/` · 1.2 of 3.4 GB · 40 MB/s", with a progress bar and **Cancel**,
  then "Copied 2 items" with *Show* (opens the destination) for a minute.
  It is collapsed to a small progress ring when the user closes it, and it
  shows in the session's Files tab too.
- **A conflict** opens a dialog over the view, by item: "`config.yaml`
  already exists in `~/runs/r13`", with the two files' sizes and modified
  times, **Replace**, **Keep both**, **Skip**, and *Do this for the rest*.
  A folder conflict says **Merge** instead of *Replace*.
- **Failures** of single items do not stop an operation; it ends as
  "Copied 41 of 43 items" with the failed ones listed and why.

## 8. The TUI

- **`/files [path]`** opens a panel on the session's machine, at the given
  path or the session's first workspace. On the left the listing, on the
  right a preview of the selected file: text and code highlighted (the
  first 64 KiB, read with `files.read`), and for any other kind its kind,
  size, and the web link (`o`).
- **Keys:** arrows and Enter to move and open, Backspace up, `/` to filter,
  `.` hidden files, `m` another place (the list of section 5), `g` type a
  path, `y` copy the path, `i` insert the path into the composer, `o` open
  the file in the web page (`[server] page_url` + `#files/…`), `r`
  refresh, Esc close.
- **Changing:** `Space` marks rows; actions apply to the marked rows, or the
  highlighted one.
  - `e` edits a text file in `$VISUAL` / `$EDITOR`: the TUI reads the file
    into a temporary file on its own computer, runs the editor, and saves
    with `files.write` and `expect` when the editor exits with changes.
    A conflict asks *Reload*, *Overwrite*, or *Keep my copy* (the temporary
    file's path is shown), as `/memory` does for memories.
  - `R` renames on the bottom line; `n` new folder, `N` new file.
  - `D` deletes permanently after a confirm line that names what goes
    (`y` to confirm, anything else cancels).
  - `c` copies, `x` cuts, `p` pastes into the folder shown, which may be on
    another place (`m`). The bottom line shows the clipboard, and running
    operations with their progress; a conflict asks on that line
    (`r` replace, `k` keep both, `s` skip, upper case for all).
  - `U` uploads from the TUI's own computer: it asks for a local path (a
    file or folder) and sends it with `files.upload.*` over the WebSocket.
- **Paths in tool rows** are clickable as on the web, opening `/files` at
  the file.
- **The workspace field** of the *Attach* form (`/runtime`), and of a new
  session's runtime picker, opens the same listing as a folder picker with
  `Ctrl+O` when the runtime browses, named in the field's hint. It starts
  as section 7.5 says and lists folders only. Its first row is
  `. (use this folder)`. Enter on it chooses the folder shown, Enter on any
  other row opens that folder, and `u` chooses the highlighted folder
  without opening it. `n` asks for a new folder's name on the panel's
  bottom line and creates it as the web picker does, then opens it. Esc
  returns to the field unchanged.
- **Mouse:** a click selects, a double click opens, the wheel scrolls; each
  row has its own hover region.

## 9. Phases

Browsing:

1. **Runtime and daemon:** `fs/list`, `fs/mkdir`, instance-less
   `fs/prepare`, ranged `fs/read_open`, `browse` and `filesystem` at
   initialize; `files.list`, `files.read`, `files.urls`, `files.mkdir`; the
   `/m/` route with the key and scope.
2. **Web Files view** (section 7.1, reading), the Machines view's *Browse*,
   and the workspace picker (section 7.5).
3. **Session Files tab and paths as links** (sections 7.2, 7.3), and
   `files.save_asset`.
4. **TUI** `/files`, its links, and the workspace picker (section 8,
   reading).

Managing:

5. **Runtime and daemon:** `expect` on `fs/write_open`, `fs/rename`,
   `fs/remove`; `files.write`, `files.rename`, `files.remove`; operations (`files.copy`, `files.move`,
   `files.upload.*` with the `PUT` route, conflicts, `files.ops`,
   `files.op.changed`, `files.op.cancel`); the daemon log lines.
6. **Web:** selection, menus, rename, delete, new file and
   folder, the clipboard and paste, dragging, uploads and drops, the
   operations tray and conflict dialog (sections 7.7 to 7.10), in the Files
   view and the session's Files tab.
7. **Web editor** (section 7.6): the CodeMirror bundle and its script, the
   wrapper, the Files editor, then the agent document, configuration, cron,
   and webhook editors moved to it (section 7.6.1).
8. **TUI** changing keys, `$EDITOR` editing, and uploads (section 8).

## 10. Decisions

User, 2026-11-30:

- **No setting.** Browsing is on for every runtime that can, in any folder,
  because a runtime with `bash` already exposes everything its user can
  read.
- **A page reads its folder.** An HTML file opens with the files beside it,
  with the note above it, except when its folder is the home or `/`
  (section 6.2).
- **Workspace fields browse.** Where a runtime's workspace is set and the
  runtime can browse, a folder button opens a picker that starts at the
  default workspace path (section 7.5).
- **Runtimes that do not share files are listed apart.** A machine is one
  place to browse while its runtimes see the same files, and one place per
  runtime when they do not, told apart by the `filesystem` each reports
  (sections 4, 5, 7.1).
- **Folder downloads and *Follow* wait.** Neither is in this spec, as the
  draft proposed (section 11).
- **The workspace picker can make a folder.** *New folder* creates one
  folder in the folder shown and opens it (`fs/mkdir`, section 7.5).
- **The Files view manages files too.** Editing text files, uploading,
  copying, cutting, and pasting within and between machines, renaming, and
  deleting, in the Files view, the session's Files tab, and the TUI
  (sections 7.6 to 7.10, 8). With the same reasoning as the first
  decision, no setting or rule gates them.
- **Delete is permanent after one confirm.** No trash and no *Undo*
  (section 7.9).
- **The editor is CodeMirror 6**, vendored as one bundle and loaded on
  first use; the page's other text editors move to it too (section 7.6.1).

## 11. Later

Left for a later spec (decided 2026-11-30):

- **Folder downloads.** A `.zip` of a folder from the runtime's tar stream,
  as folder artifacts build theirs, with the size shown before it starts.
- **Following a log.** A *Follow* toggle on a text preview that rereads the
  end every few seconds.

Nothing is open.

## 12. Alternatives considered

- **Copy into a store, then use `/f/`.** Every open would transfer the whole
  file into a content store first: slow for a 2 GB video, and the store
  fills with copies nobody asked to keep. Live reads with ranges serve the
  same viewers without a copy.
- **A permanent HMAC per path, as `/f/` has.** A `/f/` key names content that
  cannot change. A key for a live path would be a link to whatever is at
  that path forever. Expiry and scope bound it.
- **The page-ticket cookie instead of a key in the URL.** A sandboxed page
  has an opaque origin, so its requests carry no `SameSite` cookie, as
  folder artifacts found (section 12 there).
- **An agent tool that lists for the user.** Costs a turn, and the user
  waits on a model to look at a folder.
- **Changes through an agent.** Asking an agent to rename a folder or fix a
  line works today, but costs a turn and tokens for what is one click, and
  an upload from the user's computer cannot go through an agent at all.
- **Machines copying directly** (`scp` or `rsync` between them). Faster for
  huge folders when the machines reach each other, but they often do not
  (a dial-in runtime behind NAT, a container), and it needs credentials on
  the machines. The daemon relay always works and is what `transfer`
  already does.
- **The machine's trash with *Undo*.** Safer, but every runtime would
  need each system's trash format (freedesktop `.trashinfo` and per-mount
  trash folders, macOS, the Recycle Bin) and a fallback where there is
  none. The user chose a permanent delete after one confirm (2026-11-30).
- **A plain text area as the editor**, as the agent documents use today. No
  dependency, but no highlighting while typing, no search, no multiple
  cursors. The user chose CodeMirror 6 (2026-11-30).
- **Uploads into the artifact store first.** A 20 GB dataset would sit on
  the daemon's disk for nothing. The `PUT` route streams it to the runtime
  instead.

## Implementation notes

Phase 1 (runtime protocol 1.20.0, client protocol 1.112.0). Where the code
differs from the sections above:

- **`fs/prepare_path`, not an optional `instance`.** Making `fs/prepare`'s
  `instance` optional is a breaking change to its params for the compat
  check, so browsing prepares with a request of its own,
  `fs/prepare_path { path, direction }`, which answers as `fs/prepare`.
- **`browse` and `filesystem` are on `machines.list`'s connected runtimes**
  (`MachineRuntime`), not on `RuntimeListing`: only a connected runtime can
  be browsed, and the clients build the places to browse from the machines.
- **`fs/prepare`'s result gains `modified`** but not `sha256`: the editor's
  check is phase 5's.
- **`files.urls` answers `base`** beside `path` for a `folder` item, the
  folder's URL for the page's `<base>`; a page in the home or at `/` gets
  none, as section 6.2 says.
- **The media type** comes from the file's first 8 KiB (what
  `media_sniff` recognizes, then text by extension as assets tell theirs),
  with `text/javascript`, `text/css`, `application/json`, and
  `application/wasm` added so a page's scripts, styles, and data load. The
  daemon keeps the last 512 files' types by size and time, so the range
  requests of a video do not read its head each time.
- **Errors:** `files_unavailable` (unknown, not connected, or no `browse`),
  `ambiguous_machine`, and `files_failed`; a request that names neither a
  machine nor a runtime, or a relative path, is `bad_params` or
  `files_failed`.
- **A per-session runtime** (a temporary runtime's container) is not yet
  reached by `runtime`: its connections belong to their sessions. The
  session's Files tab (phase 3) reaches it through its session.

Phase 2 (no protocol change). Where the code differs:

- **A link into the Files view** is `#files=<place>&path=<folder>&file=<name>`,
  form-encoded as the page's other links (`#session=…&asset=…`) are, not
  `#files/<machine>/<path>`; `<place>` is the machine, or
  `machine@runtime`. The page reads it when it opens and does not yet write
  the place back into the address while browsing.
- **Markdown's relative references** come back as links from the renderer,
  which never loads a picture on its own; the preview points them at the
  `/m/` URLs of the files beside the document, and a link to a picture
  becomes the picture.
- **The preview's header** has *Open in a new tab*, *Download*, and *Copy
  path*. *Mention in chat* and *Save as asset* come with phase 3
  (`files.save_asset`), as do the session's workspaces among the places.
- **Not yet:** arrow keys and `Ctrl+L` in the listing, and *Load more* /
  *Go to end* on a text preview, which shows its first 1 MiB with a note.
- **The workspace picker** opens over its button where the window has no
  room below it, and as a sheet at the foot of a phone's screen.

Phase 3 (client protocol 1.113.0). Where the code differs:

- **`session` on every `files.*` request**, so a session's Files tab
  reaches a temporary runtime's own container: the daemon resolves the
  runtime in the session tree's process, and `/m/` names it as
  `<runtime>~<session>`, which the key covers.
- **`files.save_asset` names the session** whose store gets the asset
  (`scope` picks the project's instead), since an asset's stamp names the
  session that saved it; the Files view uses the open session and says so
  when none is open.
- **Paths in tool rows** link for calls hinted `file_read`, `file_write`,
  or `file_edit` (cookie's `read`, `write`, and `edit`, and the ACP
  agents' calls of those kinds), by their primary argument; `transfer`
  names two places and stays text.
- **The bottom bar's workspace** opens the Files tab when the daemon
  browses files; the session's runtimes stay in its ⋮ menu.
- **Attachment cards** of `<attach src>` show *Show in folder* beside
  *Share link*.
- **Mention in chat** puts the path in the composer, followed by
  "on <machine>" when the file is not on the session's machine.

Phase 4 (no protocol change). Where the code differs:

- **The panel** is one full-height panel: the listing on the left and the
  preview on the right, which takes the whole panel on a narrow terminal
  once Enter moves the arrows into it. A non-text file's preview says its
  kind and points at `o`. `g` also answers Ctrl+L, as on the web.
- **`m`** lists the session's workspaces first, each its runtime's place
  in the session, then the machines, as `files.list` names them.
- **The folder picker** is the same panel, narrower, opened by Ctrl+O on
  the *Attach* form's workspace field, which serves a new session's
  runtimes as well; the field's label and the form's key line name
  Ctrl+O only when the runtime browses.
- **A double click** is a second click on the same row within half a
  second.

Phase 5, changing (client protocol 1.114.0, runtime protocol 1.21.0).
Where the code differs:

- **`files.rename` takes a `name`**, the new name in the same folder,
  rather than a `to` path, so a rename can never move a file.
- **A file's SHA-256 is asked for**: `files.read` and `fs/prepare_path`
  take `digest`, so the `/m/` route and previews do not hash every file
  they read.
- **`files.write` without `expect`** replaces the file whatever it holds;
  the editor always sends one.
- **Changing needs runtime protocol 1.21.0** by version: an older runtime
  that browses answers `files_unavailable`.
- **The daemon log line** names the path, the runtime, and how it ended;
  the engine does not know the connection, so the line does not name it.

Phase 5, operations (client protocol 1.115.0). Where the code differs:

- **The operation is answered at once**: `files.copy`, `files.move`, and
  `files.upload.begin` return the whole `FilesOp`, not only its ID, and
  `files.op.changed` carries the whole `FilesOp` every time, so a client
  needs no `files.ops` after the first.
- **A copy or move of one item** knows its bytes from the file's size; one
  of several items or of a folder reports `bytes_done` without a total.
- **A move into the folder it is in** is a skipped item, never a replace
  of itself.
- **An upload's conflict** pauses only that item: the `PUT` answers `409`
  and the item waits for the page to send it again, while the page may
  send others. `replace` of a folder by a file fails the item.
- **Uploads check `Origin`** against the request's `Host`.
- **The operation IDs** are `fop_` and 12 hex digits.

Phase 6 (no protocol change). Where the code differs:

- **The selection's actions** sit in a bar under the path bar, with their
  labels, rather than in the toolbar, which a phone's width cannot hold
  beside the path.
- **Dragging onto a place** (a place chip or the places column) is not
  offered: a place has no folder of its own to drop into. Rows go onto a
  folder row or the listing.
- **A long press** does not select on a phone; the row's checkbox and ⋮
  show there instead.
- **The conflict dialog** names the item's source and what is there now
  (its size and time, read when the dialog opens); the source's size is
  not shown.
- **The tray** keeps an ended operation for a minute, and one with failed
  items for ten.
- **`replace_fragment` keeps the history entry's state**, so a Files view
  opened from a link and then a menu closing do not take the page back to
  a new session.

Phase 7 (no protocol change). Where the code differs:

- **The bundle is about 330 KB compressed**, not 150 KB: the grammars of
  C++, Rust, JavaScript, and Java are most of it. It is one file still,
  imported the first time an editor opens, so the page's start is
  unchanged.
- **The colours follow the page** through its CSS variables, and the
  highlighting switches with the page's `dark` class, so the wrapper takes
  no theme.
- **The other editors keep their text areas**, hidden once the editor
  loads: the editor writes each change into its text area with an `input`
  event, so the code that reads them by `id` and their listeners work on,
  and a text area is what shows if the bundle cannot load. Prompts (cron
  and webhook) use the page's font and keep their placeholders; the agent
  documents and `config.toml` save with `Ctrl+S` as Apply does.
- **Leaving with unsaved changes** asks with the browser's confirm, and a
  closing tab with the browser's own prompt.
- **Compare** is a side-by-side table of lines; two texts too large to
  compare line by line show each whole.

Phase 8 (no protocol change). Where the code differs:

- **The last line** carries every question and state in one row: a
  prompt first, then a delete's confirm, an edit's conflict, an
  operation's conflict, the newest operation (for 30 seconds once it
  ends), and the clipboard. There is no tray of operations.
- **`e` opens the editor on a copy named like the file**, in a folder of
  its own under the system's temporary folder, so the editor picks the
  file's highlighting. A file with CRLF line endings or a byte-order mark
  is edited and saved as it is.
- **An operation's conflict on an upload** waits on the last line's
  answer, which the upload sees by asking `files.ops`, then sends the item
  again.
- **The clipboard and the operations** are kept while the panel is
  closed, for a paste into another folder or place later.


Connecting a template runtime from the Files view (no protocol change;
the user asked for it on 2026-12-04):

- **A place whose machine has nothing connected that lists files** names
  in `connect` a template runtime pinned to that machine or remembered on
  it, from `runtimes.list`: one the daemon starts itself, that every
  session shares, and that is down. Choosing the place (its chip, a
  machine card's *Browse*, the TUI's `m` list) calls `runtimes.connect`,
  shows "Connecting runtime `…`…" in place of the listing, then reads the
  machines and runtimes again and browses the place that reaches the
  runtime from its home. A failed connect shows its error there.
- **A template runtime that has never connected** has no machine yet, so
  it is a place of its own after the machines, named after the runtime,
  that connects it the same way.
- **Nothing connects on its own:** a link or a reload that lands on such
  a place says to choose it, so following a link never starts a process,
  and a runtime the user disconnected stays down until they choose it.
- Temporary runtimes (`scope = "session"`) and dial-in runtimes stay
  dimmed: the daemon cannot connect them on request.

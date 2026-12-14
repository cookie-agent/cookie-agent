# Very large sessions: a size figure, and archiving

Status: partly implemented (2026-12-13; client protocol 4.1.0). The size
figure is built. Archiving (§3) was approved by the user on 2026-12-14 and is
not built yet.

## 1. Problem

One session tree on the lab server, `01a24cc3`, has a 199 MB root log (218 MB
by 2026-12-13) and more than ten subagent logs of 67–147 MB each; the whole
tree takes 5.1 GB (3.5 GB in 211 subagent folders, 1.3 GB of blobs). Its logs caused the corrupt-log and
replay holds seen in the 2026-12-12 journal and much of the lock traffic. A
user cannot see that a session has grown this large: nothing in either client
shows how much disk a session takes. Nor is there a way to put a finished part
of a tree away so that loading, recovery, and the tree's index stop paying for
it.

## 2. The size figure (built)

`session.usage` answers with `storage_bytes`: the bytes the session's own files
take on disk (its event log, metadata cache, artifacts, and anything else in
its folder). With `tree: true` it is the sum over every session `usage` adds
up, the same set `session_count` counts.

- A root's own figure leaves out its `subagents/` folder, so a root and its
  children are never counted twice.
- The figure is read from file sizes (`stat`, not blocks allocated), walking
  the session's folder each time it is asked. Nothing is cached or stored.
- Files that disappear during the walk, or cannot be read, are skipped; the
  figure is a display value, not an accounting one.
- Absent from a daemon older than client protocol 4.1.0. Clients show
  nothing then.
- The tree's blobs (`blobs/`, the content-addressed store its sessions point
  into) live in the root's folder and count toward the root's own figure;
  a subagent's own figure leaves them out.

The web client shows it in the Usage panel, beside the cost and request count,
for the session and for its tree.

## 3. Archiving sessions and finished subagents

### 3.1 What archiving does

Archiving puts a finished session, or a finished subagent with everything it
delegated, away so that loading, recovery, the tree index and history format
conversions stop paying for it.

- **Packing.** The subtree's folders are packed into one compressed file,
  `subagents/<id>.archive.tar.zst` (for a root, `<id>.archive.tar.zst` beside
  its folder), and the folders are removed. Lossless: nothing is dropped.
  Measured: `zstd -3` took a 137 MB subagent log to 24.5 MB, and a 218 MB root
  log to 15 MB.
- **The tree index keeps a summary** of each archived session: title, agent,
  status, last activity, archived time, usage rollup, and final result. The
  tree view, cost rollups and `read_subagent_result` work from it without
  unpacking.
- **Skipped while archived:** loading, residency, recovery scans, history format
  conversions, and the startup scan. A format conversion converts an archive
  only when it is unarchived.
- **Lossy compaction** (keeping the summary and result, deleting the events) is
  not offered: a subagent's transcript is often what the user opens to see why
  its result came out as it did.

### 3.2 Archiving roots

Cookie has no archive action for a root session today (only delete). This adds
one:

- **Archive** on a session's row menu (web and TUI) and `session.archive` on the
  client protocol. The root and its whole tree are packed as above.
- Archived roots leave the main session list and appear under an **Archived**
  filter, with their title, agent, archived time and project.
- Allowed only when nothing in the tree is running, waiting, queued or has
  background work, and no client is attached to a session of the tree as its
  writer. Otherwise the action says what is still active.

### 3.3 Archiving automatically

**Roots.** A root session, with its whole tree, is archived automatically when:

1. **nothing is pending:** no session of its tree is running, waiting for
   approval or input, queued, or has background work; and
2. **it has been idle long enough:** the tree's last activity is more than
   `root_idle_hours` ago (default 7 days).

**Subagents.** A subagent, with its own subtree, is archived automatically when:

1. **nothing is pending** in its subtree, as above;
2. **it has been idle long enough:** its subtree's last activity is more than
   `idle_hours` ago (default 24 h); and
3. **it has been superseded:** its parent has delegated at least
   `newer_subagents` more subagents since this one was created (default 10).

(A subagent whose root is archived is packed with the root, so "its parent was
archived" needs no rule of its own.)

**Never archived automatically:**
- a pinned session;
- a session that an enabled cron job or webhook targets, so a weekly job's
  session is not put away between its fires;
- a session open in a client as its writer.

**Configuration** (`config.toml`, `[sessions.archive]`):

| Key | Default | Meaning |
|---|---|---|
| `auto` | `true` | `false` turns automatic archiving off; the Archive action still works. |
| `root_idle_hours` | `168` | Idle time before a root is archived. |
| `subagent_idle_hours` | `24` | Idle time before a superseded subagent is archived. |
| `subagents_newer_sessions` | `10` | How many newer subagents of the same parent supersede one. |

A value of 0 or less means no limit, as elsewhere in the configuration:
`root_idle_hours` or `subagent_idle_hours` at 0 or less archives a session at
the first check that finds nothing pending in it, and
`subagents_newer_sessions` at 0 or less drops the "superseded" condition. The
exemptions above still apply. Defaults set by the user (2026-12-14). Strict
unknown-key handling and boundary tests follow the configuration rules. Checked
on the existing idle-session sweep, never on a request's path.

### 3.4 Never unarchived by accident

- **Opening an archived session in a client shows an Archived page** instead of
  the transcript: title, agent, archived time, and the final result from the
  tree index, with one button, **Unarchive**. There is no read-only view (user,
  2026-12-14). Sidebar and tree clicks, deep links and search results all land
  on this page.
- **`send_message` to an archived subagent unarchives it and delivers the
  message**, always, with no permission of its own (user, 2026-12-14). The
  subagent's log and the tree record that its parent unarchived it, and the
  tool result says so.
- **`read_subagent_result`** answers from the tree index's summary and final
  result, without unarchiving.
- **A cron job or webhook whose target is archived** fails that fire with a
  visible notice and a recovery hint (unarchive it, or retarget the job); it
  does not unarchive.
- **Fork and revert** from inside an archived session need Unarchive first.
- **Unarchiving restarts the automatic clock:** a session unarchived for any
  reason is not archived again until it has been idle for `X` after its latest
  activity, or after the unarchive if there is none.
- **Unarchive** streams the archive back to its folders under the tree's
  residency lock, checks it, then deletes the archive file.

### 3.5 Listing subagents: `list_subagents`

A new tool, offered with the other subagent tools (no permission of its own,
AGENTS.md rule 17). `list_background` stays as it is for what is running now.

Lists this session's direct children, grouped and ordered by last activity,
newest first:

- `running`: running, waiting for approval or input, queued, or with background
  work;
- `idle`;
- `archived`.

Parameters (unknown members refused):

| Parameter | Type | Default | Meaning |
|---|---|---|---|
| `status` | array of `"running"`, `"idle"`, `"archived"` | `["running", "idle"]` | The groups to list. Archived subagents are always counted in the result's header, and listed only when asked. |
| `offset` | integer | `1` | The 1-based row to start at; a negative one counts back from the end. |
| `limit` | integer | `2000` | The most rows to return; 0 or less returns as many as fit in one page. |

`offset` and `limit` mean what they mean in the other read tools, and apply to
each group on its own, as `read_artifact` applies them to each stream. Rows are
numbered `N: …` from 1, and a page that leaves rows out ends with
`[N more rows; continue with offset=M]`.

Each row: the subagent's session ID (the handle `send_message` and
`read_subagent_result` take), agent, title, state (for running: running,
waiting for your approval, waiting for input, queued, background work), last
activity, and how many subagents of its own it has. Archived rows show when it
was archived, not its size. The result ends with how to act: `send_message` to
give one more work (an archived one is unarchived first), `read_subagent_result`
to read one's latest result.

**`list_background`'s result** ends with "Idle and archived subagents are not
listed here; list_subagents lists them." when `list_subagents` is published to
the calling session, and never otherwise.

### 3.6 Clients

- A parent's subagents, in the web sidebar tree, the session panel and the TUI,
  are grouped Running, Idle and Archived; Archived is folded, showing its
  count.
- The session list gets the Archived filter (3.2); the size figure (§2) keeps
  counting an archive at its size on disk.

## 4. Decisions

- The size figure, and the archive-or-compact action as a direction, were
  approved by the user 2026-12-13 via the UX review (item 12).
- 2026-12-14, the user approved §3 as written, with these choices: archive losslessly with compression; archive roots as
  well; archive subagents automatically under 3.3's rules (10 newer
  subagents, 24 h idle) and roots after 7 days idle (no count); never unarchive from a client by opening a page, but
  `send_message` always unarchives; no read-only view; add `list_subagents`
  with `offset`/`limit` aligned with the read tools, archived subagents listed
  only on request and without their size; `list_background`'s result points to
  `list_subagents` only when that tool is available.

## 6. Implementation notes

- `SessionUsageResult.storage_bytes` (`crates/protocol/src/rpc.rs`), filled by
  `SessionStore::storage_bytes` and summed in `Engine::session_tree_usage`.
- The walk runs on the request's thread, like the rest of `session.usage`; a
  session's folder holds a handful of files, and the tree form is asked only
  when the Usage panel opens.

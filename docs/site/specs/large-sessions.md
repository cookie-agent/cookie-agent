# Very large sessions: a size figure, and archiving finished subtrees

Status: partly implemented (2026-12-13; client protocol 4.1.0). The size
figure is built. Archiving finished subtrees is designed here and waits on a
decision about the storage format (§4).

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

## 3. Archiving finished subtrees (designed, not built)

An action on a subagent (and on a whole finished root) that puts a finished
subtree away:

- **Finished** means every session in the subtree is idle, not resident, has
  no queued or background work, and has had no activity for the residency
  window (`idle_eviction_after`).
- The subtree's folders are packed into one compressed archive
  (`subagents/<id>.archive.tar.zst`) and the folders removed. The tree index
  keeps each archived session's summary (title, agent, usage rollup, final
  result), so the parent's tree view, cost rollups, and
  `get_subagent_result` keep working without unpacking.
- Opening an archived session, or a write to it (a new message, a revert, a
  fork from inside it), unpacks it first under the tree's residency lock.
- Compression alone shrinks the logs about fourteenfold: `zstd -3` took
  `01a24cc3`'s 218 MB root log to 15 MB (they are mostly JSON tool output). Loading, recovery scans, and history
  conversion skip archived sessions entirely.

A lossy alternative, **compacting** a finished subtree (keeping the summary and
final result and deleting the events), was considered and is not proposed: the
transcript of a subagent is often what a user opens to see why a result came
out as it did.

## 4. Decision needed before building §3

Archiving adds a storage format (the archive file and the index's archived
flag) that every later history format conversion, backup, delete, share, and
fork must understand. That is expensive to reverse once stores hold archives,
so it was left for the user to approve rather than built as part of the UX
review. Questions:

1. Archive (lossless, unpacked on open) as in §3, or nothing beyond the size
   figure for now?
2. User-started only (a row-menu action), or also automatic for subtrees
   finished more than N days ago?

## 5. Decisions

- The size figure, and the archive-or-compact action as a direction, were
  approved by the user 2026-12-13 via the UX review (item 12). The archive's
  storage format waits on §4.

## 6. Implementation notes

- `SessionUsageResult.storage_bytes` (`crates/protocol/src/rpc.rs`), filled by
  `SessionStore::storage_bytes` and summed in `Engine::session_tree_usage`.
- The walk runs on the request's thread, like the rest of `session.usage`; a
  session's folder holds a handful of files, and the tree form is asked only
  when the Usage panel opens.

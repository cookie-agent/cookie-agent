# Artifact ownership and cleanup

Status: implemented in [history format 6](history-format-6.md). This supersedes the proposed scan-based upload expiry fix. The one-hour upload grace period and the memory system are unchanged.

## The rule

Track the owners of each blob in its session tree. Identical bytes share storage; it does not matter who put them there first. Temporary owners are operations such as a pending upload or an input being admitted. They release their holds when they finish, expire or are cancelled; a daemon restart drops holds belonging to operations that died. Something that must survive restart, such as a persistent draft, needs a durable owner.

A persistent owner has an identity: for example, a particular event refers to an artifact, or a particular folder manifest refers to a file. Replaying the same addition or removal must be harmless. A reused event sequence after revert must not be mistaken for the old event. Reverting an event drops its edges, not those of another event or folder. Only manifests reachable from owners keep their contents alive. Counts can speed up lookups; they do not replace the owner records.

## When logs may be read

**Migration:** build ownership for existing trees during the one-time session-store conversion, including child logs, externalized event values and manifests. Validate the new ownership records against the existing history while migrating. Do not delete blobs in partially migrated trees; resume interrupted migration safely. New trees start indexed.

**After migration:** record ownership as events are written, removed or forked. Expiry consults the index; revert removes owners by session and affected range. Do not scan historical events for artifact accounting, on startup, on a timer, during cleanup, or to check that the index still agrees. History reads needed to serve the transcript or perform a fork do not justify another history walk for accounting.

## Durability and failure

Keep the temporary hold across the handoff to a durable owner. Specify and test the commit protocol across blob publication, event append or truncation, and ownership changes before enabling deletion. Two separate writes are not an atomic commit. Use durable operation records and commit markers so normal crash recovery can finish or retry without rereading session history. Prefer retaining bytes to guessing that a count is zero. If ownership state is missing or corrupt for a migrated tree, pause deletion for that tree and report it; do not silently rebuild it by scanning the log.

Queue candidates for deletion so a restart can reclaim abandoned uploads even though it resets in-memory holds. Recheck under publication/admission coordination immediately before unlink. Keep the work tree-local and bounded; do not sync an index on every output chunk or rewrite the entire index for one reference.

## Acceptance checks

- Tool creates a blob, identical upload expires: the tool result remains readable and an unrelated abandoned upload is reclaimed. Repeat in the opposite creation order.
- Two folders share a file: reverting one keeps the file; reverting the last owner makes it reclaimable. Cover named output streams, externalized log values and forks too.
- Interrupt save, revert and migration at the persistence boundaries. Recovery must not double-count an edge or delete a referenced blob. Test a corrupt index: other trees continue, and deletion pauses for the affected tree.
- Instrument artifact accounting after migration: **zero event-log records read for expiry, removal of owners during revert, or normal ownership recovery**. Measure append latency, sync count and index growth before switching deletion over.

## What the store writes

Each root, child and reviewer keeps a checksummed journal next to its events.
When an event has artifact references, Cookie records enough information to
finish the update after a crash: the event bytes, their offset, and which
digests the event owns. A revert records a cut instead. The log change is
synced before committing the ownership change. Recovery uses these operation
records; it does not replay the conversation to reconstruct ownership. Events
without artifact references do not add an ownership record, and streaming a
tool's output does not write one per chunk. Since history format 9 a
`run_started` names no blob (it no longer copies the agent's model lists),
so a run start adds no ownership record either; the owners older logs'
`run_started` records hold stay, and a revert drops them as before
([session settings](session-setup.md#56-blobs-and-artifact-ownership)).

The journal stores the files reached by an owner's manifest along with the
manifest itself. This makes cleanup independent of the old log, at the cost
of recording that list again when another event owns the same folder. A
textual reference may name a manifest before it exists; a separate bounded
list tracks these cases. If Cookie cannot account for all of them, it pauses
collection for that tree rather than deleting on a guess.

A journal past 256 KiB that is also more than four times what it needs is
compacted when its session's `state.json` is written, as at a checkpoint
(2026-12-23): one rename puts a fresh journal in its place that names each
live file once, at the earliest event naming it. A revert only ever removes
the latest events, so a file stays owned for as long as the earliest one
stays, and the later mentions decide nothing. A crash leaves the old journal
or the new, which own the same.

The list of cleanup candidates survives restart. The daemon checks a page at
a time and leaves a candidate in place while a durable owner or a live upload
protects it. The last 64 finished background jobs also keep the output they
advertise readable while it remains in the cache; eviction releases that
hold. Active work can defer cleanup for its tree. This is not a general
sweep of temporary files: a private upload interrupted before it ever acquired
a digest is not an indexed blob. Backups still awaiting disposal can also
delay cleanup; see [cutover and rollback](history-format-6.md#cutover-and-rollback)
before upgrading a store shared by more than one daemon.

## Cost measured on a disposable store

On a Linux development build, four paired rounds of 128 appends compared
this implementation with the previous store. An event with no artifact kept
its single sync. An event referencing an already stored blob took four: redo
intent, directory, log and owner journal. The median for a repeated digest
went from 5.9 ms to 23.0 ms; for distinct digests it went from 7.6 ms to
22.1 ms. Host load varied; the sync counts are more portable than the times.
In a separate 256-append trace the permanent journal grew about 352 bytes
per single-digest event. The replaceable redo record adds write traffic, not
a second permanent copy of every event. These measurements do not include
writing a new large artifact or a wide folder manifest.

In a second fixture, cleanup covered 1,100 candidates with a 128-entry page.
After a restart it removed an abandoned upload and kept the file owned by
history. Cleanup and sealed ownership recovery read zero event-log bytes;
they did read the ownership sidecars. These are accounting measurements,
not a claim that serving, forking or reverting a transcript needs no history.

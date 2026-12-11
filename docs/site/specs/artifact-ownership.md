# Artifact ownership and cleanup

Status: approved and queued for implementation; not yet implemented. This supersedes the proposed scan-based upload expiry fix. The one-hour upload grace period and the memory system are unchanged.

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

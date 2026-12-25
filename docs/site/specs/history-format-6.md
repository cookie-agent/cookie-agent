# History format 6: artifact ownership

> Since 2026-12-24 the converter and the ownership migration described here
> are gone, and logs of format 6 and older are refused ([compatibility
> v1](compatibility-v1.md) section 8.7). Every tree of format 7 and up is
> sealed as it is created.

Format 6 makes a storage-only break. A writer must maintain a tree's artifact
owners as it changes the tree. A format-5 writer cannot honor that invariant,
so format 6 is not an additive change even though the events and client,
plugin, and runtime protocols have the same shapes as before.

The pure `v5_to_v6` converter preserves the JSON records and storage
encodings. The conversion chain changes the `history_format` on the first
record to 6. For a write-capable tree, the session store builds and validates
ownership separately under the tree's existing owner lock. Collection must
stay off while this is incomplete or if ownership cannot be verified. A
read-only open may use the log converter in memory but does not migrate the
tree or make it collectible.

## Cutover and rollback

**Stop all older daemons and other store writers or maintenance commands before
conversion.** This includes manually operated processes on other hosts that
share the data directory. The owner lock prevents conversion over a running
old writer that holds a tree; the format stamp prevents old log opens after
conversion, and `sessions/layout.json` prevents older builds from newly
opening the converted store. Those checks are not a mixed-version storage
protocol. For example, an old process that already opened the store can
explicitly delete an unlocked tree without opening its event log. An old
startup already past the layout check can run its legacy backup sweep.
Migration moves the legacy `blobs.obsolete` list under the tree lock to a name
older sweepers do not recognize. That protects the listed digests from that
particular sweep once the move has happened; it does not protect the whole
store against an already running old process.

Take a consistent pre-upgrade backup of the session store, including its
blobs. A log backup alone does not keep all the bytes an older tree needs.
Normal startup may remove its staging backups after the store marker has
committed, while in-place conversions can leave `events.jsonl.v<N>.bak`
files beside a log. Do not manually delete backups while relying on them; for
rollback restore the complete pre-upgrade copy into a separate data directory
rather than repointing an older build at the converted store.

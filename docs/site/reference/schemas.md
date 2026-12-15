# Schema Compatibility

Runtime configuration and agent documents are unversioned authored files parsed
against the current shape. They reject `schema` and `schema_version` fields as
hard errors rather than migrating or ignoring them. Session event history is
versioned independently of the wire protocols and read best-effort within
supported history formats. Versioned persisted and wire surfaces
emit only their current version and reject unsupported versions.

| Surface | Current write | Accepted reads |
|---|---:|---:|
| Runtime configuration | unversioned | unversioned current shape |
| Agent document | unversioned | unversioned current shape |
| Client protocol | 4.6.0 | 4.x |
| Plugin protocol | 4.1.0 | 4.x |
| Runtime protocol | 1.25.0 | 1.x |
| Session history (events JSONL) | history format 8 | formats 7 and 8 as they are; older formats are converted |
| Session metadata | unversioned | unversioned current shape |
| Session store layout (`sessions/layout.json`) | 3 | 3; 2 is moved to 3 at daemon start, a newer one is refused |
| Machine registry (`machines.json`) | 2 | 1 (read with no runtime records), 2 |
| Catalog cache | 2 | 2 |
| Provider store | 3 | 3 |
| Family recipe registry | 1 | 1 |
| In-memory model manifest (recorded run bindings) | 1 | 1 |

The three protocols have semver versions, as the
[compatibility specification](../specs/compatibility-v1.md) describes: the
client protocol `CLIENT_PROTOCOL_VERSION` (`4.6.0`), the plugin protocol
`PLUGIN_PROTOCOL_VERSION` (`4.1.0`), and the runtime protocol
`RUNTIME_PROTOCOL_VERSION` (`1.25.0`), all in `cookie_agent_protocol`. All
three froze at `1.0.0`; the client and plugin protocols went to `2.0.0`
with the [tool naming](../specs/tool-naming.md) changes, to `3.0.0`
with [restart recovery](../specs/restart-recovery.md)'s new producer owner, and to
`4.0.0` with [goal requirements](../specs/goal-requirements.md). Each
handshake sends its side's version and accepts a
peer of the same major; the two use what the lower minor includes, and the
patch never matters. No `0.x` build from before the freeze connects to a 1.x
one. The client protocol's versions are listed in its
[changelog](protocol-changelog.md).

Session history is versioned apart from the protocols, by the
`history_format` that `session_created` records (format 8 in this build). It
bumps only when a change cannot follow the additive rules of
[Events](events.md#history-formats); a log of a lower format is converted when
a newer build opens it, and a log of a higher format is refused.
The catalog view that `catalog.get` returns carries no schema
version, only one opaque `revision`.

Agent snapshots embedded in events are read in their current shape only
(`schema` 7); earlier shapes are rejected. Delegation lifecycle records are
ordinary parent session events; the removed `delegations.jsonl` surface and its
schema versions are not read.

## Published schemas

The three protocols' schemas are published with this documentation, exactly
as `crates/protocol/compat/` commits them:

| Surface | Methods | Schemas | Version |
|---|---|---|---|
| Client protocol | [`methods.json`](../schemas/client/methods.json) | `schemas/client/schemas/<Root>.schema.json`, such as [`RuntimeSnapshotResult`](../schemas/client/schemas/RuntimeSnapshotResult.schema.json) | [`version`](../schemas/client/version) |
| Plugin protocol | [`methods.json`](../schemas/plugin/methods.json) | `schemas/plugin/schemas/<Root>.schema.json`, such as [`PrepareResult`](../schemas/plugin/schemas/PrepareResult.schema.json) | [`version`](../schemas/plugin/version) |
| Runtime protocol | [`methods.json`](../schemas/runtime/methods.json) | `schemas/runtime/schemas/<Root>.schema.json`, such as [`ExecuteResult`](../schemas/runtime/schemas/ExecuteResult.schema.json) | [`version`](../schemas/runtime/version) |

`methods.json` names each method's params and result roots; each root's file
holds its schema and its definitions (`$defs`). A plugin or runtime written
in any language can validate what it sends against them. The
[reference plugin](../development/plugins.md#reference-plugin) does so in CI.
The client protocol's error data is not described by schemas: the
[error reference](errors.md) lists every code and its fields.

`crates/protocol/compat/` commits these schemas as each surface's baseline,
beside frozen corpora of recorded conversations;
[Compatibility](compatibility.md#making-a-wire-change) says how a change
updates them.

The [Rust API documentation](api.md) describes the public Rust types; the
[protocol reference](protocol.md) summarizes the active method surface.

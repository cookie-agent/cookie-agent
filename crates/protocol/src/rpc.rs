use std::{borrow::Cow, collections::BTreeMap, fmt};

use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::*;

pub const SESSION_GOAL_GET_METHOD: &str = "session.goal.get";
pub const SESSION_GOAL_SET_METHOD: &str = "session.goal.set";
pub const SESSION_GOAL_LIFECYCLE_METHOD: &str = "session.goal.lifecycle";

#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct JsonRpcVersion(());
impl JsonRpcVersion {
    #[must_use]
    pub const fn current() -> Self {
        Self(())
    }
}
impl Serialize for JsonRpcVersion {
    fn serialize<S>(&self, s: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        s.serialize_str("2.0")
    }
}
impl<'de> Deserialize<'de> for JsonRpcVersion {
    fn deserialize<D>(d: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = String::deserialize(d)?;
        if value == "2.0" {
            Ok(Self::current())
        } else {
            Err(serde::de::Error::custom(
                "JSON-RPC version must be exactly 2.0",
            ))
        }
    }
}
impl JsonSchema for JsonRpcVersion {
    fn inline_schema() -> bool {
        true
    }
    fn schema_name() -> Cow<'static, str> {
        Cow::Borrowed("JsonRpcVersion")
    }
    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({"type":"string","const":"2.0"})
    }
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(untagged)]
pub enum JsonRpcId {
    Null,
    Number(i64),
    String(String),
}
/// A JSON-RPC request. The envelope is information on both sides: members
/// it does not name are ignored.
#[derive(Clone, Deserialize, JsonSchema, PartialEq, Serialize)]
pub struct Request {
    pub jsonrpc: JsonRpcVersion,
    pub id: JsonRpcId,
    pub method: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
}
impl Request {
    #[must_use]
    pub fn new(id: JsonRpcId, method: impl Into<String>, params: Option<Value>) -> Self {
        Self {
            jsonrpc: JsonRpcVersion::current(),
            id,
            method: method.into(),
            params,
        }
    }
}
impl fmt::Debug for Request {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Request")
            .field("jsonrpc", &self.jsonrpc)
            .field("id", &self.id)
            .field("method", &self.method)
            .field("params", &self.params.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}
#[derive(Clone, Deserialize, JsonSchema, PartialEq, Serialize)]
pub struct SuccessResponse {
    pub jsonrpc: JsonRpcVersion,
    pub id: JsonRpcId,
    pub result: Value,
}
impl fmt::Debug for SuccessResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SuccessResponse")
            .field("jsonrpc", &self.jsonrpc)
            .field("id", &self.id)
            .field("result", &"<redacted>")
            .finish()
    }
}
#[derive(Clone, Deserialize, JsonSchema, PartialEq, Serialize)]
pub struct JsonRpcError {
    pub code: i32,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}
impl fmt::Debug for JsonRpcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JsonRpcError")
            .field("code", &self.code)
            .field("message", &self.message)
            .field("data", &self.data.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
pub struct ErrorResponse {
    pub jsonrpc: JsonRpcVersion,
    pub id: JsonRpcId,
    pub error: JsonRpcError,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(untagged)]
pub enum Response {
    Success(SuccessResponse),
    Error(ErrorResponse),
}
#[derive(Clone, Deserialize, JsonSchema, PartialEq, Serialize)]
pub struct Notification {
    pub jsonrpc: JsonRpcVersion,
    pub method: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
}
impl Notification {
    #[must_use]
    pub fn new(method: impl Into<String>, params: Option<Value>) -> Self {
        Self {
            jsonrpc: JsonRpcVersion::current(),
            method: method.into(),
            params,
        }
    }
}
/// A notification that borrows its params, serialized straight to text
/// without first building a [`Value`] tree.
#[derive(Serialize)]
pub struct NotificationRef<'a, P: ?Sized> {
    pub jsonrpc: JsonRpcVersion,
    pub method: &'a str,
    pub params: &'a P,
}
impl<'a, P: Serialize + ?Sized> NotificationRef<'a, P> {
    #[must_use]
    pub const fn new(method: &'a str, params: &'a P) -> Self {
        Self {
            jsonrpc: JsonRpcVersion::current(),
            method,
            params,
        }
    }

    /// The notification's JSON text.
    pub fn to_text(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string(self)
    }
}
impl fmt::Debug for Notification {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Notification")
            .field("jsonrpc", &self.jsonrpc)
            .field("method", &self.method)
            .field("params", &self.params.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

/// A self-declared kind label: a lowercase ASCII letter followed by up to 15
/// lowercase letters, digits, or hyphens. The daemon only displays it and
/// never branches on it.
macro_rules! kind_label {
    ($(#[$meta:meta])* $name:ident, $what:literal, $description:literal) => {
        $(#[$meta])*
        #[derive(Clone, Debug, Eq, Hash, PartialEq)]
        pub struct $name(String);
        impl $name {
            pub const MAX_LEN: usize = 16;

            pub fn new(value: impl Into<String>) -> Result<Self, WireStringError> {
                let value = value.into();
                let valid = value.len() <= Self::MAX_LEN
                    && value.bytes().enumerate().all(|(index, byte)| {
                        byte.is_ascii_lowercase()
                            || (index > 0 && (byte.is_ascii_digit() || byte == b'-'))
                    })
                    && !value.is_empty();
                if valid {
                    Ok(Self(value))
                } else {
                    Err(WireStringError::Invalid($what))
                }
            }

            #[must_use]
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }
        impl fmt::Display for $name {
            fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str(&self.0)
            }
        }
        impl Serialize for $name {
            fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
            where
                S: serde::Serializer,
            {
                serializer.serialize_str(&self.0)
            }
        }
        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
            where
                D: serde::Deserializer<'de>,
            {
                Self::new(String::deserialize(deserializer)?).map_err(serde::de::Error::custom)
            }
        }
        impl JsonSchema for $name {
            fn inline_schema() -> bool {
                true
            }
            fn schema_name() -> Cow<'static, str> {
                Cow::Borrowed(stringify!($name))
            }
            fn json_schema(_: &mut SchemaGenerator) -> Schema {
                json_schema!({
                    "type":"string",
                    "pattern":"^[a-z][a-z0-9-]{0,15}$",
                    "description":$description
                })
            }
        }
    };
}

kind_label!(
    /// The kind of client on a connection, such as `tui` or `cli`.
    ClientKind,
    "client kind",
    "Client kind, such as `tui` or `cli`."
);
kind_label!(
    /// The kind a runtime declares for itself, such as `coding` or `global`.
    RuntimeKind,
    "runtime kind",
    "Runtime kind the runtime declares, such as `coding` or `global`."
);

impl RuntimeKind {
    /// The kind the daemon's global runtime declares.
    pub const GLOBAL: &'static str = "global";
    /// The kind the coding runtimes Cookie Agent ships declare. A label only:
    /// the daemon never branches on a runtime's kind.
    pub const CODING: &'static str = "coding";

    /// The global runtime's kind.
    #[must_use]
    pub fn global() -> Self {
        Self(Self::GLOBAL.to_owned())
    }

    /// The kind of the coding runtimes Cookie Agent ships.
    #[must_use]
    pub fn coding() -> Self {
        Self(Self::CODING.to_owned())
    }
}

/// Who is on a connection. The kind names the client program; the instance
/// identifies one running client and stays the same across its reconnects,
/// so it can recognize events it caused.
#[derive(Clone, Debug, Deserialize, Eq, Hash, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ClientIdentity {
    pub kind: ClientKind,
    pub instance_id: ClientInstanceId,
}
impl ClientIdentity {
    /// A new identity with a fresh instance id.
    #[must_use]
    pub fn generate(kind: ClientKind) -> Self {
        Self {
            kind,
            instance_id: ClientInstanceId::new_v7(),
        }
    }

    /// The origin stamped on events this client causes:
    /// `client:<kind>-<instance id as 32 hex digits>`.
    #[must_use]
    pub fn origin(&self) -> EventOrigin {
        EventOrigin::new(format!(
            "client:{}-{}",
            self.kind.as_str(),
            self.instance_id.0.simple()
        ))
        .expect("a client kind and a hex instance id form a valid origin")
    }
}

/// `handshake` params: the client's version and identity, and the daemon's
/// token when the connection did not present it at the WebSocket upgrade.
#[derive(Clone, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ClientHello {
    /// The client's [`crate::CLIENT_PROTOCOL_VERSION`].
    pub protocol_version: SemVer,
    pub client: ClientIdentity,
    /// The daemon's bearer token. A browser cannot set `Authorization` on a
    /// WebSocket, so it authenticates here; a client that sent the header
    /// may leave it out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<HandshakeToken>,
}
impl ClientHello {
    /// The hello of this build's protocol version, without a token.
    #[must_use]
    pub const fn new(client: ClientIdentity) -> Self {
        Self {
            protocol_version: CLIENT_PROTOCOL_VERSION,
            client,
            token: None,
        }
    }
}
impl fmt::Debug for ClientHello {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ClientHello")
            .field("protocol_version", &self.protocol_version)
            .field("client", &self.client)
            .field("token", &self.token.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

/// The daemon's bearer token as a handshake carries it. It is wiped when
/// dropped and never printed.
#[derive(Clone, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(transparent)]
pub struct HandshakeToken(#[schemars(length(max = 256))] String);
impl HandshakeToken {
    #[must_use]
    pub fn new(token: impl Into<String>) -> Self {
        Self(token.into())
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}
impl Drop for HandshakeToken {
    fn drop(&mut self) {
        zeroize::Zeroize::zeroize(&mut self.0);
    }
}

/// The `handshake` result.
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
pub struct ServerHello {
    /// The daemon's [`crate::CLIENT_PROTOCOL_VERSION`]. The client sends a
    /// method or member only if this version includes it.
    pub protocol_version: SemVer,
    /// The daemon's own version, for display and logs.
    pub engine_version: String,
    /// The origin the daemon stamps on events this connection causes.
    pub origin: EventOrigin,
    /// An opaque identity of the daemon's machine
    /// (`paths::machine_id`), so a client can tell whether it runs on the
    /// same machine; absent when the daemon cannot tell.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<String>,
    /// The daemon's status when it answered (client protocol 1.65.0), sent
    /// to clients of that version or later. A daemon that is still starting
    /// answers with phase `starting` and keeps the connection; the
    /// `daemon.status` notification says when it is ready. Absent from older
    /// daemons, which answer only once ready.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<crate::DaemonStatus>,
    /// Where the daemon's web page can be reached (client protocol 1.67.0):
    /// its `[server] page_url`, when set. Clients build links into the
    /// page from it, and otherwise from the URL they reached the daemon at.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_url: Option<String>,
    /// What the web page stores in its `cookie_page_ticket` cookie to open
    /// the daemon's plugin pages (client protocol 1.80.0): derived from the
    /// daemon token, so rotating the token revokes it. Absent when the
    /// daemon does not serve plugin pages on this connection's listener.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_ticket: Option<String>,
    /// The base of the daemon's share links (client protocol 1.86.0,
    /// `docs/site/specs/share-links.md` section 6.1): its `[public] url`,
    /// else its `[server] page_url`, when either is set. Clients warn
    /// before making a link when it looks private.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub share_url: Option<String>,
    /// The permission mode a new session tree starts in when
    /// `session.create` names none (client protocol 1.100.0): its
    /// `[approval] default_mode`. Absent from older daemons, whose
    /// default is `auto_approve`, and from guests.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_permission_mode: Option<PermissionMode>,
    /// This connection came through a conversation share (client protocol
    /// 1.88.0): it reaches one session and what the link allows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guest: Option<crate::GuestHello>,
    /// The daemon's clock when it answered (client protocol 4.3.0), which
    /// stamps every event: a client whose own clock is off measures the
    /// difference here and shows times ("5m ago", "running for") by the
    /// daemon's clock. Absent from older daemons.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_time: Option<jiff::Timestamp>,
    /// A random id the daemon makes once and keeps in its data root (client
    /// protocol 4.8.0), the same across restarts and different for a data
    /// root started afresh. A client that keeps a copy of the daemon's data
    /// keys it by the daemon's address and this id, and drops it when a
    /// connection answers with another. Absent from older daemons and from
    /// guests.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store_id: Option<String>,
    /// The build of the web page the daemon serves (client protocol 4.9.0,
    /// `docs/site/specs/offline-web-app.md` section 3.2): the stamp
    /// `scripts/build-web.sh` writes into the page's
    /// `<meta name="cookie-web-build">`. A page whose own stamp differs is
    /// an old build kept by its service worker and reloads once. Absent
    /// when the daemon serves no built page, and from guests.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web_build: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SessionCreateParams {
    pub selection: RunSelection,
    /// The new tree's permission mode; the default mode when omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<PermissionMode>,
    /// The session's initial permission overlay, committed with its
    /// creation; empty when omitted.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(length(max = 256))]
    pub permission_rules: Vec<PermissionRule>,
    /// The runtimes the session attaches besides `global`, in order. When
    /// omitted, the session attaches `local`'s `coding` capability at `cwd`,
    /// or at the daemon's working directory. Instances that are not running are started first; a
    /// failure creates no session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(max = 256))]
    pub runtimes: Option<Vec<RuntimeAttachRequest>>,
    /// Whether the session attaches the global runtime; `true` when omitted.
    #[serde(default = "attach_global", skip_serializing_if = "attaches_global")]
    pub global: bool,
    /// The client's directory, as the client names it: the workspace of
    /// `local`'s `coding` capability when `runtimes` is omitted. The
    /// session's `cwd_identity` is the canonical workspace its first
    /// attachment with a workspace reports; only a session without one takes
    /// this directory instead, canonicalized on the daemon's machine (as
    /// given when that fails). The daemon's own directory when omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// The project the session belongs to (client protocol 1.8.0); an
    /// unknown ID is refused before anything is attached. When `runtimes`
    /// is omitted, the session attaches the project's default `global` and
    /// `runtimes` instead of the usual ones, if it has defaults.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<ProjectId>,
    /// Values for the config options of the session's ACP agent (client
    /// protocol 1.26.0), such as its model and effort, which its new ACP
    /// sessions start with, on top of the agent document's `acp.config`.
    /// The options are the agent's `AgentRuntime.options`; one the agent
    /// does not offer when its session starts is skipped with a
    /// diagnostic. Refused for an agent that is not an ACP agent.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(length(max = 64))]
    pub agent_options: Vec<crate::AcpOptionChoice>,
    /// The session's tool group and skill choices (client protocol 1.82.0;
    /// `docs/site/specs/session-tool-groups.md` section 5.5): exact
    /// selectors and skill names. When omitted and `project` has defaults
    /// for them, the session starts with a copy of those.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exposure: Option<crate::ToolExposure>,
}

const fn attach_global() -> bool {
    true
}

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn attaches_global(global: &bool) -> bool {
    *global
}

impl SessionCreateParams {
    /// Create a session with the default mode, no overlay rules, and the
    /// default `global` and `local` runtimes.
    #[must_use]
    pub const fn new(selection: RunSelection) -> Self {
        Self {
            selection,
            permission_mode: None,
            permission_rules: Vec::new(),
            runtimes: None,
            global: true,
            cwd: None,
            project: None,
            agent_options: Vec::new(),
            exposure: None,
        }
    }
}

/// One runtime a session attaches.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeAttachRequest {
    pub runtime: RuntimeId,
    /// The capability to attach; the runtime's only capability when
    /// omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capability: Option<CapabilityName>,
    /// Required exactly when the capability takes a workspace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
pub struct SessionCreateResult {
    pub session: SessionMeta,
    /// The session's runtime attachments, in attach order.
    pub runtimes: Vec<RuntimeAttachment>,
}

pub const SESSION_RUNTIME_ATTACH_METHOD: &str = "session.runtime.attach";
pub const SESSION_RUNTIME_DETACH_METHOD: &str = "session.runtime.detach";
pub const RUNTIME_LIST_METHOD: &str = "runtime.list";
pub const SESSION_RUNTIME_LIST_METHOD: &str = "session.runtime.list";
pub const RUNTIME_CHANGED_METHOD: &str = "runtime.changed";
pub const RUNTIME_RECONNECT_METHOD: &str = "runtime.reconnect";
pub const RUNTIME_CONNECT_METHOD: &str = "runtime.connect";
pub const RUNTIME_DISCONNECT_METHOD: &str = "runtime.disconnect";
pub const RUNTIME_AGENT_LIST_METHOD: &str = "runtime.agent.list";
pub const RUNTIME_AGENT_SET_METHOD: &str = "runtime.agent.set";
pub const RUNTIME_AGENT_DELETE_METHOD: &str = "runtime.agent.delete";
pub const RUNTIME_AGENT_RENAME_METHOD: &str = "runtime.agent.rename";
pub const MCP_SERVER_RENAME_METHOD: &str = "mcp.server.rename";
pub const MACHINE_LIST_METHOD: &str = "machine.list";
pub const MACHINE_RENAME_METHOD: &str = "machine.rename";
pub const MACHINE_ASSIGN_METHOD: &str = "machine.assign";
pub const MACHINE_UNASSIGN_METHOD: &str = "machine.unassign";
pub const MACHINE_MERGE_METHOD: &str = "machine.merge";
pub const MACHINE_DELETE_METHOD: &str = "machine.delete";
pub const MACHINE_RUNTIME_DELETE_METHOD: &str = "machine.runtime.delete";
pub const MACHINE_RUNTIME_TOKEN_METHOD: &str = "machine.runtime_token";
pub const MACHINE_CHANGED_METHOD: &str = "machine.changed";
pub const MEMORY_LIST_METHOD: &str = "memory.list";
pub const MEMORY_READ_METHOD: &str = "memory.read";
pub const MEMORY_WRITE_METHOD: &str = "memory.write";
pub const MEMORY_DELETE_METHOD: &str = "memory.delete";
pub const MEMORY_CHANGED_METHOD: &str = "memory.changed";
pub const PLUGIN_LIST_METHOD: &str = "plugin.list";
pub const PLUGIN_RESTART_METHOD: &str = "plugin.restart";
pub const PLUGIN_CHANGED_METHOD: &str = "plugin.changed";
pub const PLUGIN_SETTINGS_GET_METHOD: &str = "plugin.settings.get";
pub const PLUGIN_SETTINGS_SET_METHOD: &str = "plugin.settings.set";
pub const RUN_TOOL_BACKGROUND_METHOD: &str = "run.tool_background";
pub const SESSION_BACKGROUND_LIST_METHOD: &str = "session.background.list";
pub const SESSION_BACKGROUND_STOP_METHOD: &str = "session.background.stop";
pub const SESSION_BACKGROUND_DELETE_METHOD: &str = "session.background.delete";
pub const BACKGROUND_CHANGED_METHOD: &str = "background.changed";

/// Move an executing call of a background-capable tool to the background,
/// as `docs/site/specs/background-tools.md` section 4 specifies. The call
/// detaches once it reaches its detach point.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RunToolBackgroundParams {
    pub run_id: RunId,
    pub call_id: ToolCallId,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct RunToolBackgroundResult {
    /// False when the call is not an executing call of a background-capable
    /// tool.
    pub accepted: bool,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SessionBackgroundListParams {
    pub session: SessionId,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct SessionBackgroundListResult {
    pub calls: Vec<BackgroundCall>,
}

/// Stop a background call as the user. The call still reports to the model.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SessionBackgroundStopParams {
    pub session: SessionId,
    pub job: String,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct SessionBackgroundStopResult {}

/// Stop following an ACP agent's own command (`agent_task`) as the user
/// (client protocol 1.111.0), for one the agent will not report the end of,
/// such as a command it lost track of. Cookie runs nothing of the agent's,
/// so this ends nothing: the command leaves the session's background calls
/// and stops holding the session, the agent's process, and a daemon
/// restart, and the session records it as forgotten
/// (`AcpBackgroundEnded.dropped`). Refused for a call cookie can stop.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SessionBackgroundForgetParams {
    pub session: SessionId,
    pub job: String,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct SessionBackgroundForgetResult {}

/// A session's background calls changed.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct BackgroundChangedNotification {
    pub session_id: SessionId,
    /// The session's background calls now.
    pub calls: Vec<BackgroundCall>,
}

/// One call running in the background.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct BackgroundCall {
    pub job: String,
    /// The tool's name as the model called it.
    pub tool: String,
    pub tool_call_id: ToolCallId,
    /// The call's display argument.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display: Option<String>,
    pub started_at: jiff::Timestamp,
    pub detached_at: jiff::Timestamp,
    pub by: BackgroundActor,
    /// An ACP agent's own command, still running after its call ended
    /// (client protocol 1.40.0): `job` is its terminal, and the agent runs
    /// it, so cookie cannot stop it; the user can forget it
    /// (`session.background.delete`, 1.111.0).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub agent_task: bool,
}

/// Who moved a call to the background.
///
/// A value this build does not know reads as `model`.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
#[schemars(extend("x-open" = true))]
pub enum BackgroundActor {
    User,
    #[serde(other)]
    Model,
}

/// Attach a runtime to a session that has no active run. The instance is
/// started first when it is not running; a failure records nothing.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SessionRuntimeAttachParams {
    pub session: SessionId,
    pub runtime: RuntimeId,
    /// The capability to attach; the runtime's only capability when
    /// omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capability: Option<CapabilityName>,
    /// Required exactly when the capability takes a workspace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct SessionRuntimeAttachResult {
    /// The new attachment, under the name the session gave it.
    pub attachment: RuntimeAttachment,
    /// Every attachment of the session afterwards, in attach order.
    pub runtimes: Vec<RuntimeAttachment>,
}

/// Remove an attachment from a session that has no active run.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SessionRuntimeDetachParams {
    pub session: SessionId,
    pub name: AttachmentName,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct SessionRuntimeDetachResult {
    /// Every attachment of the session afterwards, in attach order.
    pub runtimes: Vec<RuntimeAttachment>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimesListParams {}

/// The runtimes one session works on, as a client that may not read
/// `runtime.list` learns their machines (client protocol 1.89.0;
/// `docs/site/specs/tool-call-machines.md` section 4.1). Answered with a
/// [`RuntimesListResult`] of those runtimes, holding what they are and no more:
/// `capabilities` and `instances` empty, no `message` or activity.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SessionRuntimesListParams {
    pub session: SessionId,
}

/// The runtimes sessions can attach and the capability instances this
/// daemon has opened.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct RuntimesListResult {
    pub runtimes: Vec<RuntimeListing>,
    pub instances: Vec<RuntimeInstanceInfo>,
}

/// Retry a runtime instance now: a failed instance is started again, under a
/// new generation; a ready or reconnecting one is left as it is, and one
/// that is not running is started.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimesReconnectParams {
    pub runtime: RuntimeId,
    /// The instance's capability; the runtime's only capability when
    /// omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capability: Option<CapabilityName>,
    /// Required exactly when the capability takes a workspace: the
    /// instance's workspace as `runtime.list` reports it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct RuntimesReconnectResult {
    /// The instance afterwards.
    pub instance: RuntimeInstanceInfo,
}

/// `runtime.connect` and `runtime.disconnect` (client protocol 1.55.0):
/// connect a runtime the daemon starts (`lifetime: spawned`) without
/// opening an instance, to try that it starts, or disconnect it.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimesConnectParams {
    pub runtime: RuntimeId,
    /// For `runtime.disconnect` of a per-session runtime: the root session
    /// whose process stops (client protocol 1.102.0). Without it, every
    /// idle process of the runtime stops. Refused for `runtime.connect`
    /// and for a runtime one process serves.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<SessionId>,
}

/// The runtime afterwards, as `runtime.list` reports it.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct RuntimesConnectResult {
    pub runtime: RuntimeListing,
}

/// `runtime.agent.list` (client protocol 1.37.0): the ACP agents a
/// runtime's `[runtimes.<id>.acp.agents]` declares.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimesAgentsListParams {
    pub runtime: RuntimeId,
}

/// The runtime's ACP agent declarations, in key order, as the daemon's
/// configuration has them now.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct RuntimesAgentsResult {
    pub agents: Vec<RuntimeAgentDeclaration>,
}

/// One `[runtimes.<id>.acp.agents.<agent>]` declaration.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct RuntimeAgentDeclaration {
    /// The table key, which is also the ID of the agent it offers.
    pub agent: AgentId,
    pub definition: AcpAgentDefinition,
    /// The runtime reported it and a session that attaches the runtime can
    /// run it now.
    pub available: bool,
    /// The agent documents that run it: the one of its own ID and the
    /// templates whose `acp.agent` names it, as `config.read` paths
    /// (`agents/<id>.md`); empty when none exists yet.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub documents: Vec<String>,
}

/// Who searches an ACP agent's tools (client protocol 1.116.0;
/// `docs/site/specs/acp-tools-on-demand.md`). A value this build does not
/// know reads as `unknown`, which a declaration cannot be set to.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
#[schemars(extend("x-open" = true))]
pub enum AcpToolSearch {
    /// The agent's harness searches its own tools: cookie's MCP bridge
    /// lists every tool.
    Agent,
    /// The bridge serves deferred tools on demand, through `tool_search`
    /// and `tool_call`.
    #[default]
    Cookie,
    #[serde(other)]
    Unknown,
}

impl AcpToolSearch {
    /// The value `config.toml` takes, `None` for [`Self::Unknown`].
    #[must_use]
    pub const fn as_str(self) -> Option<&'static str> {
        match self {
            Self::Agent => Some("agent"),
            Self::Cookie => Some("cookie"),
            Self::Unknown => None,
        }
    }
}

/// What an ACP agent declaration sets.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct AcpAgentDefinition {
    /// The program and its arguments, run without a shell on the runtime's
    /// machine.
    pub command: Vec<String>,
    /// Variables merged over the runtime's environment.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    pub enabled: bool,
    /// How long the agent's prompt cache lives, such as `"1h"` (`"0s"`
    /// never expires; client protocol 1.78.0).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_ttl: Option<String>,
    /// Who searches its tools; absent is the default, `cookie` (client
    /// protocol 1.116.0).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_search: Option<AcpToolSearch>,
}

/// `runtime.agent.set` (client protocol 1.37.0): adds the declaration
/// `agent` to the runtime, or replaces it.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimesAgentsSetParams {
    pub runtime: RuntimeId,
    pub agent: AgentId,
    pub definition: AcpAgentDefinition,
}

/// `runtime.agent.delete` (client protocol 1.37.0).
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimesAgentsRemoveParams {
    pub runtime: RuntimeId,
    pub agent: AgentId,
}

/// `runtime.agent.rename` (client protocol 1.37.0): moves the declaration
/// `agent` to `new_agent`, and, when no other runtime declares `agent`, its
/// document `agents/<agent>.md` to `agents/<new_agent>.md`.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimesAgentsRenameParams {
    pub runtime: RuntimeId,
    pub agent: AgentId,
    pub new_agent: AgentId,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct RuntimesAgentsRenameResult {
    pub agents: Vec<RuntimeAgentDeclaration>,
    /// The documents the rename moved, as `config.read` paths.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub moved: Vec<String>,
    /// The templates whose `acp.agent` still names the old key, which no
    /// runtime may declare any more.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stale_templates: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct RuntimeListing {
    pub runtime_id: RuntimeId,
    pub lifetime: RuntimeLifetime,
    /// Whether the daemon holds a connection to the runtime now.
    pub connected: bool,
    /// What the runtime offers; empty until it has connected once.
    pub capabilities: Vec<RuntimeCapabilityInfo>,
    /// The runtime's operating system, once it has connected and said.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform: Option<String>,
    /// The machine the runtime belongs to: the one it is assigned to while
    /// it is connected, else the one it is pinned to or the daemon last saw
    /// it on (client protocol 1.10.0: remembered across restarts). Absent
    /// while the daemon cannot tell.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<MachineName>,
    /// The home directory the runtime reported when it last connected, as a
    /// canonical absolute path on its machine (client protocol 1.7.0).
    /// Clients show the paths of the runtime's attachments under it as `~/…`;
    /// without one they show them absolute.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home: Option<String>,
    /// Why the last attempt to connect failed, while it is not connected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// Active runs of sessions that attach the runtime (client protocol
    /// 1.55.0); `runtime.disconnect` is refused while any run or
    /// background call uses it. Always 0 for `global` and `local`.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub active_runs: u32,
    /// Background calls executing on the runtime (client protocol 1.55.0).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub background_calls: u32,
    /// Whether each session tree gets its own process of the runtime, from
    /// its template's `scope = "session"` (client protocol 1.102.0;
    /// temporary runtimes spec section 7): `instances` name each process's
    /// root session as `owner`. False from a 1.101.0 daemon.
    #[serde(default, skip_serializing_if = "is_false")]
    pub per_session: bool,
    /// How a dial-in runtime's connections went since the daemon started
    /// (client protocol 4.4.0): absent for other runtimes, and for one that
    /// has neither connected nor been refused. Clients show it once the
    /// runtime reconnected or was refused, so a connection that keeps
    /// dropping is seen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection_history: Option<ConnectionHistory>,
}

/// A dial-in runtime's connections since the daemon started.
#[derive(Clone, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct ConnectionHistory {
    /// Times the runtime connected, the first included.
    pub connections: u32,
    /// Times a runtime dialing in under the ID was refused, as when the
    /// daemon still held the old connection.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub refused: u32,
    /// The latest refusal or dropped connection, and when it was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_problem: Option<ConnectionProblem>,
}

/// One refusal or dropped connection of a dial-in runtime.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct ConnectionProblem {
    pub at: jiff::Timestamp,
    /// What happened, in words: the refusal's reason or why the connection
    /// ended.
    pub reason: String,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MachinesListParams {}

/// Every machine of the daemon's machine registry, in name order. Each
/// `machine.*` change answers with the machines afterwards.
#[derive(Clone, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct MachinesListResult {
    pub machines: Vec<MachineInfo>,
}

/// One machine: a computer that runtimes run on.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct MachineInfo {
    pub name: MachineName,
    /// The opaque machine IDs the machine stands for: a runtime that
    /// reports one of them belongs to it.
    pub ids: Vec<String>,
    /// Runtime IDs pinned to the machine, whatever they report.
    pub pinned: Vec<RuntimeId>,
    /// The connected runtimes assigned to the machine, by runtime ID.
    pub connected: Vec<MachineRuntime>,
    /// The runtimes not connected now that the daemon remembers on the
    /// machine, by runtime ID (client protocol 1.10.0). Empty from an older
    /// daemon.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub remembered: Vec<RememberedRuntime>,
    /// The operating system its connected runtimes report, when they agree.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform: Option<String>,
    /// The memory files in the machine's memory folder.
    pub memories: u64,
}

/// A connected runtime assigned to a machine.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct MachineRuntime {
    pub runtime_id: RuntimeId,
    pub assigned_by: MachineAssignment,
    /// The operating system the runtime reports.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform: Option<String>,
    /// The user may browse the runtime's files with `file.*` (client
    /// protocol 1.112.0).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub browse: bool,
    /// With `browse`, an opaque ID of the files the runtime sees: runtimes
    /// of the machine with the same one see the same files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filesystem: Option<String>,
}

/// A runtime the daemon remembers on a machine while it is not connected
/// (client protocol 1.10.0): one that connected before, whose machine ID,
/// platform, and home the registry recorded.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct RememberedRuntime {
    pub runtime_id: RuntimeId,
    /// `pinned` when the machine pins the runtime ID, else `last_seen`.
    pub assigned_by: MachineAssignment,
    /// The operating system the runtime reported when it last connected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform: Option<String>,
    /// The home directory the runtime reported when it last connected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home: Option<String>,
    /// When the daemon last saw the runtime connect or disconnect.
    pub last_seen: jiff::Timestamp,
}

crate::open_enum! {
    /// Why a runtime belongs to its machine.
    #[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, JsonSchema, PartialEq, Serialize)]
    #[serde(rename_all = "snake_case")]
    pub enum MachineAssignment {
        /// The machine pins the runtime ID.
        Pinned,
        /// The machine stands for the machine ID the runtime reports.
        MachineId,
        /// The runtime is not connected, and the machine stands for the
        /// machine ID it reported when the daemon last saw it (client
        /// protocol 1.10.0).
        LastSeen,
    }
}

/// Rename a machine; its memory folder moves with it.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MachinesRenameParams {
    pub machine: MachineName,
    pub name: MachineName,
}

/// Pin a runtime ID to a machine, created when the name is new, and remove
/// its pin from any other machine.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MachinesAssignParams {
    pub runtime: RuntimeId,
    pub machine: MachineName,
}

/// Remove a runtime's pin, so that it belongs to the machine of the machine
/// ID it reports.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MachinesUnassignParams {
    pub runtime: RuntimeId,
}

/// Move one machine's IDs, pins, and memories into another and remove it.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MachinesMergeParams {
    pub from: MachineName,
    pub into: MachineName,
}

/// Remove a machine that has no connected runtimes and no memories. The
/// records of runtimes remembered on it go with it.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MachinesForgetParams {
    pub machine: MachineName,
}

/// Drop the record of a runtime that is not connected, so the daemon no
/// longer remembers where it ran (client protocol 1.10.0). A pin stays.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MachinesForgetRuntimeParams {
    pub runtime: RuntimeId,
}

/// Ask for the daemon's runtime token (client protocol 1.87.0).
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MachinesRuntimeTokenParams {}

/// The daemon's `[server] runtime_token`: what a runtime that dials in
/// presents on `/runtime` instead of the client token, which it never opens
/// `/ws` with. `None` when the daemon serves without one.
#[derive(Clone, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct MachinesRuntimeTokenResult {
    pub token: Option<String>,
}

impl std::fmt::Debug for MachinesRuntimeTokenResult {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("MachinesRuntimeTokenResult")
            .field("token", &self.token.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

/// The machine registry changed, or a runtime was assigned to a new
/// machine; refetch `machine.list` and `runtime.list`.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct MachinesChangedNotification {}

/// How the daemon reaches a runtime.
///
/// A value this build does not know reads as `spawned`.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
#[schemars(extend("x-open" = true))]
pub enum RuntimeLifetime {
    /// Built into the daemon: `global` and `local`.
    Builtin,
    /// Connected to the daemon on its own: a persistent runtime, or one a
    /// client runs for as long as it does.
    DialIn,
    /// Started by the daemon from a `[runtimes.<id>]` template.
    #[serde(other)]
    Spawned,
}

/// One capability a runtime offers.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct RuntimeCapabilityInfo {
    pub name: CapabilityName,
    /// The capability's self-declared kind label.
    pub kind: RuntimeKind,
    /// Whether attaching it requires a workspace.
    pub takes_workspace: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct RuntimeInstanceInfo {
    pub runtime_id: RuntimeId,
    /// The root session whose process of a per-session runtime the
    /// instance runs on (client protocol 1.102.0; temporary runtimes spec
    /// section 7).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<SessionId>,
    pub capability: CapabilityName,
    /// The name the instance reports; absent until it has started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachment_name: Option<AttachmentName>,
    /// The kind the instance reports; absent until it has started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<RuntimeKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform: Option<String>,
    pub status: RuntimeInstanceStatus,
    /// Why the instance failed, when it did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

crate::open_enum! {
    #[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, JsonSchema, PartialEq, Serialize)]
    #[serde(rename_all = "snake_case")]
    pub enum RuntimeInstanceStatus {
        Starting,
        Ready,
        Reconnecting,
        Failed,
        Stopped,
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PluginsListParams {}

/// The configured plugins, in the order their hooks run.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct PluginsListResult {
    pub plugins: Vec<PluginInfo>,
}

/// Start a plugin again now: a failed or stopped plugin restarts, and a
/// connected one is stopped and restarted.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PluginsRestartParams {
    pub name: String,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct PluginsRestartResult {}

/// A plugin's settings form and the values stored for it (client protocol
/// 1.81.0).
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PluginsSettingsGetParams {
    pub name: String,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
pub struct PluginsSettingsGetResult {
    /// The form the plugin last declared.
    pub form: crate::ElicitationForm,
    /// The stored values of its fields that are not secret.
    #[serde(default)]
    pub values: crate::ElicitationContent,
    /// The names of its secret fields that have a value; a secret's value
    /// never leaves the daemon.
    #[serde(default)]
    pub secrets_set: Vec<String>,
}

/// Changes a plugin's settings (client protocol 1.81.0): each named field
/// takes its value, or loses it for `null`; a field left out keeps its
/// value. The result is checked against the plugin's form, and then a
/// plugin that takes settings live is told, and any other restarted.
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PluginsSettingsSetParams {
    pub name: String,
    pub values: BTreeMap<String, Option<crate::ElicitationValue>>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct PluginsSettingsSetResult {}

/// A plugin's status changed; refetch `plugin.list`.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct PluginsChangedNotification {}

/// One configured plugin as clients see it.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct PluginInfo {
    pub name: String,
    pub state: PluginState,
    /// Why the plugin failed or last disconnected, or what it could not do.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The names its tools are declared under.
    pub tools: Vec<String>,
    /// The hooks it intercepts, in no particular order.
    pub hooks: Vec<crate::HookName>,
    /// The event types it subscribes to; empty for none.
    pub subscribe_events: Vec<crate::EventPattern>,
    pub subscribe_bus: bool,
    pub publish_bus: bool,
    /// Its producer messaging is open: the plugin declares it and its
    /// configuration enables it.
    pub producer_messaging: bool,
    /// Events and bus notifications dropped because it fell behind.
    pub dropped_events: u64,
    /// What the plugin last wrote to standard error.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stderr: Option<String>,
    /// Where the daemon serves the plugin's pages, `/plugins/<name>/` with
    /// the name percent-encoded, relative to the daemon's web page (client
    /// protocol 1.80.0). Present while the plugin is connected and has
    /// declared pages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ui_path: Option<String>,
    /// The plugin declared a settings form (client protocol 1.81.0), which
    /// `plugin.settings.get` returns.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub has_settings: bool,
    /// A required field of its settings form has no value.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub settings_missing: bool,
}

crate::open_enum! {
    #[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, JsonSchema, PartialEq, Serialize)]
    #[serde(rename_all = "snake_case")]
    pub enum PluginState {
        /// Configured with `enabled = false`.
        Disabled,
        Starting,
        Connected,
        /// The connection dropped and the daemon is restarting it.
        Reconnecting,
        /// Every start attempt failed; `plugin.restart` tries again.
        Failed,
        /// Stopped with the daemon.
        Stopped,
    }
}

/// A runtime template was registered or an instance's status changed;
/// refetch `runtime.list`.
#[derive(Clone, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct RuntimesChangedNotification {
    /// Instances that failed to start, or dropped and did not reconnect,
    /// that sessions this connection subscribes to are attached to. Absent
    /// when the change carries no failure.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failures: Vec<RuntimeFailure>,
}

/// A runtime instance that is unavailable to the sessions attached to it.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct RuntimeFailure {
    pub runtime_id: RuntimeId,
    pub capability: CapabilityName,
    /// The instance's workspace, for a template that takes one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    pub reason: String,
    /// The affected sessions among those this connection subscribes to.
    pub session_ids: Vec<SessionId>,
}
#[derive(Clone, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SessionListParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd_identity: Option<CwdIdentity>,
    /// Only the sessions of one project, or with `"none"` those in no
    /// project (client protocol 1.8.0).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<ProjectFilter>,
    /// Only the root sessions last active at or after this time, and every
    /// unread or busy one (a run, an approval or question, a background
    /// call, or a subagent that can wake it) whatever its age (client
    /// protocol 1.57.0), and from 1.66.0 every pinned one and every one an
    /// enabled cron job with a next fire targets. Absent: every session,
    /// with `before` absent too.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_since: Option<jiff::Timestamp>,
    /// The `older` cursor of a previous answer: only the root sessions
    /// last active before it, reaching back, without `active_since`, to the
    /// start of the newest month that holds any (client protocol 1.57.0).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<jiff::Timestamp>,
    /// List the archived root sessions instead of the others, by their
    /// last activity, with `active_since` and `before` as for the others
    /// (`docs/site/specs/large-sessions.md` section 3.2, client protocol
    /// 4.6.0). Archived roots are never in the other list.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub archived: bool,
}
#[derive(Clone, Debug, Default, Deserialize, JsonSchema, PartialEq, Serialize)]
pub struct SessionListResult {
    pub sessions: Vec<SessionMeta>,
    /// The cursor that asks for the next older sessions as `before`, or
    /// absent once nothing is older; always absent for a request without
    /// `active_since` or `before`, and from an older daemon (client
    /// protocol 1.57.0).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub older: Option<jiff::Timestamp>,
}
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SessionGetParams {
    pub session: SessionId,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
pub struct SessionGetResult {
    pub session: SessionMeta,
    /// The session's runtime attachments, in attach order.
    pub runtimes: Vec<RuntimeAttachment>,
    /// For an archived session, what its Archived page shows from the tree
    /// index (client protocol 4.6.0); its events cannot be read until
    /// `session.unarchive`. Absent for any other session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived: Option<SessionArchive>,
}

/// An archived session as its tree index keeps it
/// (`docs/site/specs/large-sessions.md` section 3.4).
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct SessionArchive {
    /// The session whose archive holds this one: itself, or the session
    /// above it that was archived with everything below it. Unarchiving
    /// brings that whole archive back.
    pub archived_with: SessionId,
    /// The session's final result: the last assistant message of its latest
    /// turn, when it had one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SessionGoalGetParams {
    pub session: SessionId,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct SessionGoalGetResult {
    #[serde(deserialize_with = "crate::deserialize_required_option")]
    #[schemars(with = "crate::NullableSchema<GoalState>", required)]
    pub goal: Option<GoalState>,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SessionGoalSetParams {
    pub session: SessionId,
    pub objective: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection: Option<RunSelection>,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct SessionGoalSetResult {
    pub goal: GoalState,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SessionGoalLifecycleParams {
    pub session: SessionId,
    pub goal_id: GoalId,
    pub expected_revision: u64,
    pub action: GoalLifecycleAction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection: Option<RunSelection>,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct SessionGoalLifecycleResult {
    pub goal: GoalState,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SessionProducersParams {
    pub session_id: SessionId,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct SessionProducersResult {
    pub producers: Vec<ProducerRegistration>,
    /// The recovery state of every producer source the session can hear from.
    pub sources: Vec<ProducerSourceState>,
}

#[derive(Clone, Debug, Default, Deserialize, JsonSchema, PartialEq, Serialize)]
pub struct UsageRollup {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub reasoning_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub request_count: u64,
    #[serde(deserialize_with = "deserialize_required_option")]
    #[schemars(with = "crate::NullableSchema<f64>", required)]
    pub cache_hit_rate: Option<f64>,
    #[serde(deserialize_with = "deserialize_required_option")]
    #[schemars(with = "crate::NullableSchema<f64>", required)]
    pub estimated_cost_usd: Option<f64>,
    pub by_model: BTreeMap<ModelKey, ModelUsageRollup>,
    #[serde(skip)]
    #[schemars(skip)]
    pub arithmetic_overflow: bool,
}

#[derive(Clone, Debug, Default, Deserialize, JsonSchema, PartialEq, Serialize)]
pub struct ModelUsageRollup {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub reasoning_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub request_count: u64,
    #[serde(deserialize_with = "deserialize_required_option")]
    #[schemars(with = "crate::NullableSchema<f64>", required)]
    pub cache_hit_rate: Option<f64>,
    #[serde(deserialize_with = "deserialize_required_option")]
    #[schemars(with = "crate::NullableSchema<f64>", required)]
    pub estimated_cost_usd: Option<f64>,
    #[serde(skip)]
    #[schemars(skip)]
    pub observed: UsageObservations,
    #[serde(skip)]
    #[schemars(skip)]
    pub arithmetic_overflow: bool,
}

#[doc(hidden)]
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum UsageCostProvenance {
    Stamped(Option<u64>),
}

/// What a model's rollup keeps of the requests it counted, never on the wire:
/// what its cache hit rate and its cost are worked out from, summed, and the
/// latest request, which a provisionally counted turn takes back out. Summed,
/// not listed, so it does not grow with the session
/// (`docs/site/specs/forever-sessions.md` section 6).
#[doc(hidden)]
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct UsageObservations {
    /// How many requests it counted.
    pub count: u64,
    /// The latest of them and the cost it was stamped with.
    pub latest: Option<(Usage, UsageCostProvenance)>,
    /// Of the requests that reported a cache read: how many, their input tokens,
    /// and their cache-read tokens, and how many of them reported no input,
    /// which leaves the hit rate unknown.
    pub cache_reported: u64,
    pub cache_input_tokens: u128,
    pub cache_read_tokens: u128,
    pub cache_without_input: u64,
    /// The stamped costs, in pico-USD times a million, and how many requests had
    /// none, which leaves the cost unknown.
    pub cost: u128,
    pub unpriced: u64,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SessionUsageParams {
    pub session: SessionId,
    /// Whether to add up the session's whole delegation tree: the session
    /// and every session delegated below it.
    #[serde(default)]
    pub tree: bool,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
pub struct SessionUsageResult {
    pub session: SessionId,
    pub usage: UsageRollup,
    /// With `tree`: how many sessions `usage` adds up, the session
    /// included. Absent without `tree`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_count: Option<u64>,
    /// With `tree`: the bytes the files of the sessions `usage` adds up
    /// take on disk (event logs, caches, artifacts, and the tree's blobs
    /// when the tree is a root's), as file sizes read when asked. Absent
    /// without `tree`, and from daemons before client protocol 4.1.0.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage_bytes: Option<u64>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
pub struct ChildSummary {
    pub session_id: SessionId,
    pub agent: AgentId,
    #[serde(deserialize_with = "deserialize_nullable_title")]
    #[schemars(with = "crate::NullableSchema<SessionTitle>", required)]
    pub title: Option<SessionTitle>,
    pub title_updated_seq: u64,
    pub status: SessionStatus,
    #[serde(deserialize_with = "deserialize_nullable_usage")]
    #[schemars(with = "crate::NullableSchema<Usage>", required)]
    pub usage: Option<Usage>,
}
fn deserialize_nullable_title<'de, D>(d: D) -> Result<Option<SessionTitle>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::deserialize(d)
}
fn deserialize_nullable_usage<'de, D>(d: D) -> Result<Option<Usage>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::deserialize(d)
}
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
pub struct SessionTree {
    pub session: SessionMeta,
    pub children: Vec<SessionTree>,
}
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SessionTreeParams {
    pub session: SessionId,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
pub struct SessionTreeResult {
    pub tree: SessionTree,
}
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SessionResumeParams {
    pub session: SessionId,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
pub struct SessionResumeResult {
    pub session: SessionMeta,
    /// The session's runtime attachments, in attach order.
    pub runtimes: Vec<RuntimeAttachment>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SessionSetPermissionModeParams {
    pub session: SessionId,
    pub mode: PermissionMode,
}
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct SessionSetPermissionModeResult {}

/// A value this build does not know reads as `default`.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
#[schemars(extend("x-open" = true))]
pub enum PermissionRuleSource {
    SessionOverlay,
    ApprovalAgent,
    AgentDocument,
    #[serde(other)]
    Default,
}

impl PermissionRuleSource {
    #[must_use]
    pub const fn is_session_rule(self) -> bool {
        matches!(self, Self::SessionOverlay | Self::ApprovalAgent)
    }
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct EffectivePermissionRule {
    /// The rule's runtime selector, when it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<RuntimeId>,
    pub resource: WildcardPattern,
    pub effect: PermissionEffect,
    pub source: PermissionRuleSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewer: Option<crate::ReviewerPermissionAttribution>,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct EffectivePermissionAction {
    pub action: PermissionAction,
    pub effect: PermissionEffect,
    pub source: PermissionRuleSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewer: Option<crate::ReviewerPermissionAttribution>,
    pub patterns: Vec<EffectivePermissionRule>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SessionPermissionGetParams {
    pub session: SessionId,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct SessionPermissionGetResult {
    pub permissions: Vec<EffectivePermissionAction>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_mode: Option<PermissionMode>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(length(max = 64))]
    pub suggestions: Vec<crate::PermissionRuleSuggestion>,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SessionPermissionSuggestionsSetParams {
    pub session: SessionId,
    #[schemars(length(max = 64))]
    pub suggestions: Vec<crate::PermissionRuleSuggestion>,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SessionPermissionSetParams {
    pub session: SessionId,
    pub action: PermissionAction,
    /// Runtime selector; absent for a rule that applies everywhere.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<RuntimeId>,
    pub resource: WildcardPattern,
    pub effect: PermissionEffect,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SessionPermissionClearParams {
    pub session: SessionId,
    pub action: PermissionAction,
    /// Runtime selector of the rule to clear; absent for an unqualified rule.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<RuntimeId>,
    pub resource: WildcardPattern,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct SessionPermissionMutationResult {
    pub permissions: Vec<EffectivePermissionAction>,
}

/// Preview the effective permissions a session created with `selection`
/// and the overlay `rules` would have, without creating it.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SessionPermissionPreviewParams {
    pub selection: RunSelection,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(length(max = 256))]
    pub rules: Vec<PermissionRule>,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct SessionPermissionPreviewResult {
    pub permissions: Vec<EffectivePermissionAction>,
}

/// Where a skill comes from: `project`, `official` (an official skill the
/// daemon keeps up to date, since client protocol 1.22.0), or `user`. A
/// value this build does not know reads as `user`.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
#[schemars(extend("x-open" = true))]
pub enum SkillSource {
    Project,
    // An official skill the daemon keeps up to date (client protocol
    // 1.22.0); a user or project skill of the same name wins.
    Official,
    #[serde(other)]
    User,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct SkillDescriptor {
    pub name: String,
    pub description: String,
    #[serde(deserialize_with = "crate::deserialize_required_option")]
    #[schemars(with = "crate::NullableSchema<String>", required)]
    pub when_to_use: Option<String>,
    pub location: String,
    pub source: SkillSource,
    pub precedence_winner: bool,
    pub permission_effect: PermissionEffect,
    pub visible: bool,
    pub user_invocable: bool,
    #[serde(deserialize_with = "crate::deserialize_required_option")]
    #[schemars(with = "crate::NullableSchema<String>", required)]
    pub argument_hint: Option<String>,
    /// An official skill's version (client protocol 1.22.0).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SkillsListParams {
    /// The session whose skills to list; the daemon's own (user and
    /// official skills) when absent (client protocol 1.22.0).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "SessionId")]
    pub session: Option<SessionId>,
}

pub const SKILL_UPDATE_METHOD: &str = "skill.update";

/// `skill.update`: refresh the official skills now.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SkillsUpdateParams {}

/// One official skill the daemon keeps.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct OfficialSkill {
    pub name: String,
    pub version: String,
}

/// What `skill.update` did: the official skills kept afterwards, what
/// changed, and why the refresh failed, if it did (the cached skills stay).
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct SkillsUpdateResult {
    /// `false` when `[skills] official` is off: nothing was refreshed.
    pub enabled: bool,
    #[schemars(length(max = 1024))]
    pub skills: Vec<OfficialSkill>,
    /// Skills added or changed by this refresh.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub updated: Vec<String>,
    /// Skills removed by this refresh.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub removed: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

pub const AGENT_UPDATE_METHOD: &str = "agent.update";

/// `agent.update`: refresh the official agents now (client protocol
/// 1.56.0).
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AgentsUpdateParams {}

/// One official agent the daemon keeps.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct OfficialAgent {
    pub id: AgentId,
    pub version: String,
}

/// One official template the daemon keeps (client protocol 1.77.0): the
/// file `_<name>.md`, named without its `_`.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct OfficialTemplate {
    pub name: AgentId,
    pub version: String,
}

/// What `agent.update` did: the official agents kept afterwards, what
/// changed, and why the refresh failed, if it did (the cached agents stay).
/// Templates are listed apart, in the fields since 1.77.0: a template's
/// `_<name>` is no agent ID.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct AgentsUpdateResult {
    /// `false` when `[agents] official` is off: nothing was refreshed.
    pub enabled: bool,
    #[schemars(length(max = 1024))]
    pub agents: Vec<OfficialAgent>,
    /// Agents added or changed by this refresh.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub updated: Vec<AgentId>,
    /// Agents removed by this refresh.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub removed: Vec<AgentId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// The official templates kept afterwards (client protocol 1.77.0).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(length(max = 1024))]
    pub templates: Vec<OfficialTemplate>,
    /// Templates added or changed by this refresh, by name (1.77.0).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub updated_templates: Vec<AgentId>,
    /// Templates removed by this refresh, by name (1.77.0).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub removed_templates: Vec<AgentId>,
}

pub const AGENT_DOCUMENTS_METHOD: &str = "agent.documents";
pub const AGENT_CUSTOMIZE_METHOD: &str = "agent.customize";
pub const AGENT_SET_ENABLED_METHOD: &str = "agent.set_enabled";
pub const AGENT_RESET_METHOD: &str = "agent.reset";
pub const AGENT_REPLACE_METHOD: &str = "agent.replace";
pub const AGENT_RESOLVED_METHOD: &str = "agent.resolved";

/// `agent.documents` (client protocol 1.75.0): every agent document with
/// where it comes from, for the agents panel
/// (`docs/site/specs/acp-onboarding.md` section 7).
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AgentsDocumentsParams {}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct AgentsDocumentsResult {
    #[schemars(length(max = 4096))]
    pub documents: Vec<AgentDocumentInfo>,
}

/// What kind of document an agents panel row is. A value this build does
/// not know reads as `unknown`.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
#[schemars(extend("x-open" = true))]
pub enum AgentDocumentKind {
    /// One of the daemon's own agents.
    Agent,
    /// An ACP agent a runtime declares.
    Acp,
    /// A template, `_<name>.md`: inherited, never an agent.
    Template,
    #[serde(other)]
    Unknown,
}

/// Where an agent's document comes from. A value this build does not know
/// reads as `unknown`.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
#[schemars(extend("x-open" = true))]
pub enum AgentDocumentOrigin {
    /// The official document; the user has none.
    Official,
    /// The user's document inherits the official one, or for an ACP agent
    /// the `_acp` template.
    Customized,
    /// The user's document replaces the official one whole.
    Replaced,
    /// The user's document, with no official counterpart.
    Own,
    /// An ACP agent with no document: it follows the `_acp` template.
    FollowsTemplate,
    /// An ACP agent with no document and no template.
    Bare,
    #[serde(other)]
    Unknown,
}

/// One row of the agents panel.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct AgentDocumentInfo {
    /// The agent's ID, or a template's `_<name>`.
    #[schemars(length(min = 1, max = 64))]
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<crate::agent::AgentPresetNameSchema>")]
    pub preset: Option<String>,
    pub kind: AgentDocumentKind,
    pub origin: AgentDocumentOrigin,
    /// The tree path the user's document inherits, such as
    /// `official_agents/primary.md`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(max = 512))]
    pub inherits: Option<String>,
    /// The tree path of the user's document, when there is one, as
    /// `config.read` names documents.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(max = 512))]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(max = 64))]
    pub official_version: Option<String>,
    /// The user's document says `enabled: false`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub disabled: bool,
}

/// An agent (or a template's `_<name>`) in a preset, or the shared ones.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AgentDocumentParams {
    #[schemars(length(min = 1, max = 64))]
    pub agent: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<crate::agent::AgentPresetNameSchema>")]
    pub preset: Option<String>,
}

/// `agent.set_enabled`: turns an agent on or off in its document of the
/// user's.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AgentsSetEnabledParams {
    #[schemars(length(min = 1, max = 64))]
    pub agent: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<crate::agent::AgentPresetNameSchema>")]
    pub preset: Option<String>,
    pub enabled: bool,
}

/// The user's document a panel call wrote or removed, as a tree path.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct AgentDocumentResult {
    #[schemars(length(min = 1, max = 512))]
    pub path: String,
}

/// `agent.resolved` (client protocol 1.103.0): an agent document after
/// every `inherit` and `{{default_prompt}}`, for reading
/// (`docs/site/specs/agent-shortcuts.md` section 4). Names either a
/// document of the tree by `path`, or an agent as the agents panel lists it
/// by `id` and `preset`; exactly one of `path` and `id`.
#[derive(Clone, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AgentsResolvedParams {
    /// A tree path such as `agents/primary.md` or
    /// `official_agents/_acp.md`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1, max = 512))]
    pub path: Option<String>,
    /// An agent's ID, or a template's `_<name>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1, max = 64))]
    pub agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<crate::agent::AgentPresetNameSchema>")]
    pub preset: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct AgentsResolvedResult {
    /// The resolved document, frontmatter and body.
    #[schemars(length(max = 1048576))]
    pub text: String,
    /// Whether `text` keeps the documents' comments; `false` when the
    /// daemon fell back to the merged frontmatter written out without them.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub comments: bool,
    /// The tree paths of the documents merged, the agent's own first.
    #[schemars(length(max = 16))]
    pub chain: Vec<String>,
    /// Whether `chain` starts with a document of the user's for the agent
    /// asked for; `false` for an ACP agent that follows its template, and
    /// for an official document.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub own_document: bool,
    /// Where each frontmatter key came from.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(length(max = 1024))]
    pub keys: Vec<AgentResolvedKey>,
    /// The lines the inherited prompt took, when `{{default_prompt}}` (or
    /// an empty body) brought one in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<AgentResolvedPrompt>,
    /// The model variables the frontmatter names, with what they resolve
    /// to.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(length(max = 64))]
    pub values: Vec<AgentResolvedValue>,
}

/// A frontmatter key of a resolved document: a top-level key, or one
/// permission action as `permissions.<action>`.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct AgentResolvedKey {
    #[schemars(length(min = 1, max = 256))]
    pub key: String,
    /// The tree path of the document of the chain it came from.
    #[schemars(length(max = 512))]
    pub source: String,
    /// Its first and last line in the result's `text`, 1-based.
    pub first_line: u32,
    pub last_line: u32,
    /// The inherited block it replaced, as written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(max = 65536))]
    pub replaced: Option<String>,
}

/// The inherited prompt in a resolved document's body.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct AgentResolvedPrompt {
    /// The tree path of the document whose prompt it is.
    #[schemars(length(max = 512))]
    pub source: String,
    /// Its first and last line in the result's `text`, 1-based.
    pub first_line: u32,
    pub last_line: u32,
}

/// A model variable, such as `${default_model}`, and what it resolves to.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct AgentResolvedValue {
    #[schemars(length(min = 1, max = 64))]
    pub name: String,
    #[schemars(length(max = 512))]
    pub value: String,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct SkillsListResult {
    pub skills: Vec<SkillDescriptor>,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SkillsGetParams {
    pub session: SessionId,
    pub name: String,
    #[serde(default)]
    pub args: String,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct SkillsGetResult {
    pub skill: SkillDescriptor,
    pub rendered: String,
}

const SKILL_SUBMISSION_PREFIX: &str = "\u{0}cookie-skill:";

#[must_use]
pub fn encode_skill_submission(name: &str, args: &str) -> String {
    encode_skill_submission_with_prompt(name, args, None)
}

#[must_use]
pub fn encode_skill_submission_with_prompt(name: &str, args: &str, prompt: Option<&str>) -> String {
    format!(
        "{SKILL_SUBMISSION_PREFIX}{}",
        serde_json::json!({"name": name, "args": args, "prompt": prompt})
    )
}

#[must_use]
pub fn decode_skill_submission(input: &str) -> Option<(String, String, Option<String>)> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Submission {
        name: String,
        args: String,
        prompt: Option<String>,
    }
    let submission: Submission =
        serde_json::from_str(input.strip_prefix(SKILL_SUBMISSION_PREFIX)?).ok()?;
    Some((submission.name, submission.args, submission.prompt))
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SessionCompactParams {
    pub session: SessionId,
    #[serde(deserialize_with = "crate::deserialize_required_option")]
    #[schemars(with = "crate::NullableSchema<SafeDisplayText>", required)]
    pub focus: Option<SafeDisplayText>,
}
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct SessionCompactResult {
    pub compacted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cancellation_reason: Option<String>,
}
/// Clears a held session's hold and sends its pending producer messages
/// (`docs/site/specs/held-sessions.md`, client protocol 1.34.0).
pub const SESSION_HELD_RESUME_METHOD: &str = "session.held.resume";
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SessionHeldResumeParams {
    pub session: SessionId,
}
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct SessionHeldResumeResult {
    /// Whether the session was held; a session that was not is left as it
    /// is.
    pub resumed: bool,
}
/// Dismisses a message waiting for a session's next run
/// (`docs/site/specs/restart-recovery.md` section 5, client protocol 3.0.0).
/// Only the restart notice can be dismissed: the next run goes without it,
/// and the session's log records the dismissal.
pub const SESSION_QUEUE_DISMISS_METHOD: &str = "session.queue.dismiss";
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SessionQueueDismissParams {
    pub session: SessionId,
    /// The waiting message: the `message_id` of the restart notice's
    /// `producer_message_accepted`.
    pub message: crate::ProducerMessageId,
}
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct SessionQueueDismissResult {
    /// Whether the notice was waiting and is now dismissed; false when a
    /// run already took it, or it was dismissed before.
    pub dismissed: bool,
}
/// One waiting producer message's full content
/// (`docs/site/specs/restart-recovery.md` section 5, client protocol 3.1.0):
/// a `SessionMeta::queue` item shows only its `title`.
pub const SESSION_QUEUE_READ_METHOD: &str = "session.queue.read";
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SessionQueueReadParams {
    pub session: SessionId,
    /// The waiting message: a queue item's `message`.
    pub message: crate::ProducerMessageId,
}
/// What `session.queue.read` found. A client reads it open: an outcome it
/// does not know fails the call with
/// `cookie_agent_protocol_transport::ClientError::UnknownOutcome`.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
#[schemars(extend("x-open" = true))]
pub enum SessionQueueReadResult {
    /// The message still waits; `content` is its whole body.
    Read { title: String, content: UserContent },
    /// The message no longer waits: a run took it, or it was dismissed.
    Gone,
}
crate::open_enum!(tagged SessionQueueReadResult, tag = "outcome", tags = [
    "gone",
    "read",
]);
pub const SESSION_COMPACT_CANCEL_METHOD: &str = "session.compact.cancel";
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SessionCompactCancelParams {
    pub session: SessionId,
}
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct SessionCompactCancelResult {
    /// Whether a manual compaction was running and is now cancelled; its
    /// `session.compact` returns without a checkpoint.
    pub cancelled: bool,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SessionRevertParams {
    pub session: SessionId,
    #[schemars(range(min = 1))]
    pub through_seq: u64,
    /// The session's last event seq the client saw. A revert of a session
    /// that has moved on since is refused rather than silently deleting
    /// what another client added.
    #[schemars(range(min = 1))]
    pub expected_last_seq: u64,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
pub struct SessionRevertResult {
    pub session: SessionMeta,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions_override: Option<String>,
}

pub const SESSION_ARCHIVE_METHOD: &str = "session.archive";
/// Archives a root session with its whole tree: packed losslessly into one
/// compressed file, out of the session list until it is unarchived
/// (`docs/site/specs/large-sessions.md` section 3.2, client protocol 4.6.0).
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SessionArchiveParams {
    /// A root session. A delegated session is refused with
    /// `not_a_root_session`. Refused with `session_tree_active` while a
    /// session of the tree is running, waits for approval or input, is
    /// queued, or has background work.
    pub session: SessionId,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
pub struct SessionArchiveResult {
    /// Every session archived, the root first; empty when it already was.
    pub archived: Vec<SessionId>,
}

pub const SESSION_UNARCHIVE_METHOD: &str = "session.unarchive";
/// Brings back the archive that holds a session: the session archived with
/// everything below it, which come back with it (client protocol 4.6.0).
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SessionUnarchiveParams {
    /// Any archived session, root or subagent.
    pub session: SessionId,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
pub struct SessionUnarchiveResult {
    /// Every session brought back, the archive's head first; empty when
    /// the session was not archived. Archives packed inside it stay
    /// archived.
    pub unarchived: Vec<SessionId>,
}

pub const SESSION_DELETE_METHOD: &str = "session.delete";
/// Deletes a root session's whole tree from disk: the root, every delegated
/// session under it, their events, metadata, and artifacts.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SessionDeleteParams {
    /// A root session. A delegated session is refused with
    /// `not_a_root_session`: its tree is deleted through its root.
    pub session: SessionId,
    /// The root's `last_event_seq` the user saw before confirming. A root
    /// whose last event is now another one is refused with
    /// `session_changed`, so a delete never removes what the user has not
    /// seen.
    #[schemars(range(min = 1))]
    pub expected_last_seq: u64,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
pub struct SessionDeleteResult {
    /// Every session that was deleted, the root first.
    pub deleted: Vec<SessionId>,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SessionForkParams {
    pub session: SessionId,
    /// The last event the fork copies. A run the prefix would leave with
    /// nothing but its `run_started` is left out, as a revert leaves it,
    /// so a fork to just before a message leaves out the run it starts;
    /// and the prefix needs no submitted message (client protocol 1.79.0).
    #[schemars(range(min = 1))]
    pub through_seq: u64,
    /// A retry with the same key returns the fork the first request made,
    /// for as long as the daemon runs.
    pub client_fork_id: ClientForkId,
}
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct SessionForkResult {
    pub session: SessionId,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum SessionRenameChange {
    Set { title: SessionTitle },
    Clear,
    Reset,
}
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SessionRenameParams {
    pub session: SessionId,
    pub client_rename_id: ClientRenameId,
    pub change: SessionRenameChange,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
pub struct SessionRenameResult {
    pub client_rename_id: ClientRenameId,
    pub session: SessionMeta,
}
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SessionRenameRecord {
    pub client_rename_id: ClientRenameId,
    pub change: SessionRenameChange,
}
impl SessionRenameRecord {
    #[must_use]
    pub fn conflicts_with(&self, request: &SessionRenameParams) -> bool {
        self.client_rename_id == request.client_rename_id && self.change != request.change
    }
    #[must_use]
    pub fn matches(&self, request: &SessionRenameParams) -> bool {
        self.client_rename_id == request.client_rename_id && self.change == request.change
    }
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RunStartParams {
    pub session: SessionId,
    pub client_run_id: ClientRunId,
    pub selection: RunSelection,
    /// The user's input: text and file parts, each file an artifact of the
    /// session tree's store (`artifact.upload.*`).
    pub content: UserContent,
    // An explicit model/agent/preset choice may restore a previously skipped prefix.
    #[serde(default, skip_serializing_if = "is_false")]
    pub reset_fallback: bool,
}

const fn is_zero(count: &u32) -> bool {
    *count == 0
}

fn is_false(value: &bool) -> bool {
    !value
}
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct RunStartResult {
    pub run_id: RunId,
}
/// What steering a run's input into it did.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct RunSteerResult {
    pub accepted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handled_reason: Option<String>,
    /// The seq of the `user_input_admitted` event when accepted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_input_seq: Option<u64>,
}

pub const SESSION_SELECT_MODEL_METHOD: &str = "session.select_model";
/// Sets the session's model selection for every client.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SessionSelectModelParams {
    pub session: SessionId,
    pub selection: RunSelection,
}
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct SessionSelectModelResult {
    /// False when the session already had this selection.
    pub changed: bool,
}

pub const EVENT_UNSUBSCRIBE_METHOD: &str = "event.unsubscribe";
/// Ends this connection's live tail for a session.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct EventsUnsubscribeParams {
    pub session: SessionId,
}
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct EventsUnsubscribeResult {
    /// Whether this connection had a live tail for the session.
    pub unsubscribed: bool,
}

pub const SESSION_CHANGED_METHOD: &str = "session.changed";
pub const MCP_CHANGED_METHOD: &str = "mcp.changed";

/// A daemon-wide change to the session index, sent to every connection
/// whether or not it subscribed to the session. Clients keep a session list,
/// approval prompts, and permission modes current from it. A client reads it
/// open: a change it does not know is treated as `resync`.
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(tag = "change", rename_all = "snake_case")]
#[schemars(extend("x-open" = true))]
pub enum SessionsChangedNotification {
    /// A session was created, persisted, or reverted, or its status or
    /// title changed. Delegated sessions are included; `session.list` shows
    /// only roots.
    Upserted { session: Box<SessionMeta> },
    /// A delegated session was deleted with the revert that removed it.
    Removed { session_id: SessionId },
    /// An approval in `session_id` was requested, escalated, decided, or
    /// cancelled; `approval.list` for the root shows the result.
    ApprovalsChanged {
        root_session_id: SessionId,
        session_id: SessionId,
    },
    /// The tree's permission mode changed. It is runtime-only state, so
    /// this is the only way other clients learn of it.
    PermissionModeChanged {
        root_session_id: SessionId,
        mode: PermissionMode,
        changed_by: EventOrigin,
    },
    /// The daemon dropped changes this connection was too slow to take;
    /// refetch `session.list`, approvals, and permission modes.
    Resync,
}
crate::open_enum!(tagged SessionsChangedNotification, tag = "change", tags = [
    "approvals_changed",
    "permission_mode_changed",
    "removed",
    "resync",
    "upserted",
]);

/// MCP server configuration or status changed; refetch `mcp.server.list`.
#[derive(Clone, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct McpChangedNotification {
    /// Servers that failed to connect, or dropped and did not reconnect, in
    /// runtimes that sessions this connection subscribes to are attached
    /// to. Absent when the change carries no failure.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failures: Vec<McpServerFailure>,
}

/// An MCP server whose tools are unavailable to the sessions using it.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct McpServerFailure {
    /// The runtime hosting the server; `global` for top-level `[mcp]`.
    pub runtime_id: RuntimeId,
    /// The hosting instance's workspace, when its runtime has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    pub server: String,
    pub reason: String,
    /// The affected sessions among those this connection subscribes to.
    pub session_ids: Vec<SessionId>,
}

pub const SESSION_SUBMIT_INPUT_METHOD: &str = "session.submit_input";
pub const SESSION_RECALL_INPUT_METHOD: &str = "session.recall_input";

/// How `session.submit_input` delivers input to a session that is running.
/// An idle session starts a run either way.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InputDelivery {
    /// Admit into the running run's pending lane; the model sees it at the
    /// next tool or completion boundary.
    Steer,
    /// Wait for the running run to complete, then start a new run with it.
    Queue,
}
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SessionSubmitInputParams {
    pub session: SessionId,
    /// As in `run.start`.
    pub content: UserContent,
    pub mode: InputDelivery,
    /// The selection for a run this input starts, now or after the queue
    /// drains. Omitted means the session's current selection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection: Option<RunSelection>,
    /// The run idempotency key of a run this input starts. A queued input
    /// keeps it, and the run it later starts carries it.
    pub client_run_id: ClientRunId,
    /// As in `run.start`, for a run this input starts immediately.
    #[serde(default, skip_serializing_if = "is_false")]
    pub reset_fallback: bool,
}
/// What `session.submit_input` did. A client reads it open: an outcome it
/// does not know fails the call with
/// `cookie_agent_protocol_transport::ClientError::UnknownOutcome`.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
#[schemars(extend("x-open" = true))]
pub enum SessionSubmitInputResult {
    /// The session was idle; the input started this run.
    Started { run_id: RunId },
    /// Admitted into the running run's pending lane.
    Steered { run_id: RunId, user_input_seq: u64 },
    /// Queued behind the running run as the `user_input_queued` event at
    /// `queued_seq`.
    Queued { queued_seq: u64 },
    /// A plugin handled the input; nothing was submitted.
    Handled { reason: String },
}
crate::open_enum!(tagged SessionSubmitInputResult, tag = "outcome", tags = [
    "handled",
    "queued",
    "started",
    "steered",
]);
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SessionRecallInputParams {
    pub session: SessionId,
    /// The seq of the pending `user_input_admitted` or the queued
    /// `user_input_queued` event to take back.
    #[schemars(range(min = 1))]
    pub seq: u64,
}
/// What `session.recall_input` did. A client reads it open: an outcome it
/// does not know fails the call with
/// `cookie_agent_protocol_transport::ClientError::UnknownOutcome`.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
#[schemars(extend("x-open" = true))]
pub enum SessionRecallInputResult {
    /// The input was withdrawn; its content is returned for editing.
    Recalled { content: UserContent },
    /// The input is no longer pending or queued: the model already saw it,
    /// a run started with it, or it was voided.
    Gone,
}
crate::open_enum!(tagged SessionRecallInputResult, tag = "outcome", tags = [
    "gone",
    "recalled",
]);
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RunCancelParams {
    pub run_id: RunId,
}
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct RunCancelResult {
    pub cancelled: bool,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct EventsSubscribeParams {
    pub session: SessionId,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cursor: Option<u64>,
    /// Timestamp of the event at `cursor` as the caller received it. When the
    /// session's event there differs (a revert cut the log and reused the
    /// sequence), the result is `stale_cursor` instead of events.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor_timestamp: Option<jiff::Timestamp>,
    /// Most events to return. The server may end a page sooner to bound its
    /// size, but a page always holds at least one event while any remain.
    /// When more remain after them, the result sets `has_more` and registers
    /// no live tail; the client asks again from the last returned sequence.
    /// Only the final page subscribes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<std::num::NonZeroU32>,
    /// Which events the history holds (client protocol 1.59.0): every
    /// stored event, or the display view, which leaves out what no client
    /// shows and cuts long tool results. Live events are sent whole either
    /// way.
    #[serde(default, skip_serializing_if = "EventsView::is_full")]
    pub view: EventsView,
    /// `tail` (client protocol 1.59.0): answer with the newest events within
    /// `max_bytes`, a [`HistoryWindow`], and the live tail, instead of
    /// paging forward from `cursor`. It takes no `cursor`,
    /// `cursor_timestamp`, or `limit`. To read on from a cursor or else get
    /// the tail, send `cursor` and `max_bytes` without `from`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<EventsFrom>,
    /// The byte budget of a `tail` answer's events, measured before
    /// compression: [`HISTORY_WINDOW_DEFAULT_BYTES`] when absent, at most
    /// [`HISTORY_WINDOW_MAX_BYTES`].
    ///
    /// With `cursor` and no `from` (client protocol 4.8.0), the request
    /// reads on from the cursor or else gives the tail: the events after
    /// `cursor` when they fit this budget, as they do without it, and
    /// otherwise the same answer as `from: "tail"`, with its `window` and
    /// live tail. A `cursor` that no longer matches `cursor_timestamp` still
    /// answers `stale_cursor`. It takes no `limit`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<std::num::NonZeroU32>,
}

impl EventsSubscribeParams {
    /// A request for the events after `cursor`, in the full view, as every
    /// client before 1.59.0 sent it.
    #[must_use]
    pub const fn after(session_id: SessionId, cursor: Option<u64>) -> Self {
        Self {
            session: session_id,
            cursor,
            cursor_timestamp: None,
            limit: None,
            view: EventsView::Full,
            from: None,
            max_bytes: None,
        }
    }

    /// Why the request cannot be answered, if it cannot: `from` takes no
    /// cursor or limit, and a `max_bytes` that goes with a cursor (resume or
    /// tail, client protocol 4.8.0) takes no limit.
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.from.is_none()
            && self.cursor.is_some()
            && self.max_bytes.is_some()
            && self.limit.is_some()
        {
            return Err("`max_bytes` with `cursor` takes no `limit`");
        }
        if self.from.is_some()
            && (self.cursor.is_some() || self.cursor_timestamp.is_some() || self.limit.is_some())
        {
            return Err("`from` takes no `cursor`, `cursor_timestamp`, or `limit`");
        }
        Ok(())
    }
}

/// The client protocol version from which `event.subscribe` takes `cursor`
/// with `max_bytes` (resume or tail): a client sends it only to a daemon of
/// this version or later.
pub const RESUME_OR_TAIL_SINCE: crate::SemVer = crate::SemVer::new(4, 8, 0);

/// The budget of a history window when the request names none: enough for
/// the newest exchanges of a long session, small enough to arrive at once.
pub const HISTORY_WINDOW_DEFAULT_BYTES: u32 = 256 * 1024;
/// The largest budget a history window request may name.
pub const HISTORY_WINDOW_MAX_BYTES: u32 = 1024 * 1024;

/// The byte budget a history request asks for, bounded.
#[must_use]
pub fn history_window_bytes(max_bytes: Option<std::num::NonZeroU32>) -> usize {
    max_bytes.map_or(HISTORY_WINDOW_DEFAULT_BYTES, |bytes| {
        bytes.get().min(HISTORY_WINDOW_MAX_BYTES)
    }) as usize
}

/// Which of a session's events a history request returns (client protocol
/// 1.59.0; see [`crate::display_view`]).
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, Hash, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EventsView {
    /// Every stored event, whole.
    #[default]
    Full,
    /// What a transcript shows: bookkeeping left out, a superseded ACP
    /// command list or tool presentation dropped, tool results without
    /// their metadata, and a tool result over
    /// [`crate::display_view::CUT_ABOVE_BYTES`] cut to its first bytes.
    Display,
}

impl EventsView {
    #[must_use]
    pub const fn is_full(&self) -> bool {
        matches!(self, Self::Full)
    }
}

/// Where a subscription's history starts.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EventsFrom {
    /// The newest events, newest run first.
    Tail,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
pub struct EventsSubscribeResult {
    /// Shared with the log that holds them, so a page copies no event.
    pub events: Vec<std::sync::Arc<StoredEvent>>,
    /// This is one page of a limited request and more events follow it.
    #[serde(default, skip_serializing_if = "is_false")]
    pub has_more: bool,
    /// `cursor_timestamp` no longer matches the event at `cursor`: nothing is
    /// returned and no tail is registered. The caller replays from the start.
    #[serde(default, skip_serializing_if = "is_false")]
    pub stale_cursor: bool,
    /// The answer to `from: "tail"` (client protocol 1.59.0): what comes
    /// before its events.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<HistoryWindow>,
    /// The tool results among `events` the display view cut.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cut: Vec<CutOutput>,
    /// The display texts among `events` sent as ranges of their tool
    /// result's output (client protocol 1.64.0).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub spans: Vec<OutputSpan>,
    /// The answer registered the live tail (client protocol 1.64.0): the
    /// daemon owns the session, so live events follow. Absent from a page
    /// that is not the final one, from a snapshot of a session the daemon
    /// does not own, and from a daemon before 1.64.0.
    #[serde(default, skip_serializing_if = "is_false")]
    pub live: bool,
    /// How many events the asked `view` holds in all, on the first page
    /// (no `cursor`) of a `limit`ed request that has more (client protocol
    /// 1.76.0): a client reading the whole history counts its pages
    /// against it. Events that arrive while the pages are read add to the
    /// history but not to this count.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view_events: Option<u64>,
}

impl EventsSubscribeResult {
    /// The answer to a request whose `cursor_timestamp` no longer matches.
    #[must_use]
    pub fn stale() -> Self {
        Self {
            events: Vec::new(),
            has_more: false,
            stale_cursor: true,
            window: None,
            cut: Vec::new(),
            spans: Vec::new(),
            live: false,
            view_events: None,
        }
    }

    /// A page of `events`, with more to follow when `has_more`.
    #[must_use]
    pub fn page(events: Vec<std::sync::Arc<StoredEvent>>, has_more: bool) -> Self {
        Self {
            events,
            has_more,
            stale_cursor: false,
            window: None,
            cut: Vec::new(),
            spans: Vec::new(),
            live: false,
            view_events: None,
        }
    }
}

/// What precedes the events of a newest-first answer (client protocol
/// 1.59.0). A client folds `header` first, then the events, in sequence
/// order; it shows a way to load what `older_cursor` and `gap` leave out.
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
pub struct HistoryWindow {
    /// The events before the window that the session's current state
    /// depends on, in sequence order: the latest of each setting (agent,
    /// model, ACP options and commands, tools, goal, attachments, hold,
    /// queued inputs), so a client that folds them first ends where a full
    /// replay would. An `acp_session_updated` among them holds only those
    /// settings.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub header: Vec<std::sync::Arc<StoredEvent>>,
    /// The sequence just before the first event, which `event.page` takes
    /// as `before` + 1 to read older history; `null` when the events start
    /// at the beginning of the log.
    #[serde(deserialize_with = "crate::deserialize_required_option")]
    #[schemars(with = "crate::NullableSchema<u64>", required)]
    pub older_cursor: Option<u64>,
    /// Events left out inside the window: its newest run was larger than
    /// the budget, so the answer holds the run's start, the gap, and the
    /// run's newest events.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gap: Option<HistoryGap>,
}

/// Display events a newest-first answer left out between two it holds.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct HistoryGap {
    /// The last event before the gap.
    pub after_seq: u64,
    /// The first event after the gap; `event.page` with this `before`
    /// reads into it.
    pub before_seq: u64,
    /// How many display events between the two the answer left out. The
    /// answer still holds those the session's state depends on, such as an
    /// approval still waiting.
    pub skipped: u64,
}

/// A tool result the display view cut (client protocol 1.59.0): its
/// `output` is the first bytes of the stored one, its `display` fits the
/// same budget, and its `metadata` is `null`. `event.read` of `seq` returns
/// the whole event.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct CutOutput {
    /// The `tool_call_terminated` event's sequence.
    pub seq: u64,
    /// The whole result's length in bytes as JSON: what reading it costs.
    pub bytes: u64,
}

/// A display text a display-view answer sent as a range of its tool
/// result's `output` (client protocol 1.64.0, to a client of 1.64.0 or
/// newer): the text in the event is empty, and the client puts
/// `output[start..end]` in its place. In a `file_excerpt` the range holds
/// the block's `lines`, one per line, each after its line number and `": "`,
/// and the event's `lines` is empty. `event.read` returns the event whole.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct OutputSpan {
    /// The `tool_call_terminated` event's sequence.
    pub seq: u64,
    /// The block of the result's `display`, by index.
    pub block: u32,
    /// The segment of a `terminal` block, by index.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub segment: Option<u32>,
    /// The byte range of `output`.
    pub start: u64,
    pub end: u64,
}

/// Which header an `event.page` answer carries (client protocol 1.64.0).
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, Hash, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PageHeader {
    /// The whole header of the page's first event.
    #[default]
    Full,
    /// Only what the client lacks of it: the client holds the header of the
    /// window or page whose first event is `before`, and keeps those of its
    /// events before the page's `older_cursor` that the answer holds no
    /// event of the same sequence for.
    Delta,
    /// None: the client reads into a gap and keeps the header it holds.
    None,
}

impl PageHeader {
    #[must_use]
    pub fn is_full(&self) -> bool {
        *self == Self::Full
    }
}

pub const EVENT_PAGE_METHOD: &str = "event.page";
/// Older history of a session, newest first, without a live tail (client
/// protocol 1.59.0).
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct EventsPageParams {
    pub session: SessionId,
    /// The page holds events before this sequence.
    #[schemars(range(min = 1))]
    pub before: u64,
    #[serde(default, skip_serializing_if = "EventsView::is_full")]
    pub view: EventsView,
    /// As `event.subscribe`'s `max_bytes`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<std::num::NonZeroU32>,
    /// Which header the answer carries (client protocol 1.64.0).
    #[serde(default, skip_serializing_if = "PageHeader::is_full")]
    pub header: PageHeader,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
pub struct EventsPageResult {
    /// The newest events before `before` within the budget, in sequence
    /// order; at least one while any precede `before`. The page starts at a
    /// run or a model attempt when one fits.
    pub events: Vec<std::sync::Arc<StoredEvent>>,
    /// As [`HistoryWindow::header`], for the page's first event, or what
    /// the request's `header` asked for of it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub header: Vec<std::sync::Arc<StoredEvent>>,
    /// The sequence just before the page's first event; `null` at the start
    /// of the log.
    #[serde(deserialize_with = "crate::deserialize_required_option")]
    #[schemars(with = "crate::NullableSchema<u64>", required)]
    pub older_cursor: Option<u64>,
    /// The tool results among `events` the display view cut.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cut: Vec<CutOutput>,
    /// As [`EventsSubscribeResult::spans`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub spans: Vec<OutputSpan>,
}

pub const EVENT_READ_METHOD: &str = "event.read";
/// One stored event, whole (client protocol 1.59.0): what a client reads to
/// show a tool result the display view cut.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct EventReadParams {
    pub session: SessionId,
    #[schemars(range(min = 1))]
    pub seq: u64,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
pub struct EventReadResult {
    /// The event at `seq`; `null` when the log holds none there.
    #[serde(deserialize_with = "crate::deserialize_required_option")]
    #[schemars(with = "crate::NullableSchema<StoredEvent>", required)]
    pub event: Option<std::sync::Arc<StoredEvent>>,
}

#[derive(Clone, Debug, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalRespondParams {
    pub session: SessionId,
    pub approval_id: ApprovalId,
    #[schemars(range(min = 1))]
    pub request_revision: u64,
    pub operation_fingerprint: OperationFingerprint,
    pub client_response_id: ClientResponseId,
    pub decision: ApprovalUserDecision,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub feedback: Option<ApprovalFeedback>,
    /// The option of the request's `agent_options` the user chose (client
    /// protocol 1.68.0): its kind must agree with `decision`, approving
    /// with `approve_once` and rejecting with `reject`. Without it, an ACP
    /// agent gets its allow-once or reject-once option.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1, max = 1024))]
    pub agent_option: Option<String>,
    /// Save this allow rule as part of the approve-once decision. No effect
    /// on rejected, stale, or incompatible approvals.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_rule: Option<crate::PermissionRuleKey>,
}
impl ApprovalRespondParams {
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.request_revision == 0 {
            return Err("approval request revision must be positive");
        }
        if self.feedback.is_some() && self.decision != ApprovalUserDecision::Reject {
            return Err("approval feedback is allowed only with reject");
        }
        if self.agent_option.is_some()
            && !matches!(
                self.decision,
                ApprovalUserDecision::ApproveOnce | ApprovalUserDecision::Reject
            )
        {
            return Err("an agent option answers only with approve_once or reject");
        }
        if self
            .agent_option
            .as_ref()
            .is_some_and(|option| option.is_empty() || option.len() > 1024)
        {
            return Err("an agent option ID is 1 to 1024 bytes");
        }
        if self.session_rule.is_some()
            && (self.decision != ApprovalUserDecision::ApproveOnce || self.agent_option.is_some())
        {
            return Err("a session rule requires approve_once without an agent option");
        }
        Ok(())
    }
}
impl<'de> Deserialize<'de> for ApprovalRespondParams {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Wire {
            session: SessionId,
            approval_id: ApprovalId,
            request_revision: u64,
            operation_fingerprint: OperationFingerprint,
            client_response_id: ClientResponseId,
            decision: ApprovalUserDecision,
            feedback: Option<ApprovalFeedback>,
            #[serde(default)]
            agent_option: Option<String>,
            #[serde(default)]
            session_rule: Option<crate::PermissionRuleKey>,
        }
        let wire = Wire::deserialize(deserializer)?;
        let value = Self {
            session: wire.session,
            approval_id: wire.approval_id,
            request_revision: wire.request_revision,
            operation_fingerprint: wire.operation_fingerprint,
            client_response_id: wire.client_response_id,
            decision: wire.decision,
            feedback: wire.feedback,
            agent_option: wire.agent_option,
            session_rule: wire.session_rule,
        };
        value.validate().map_err(serde::de::Error::custom)?;
        Ok(value)
    }
}
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct ApprovalRespondResult {
    pub client_response_id: ClientResponseId,
    pub approval: ApprovalRecord,
}
/// Why the daemon refused an approval response; each is a registry code.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalRespondErrorCode {
    ApprovalNotFound,
    ApprovalNotPending,
    ApprovalRevisionConflict,
    DecisionNotAllowed,
    OperationFingerprintMismatch,
    OperationChanged,
    IdempotencyConflict,
}

impl ApprovalRespondErrorCode {
    /// The registry entry the daemon answers with.
    #[must_use]
    pub fn error_code(self) -> &'static crate::errors::ErrorCode {
        use crate::errors;
        match self {
            Self::ApprovalNotFound => &errors::APPROVAL_NOT_FOUND,
            Self::ApprovalNotPending => &errors::APPROVAL_NOT_PENDING,
            Self::ApprovalRevisionConflict => &errors::APPROVAL_REVISION_CONFLICT,
            Self::DecisionNotAllowed => &errors::DECISION_NOT_ALLOWED,
            Self::OperationFingerprintMismatch => &errors::OPERATION_FINGERPRINT_MISMATCH,
            Self::OperationChanged => &errors::OPERATION_CHANGED,
            Self::IdempotencyConflict => &errors::IDEMPOTENCY_CONFLICT,
        }
    }

    /// The code of an approval error the daemon sent, when it is one.
    #[must_use]
    pub fn from_error_code(code: &str) -> Option<Self> {
        [
            Self::ApprovalNotFound,
            Self::ApprovalNotPending,
            Self::ApprovalRevisionConflict,
            Self::DecisionNotAllowed,
            Self::OperationFingerprintMismatch,
            Self::OperationChanged,
            Self::IdempotencyConflict,
        ]
        .into_iter()
        .find(|candidate| candidate.error_code().code == code)
    }
}
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalListParams {
    pub session: SessionId,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<ApprovalStatus>,
}
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct ApprovalListResult {
    pub approvals: Vec<ApprovalRecord>,
    pub tree_grants: Vec<TreeApprovalGrant>,
}

/// A value this build does not know reads as `runtime`: a server the user file
/// does not define, which `mcp.server.*` cannot edit. `machine` (client
/// protocol 1.12.0) is a server the hosting runtime's own machine defines (a
/// dial-in runtime's `[runtimes.local.mcp]`), which the daemon does not read:
/// its `definition` is empty.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
#[schemars(extend("x-open" = true))]
pub enum McpConfigSource {
    UserFile,
    Machine,
    #[serde(other)]
    Runtime,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum McpConfigTarget {
    UserFile,
}

crate::open_enum! {
    #[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
    #[serde(rename_all = "snake_case")]
    pub enum McpServerState {
        Connected,
        Connecting,
        /// The connection dropped and is being re-established. The server's
        /// tools stay published; calls fail with `runtime_unavailable`.
        Reconnecting,
        Failed,
        NeedsAuth,
        Disabled,
        Disconnected,
        /// No session wants it: disconnected until one does (client
        /// protocol 1.85.0). Its tools are those of its last connection.
        Stopped,
    }
}

#[derive(Clone, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct McpOAuthSettingsDefinition {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_secret: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_metadata_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scopes: Option<Vec<String>>,
}

impl std::fmt::Debug for McpOAuthSettingsDefinition {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("McpOAuthSettingsDefinition")
            .field("client_id", &self.client_id)
            .field(
                "client_secret",
                &self.client_secret.as_ref().map(|_| "[REDACTED]"),
            )
            .field("client_metadata_url", &self.client_metadata_url)
            .field("scopes", &self.scopes)
            .finish()
    }
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(untagged)]
pub enum McpOAuthDefinition {
    Bool(bool),
    Settings(McpOAuthSettingsDefinition),
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct McpServerDefinition {
    #[serde(deserialize_with = "deserialize_required_option")]
    #[schemars(with = "crate::NullableSchema<String>", required)]
    pub command: Option<String>,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    #[serde(deserialize_with = "deserialize_required_option")]
    #[schemars(with = "crate::NullableSchema<String>", required)]
    pub cwd: Option<String>,
    #[serde(deserialize_with = "deserialize_required_option")]
    #[schemars(with = "crate::NullableSchema<String>", required)]
    pub url: Option<String>,
    pub headers: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth: Option<McpOAuthDefinition>,
    pub enabled: bool,
    #[serde(deserialize_with = "deserialize_required_option")]
    #[schemars(with = "crate::NullableSchema<u64>", required)]
    pub timeout_ms: Option<u64>,
    /// Patterns over the server's own tool names (`*`, `?`): only matching
    /// tools are published (client protocol 1.16.0). Absent publishes every
    /// tool; present, it may not be empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include_tools: Option<Vec<String>>,
    /// Patterns over the server's own tool names, applied after
    /// `include_tools`: matching tools are not published (client protocol
    /// 1.16.0).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude_tools: Vec<String>,
    /// How many copies a runtime other than `global` runs (client protocol
    /// 1.37.0): one per workspace when absent. `global`'s servers take
    /// none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<crate::runtime_protocol::McpServerScope>,
    /// On a model that loads deferred tools, every tool of the server is
    /// sent up front (client protocol 1.47.0).
    #[serde(default, skip_serializing_if = "is_false")]
    pub always_load: bool,
    /// Patterns over the server's own tool names (`*`, `?`): matching tools
    /// are sent up front (client protocol 1.47.0). No pattern may be empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub always_load_tools: Vec<String>,
    /// Whether the server's `initialize` instructions are its summary in
    /// deferred tool announcements (client protocol 1.47.0); absent reads
    /// as `true`.
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub instructions: bool,
}

const fn default_true() -> bool {
    true
}

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_true(value: &bool) -> bool {
    *value
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct McpServerInfo {
    /// The runtime hosting the server; `global` for top-level `[mcp]`
    /// servers, the only ones `mcp.server.*` mutations edit.
    pub runtime_id: RuntimeId,
    /// The hosting instance's canonical workspace, when its runtime has one;
    /// it tells instances of one runtime apart.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    pub name: String,
    /// Where a runtime other than `global` hosts the server (client protocol
    /// 1.13.0): `runtime`, one process the runtime shares across its
    /// workspaces, listed without a workspace; or `workspace`, one per
    /// instance, listed with the instance's workspace, and once without one
    /// (`disconnected`, "starts when a workspace opens") while no instance of
    /// a connected runtime hosts it. Absent for `global`'s servers and from
    /// runtimes that do not say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<crate::runtime_protocol::McpServerScope>,
    pub source: McpConfigSource,
    pub definition: McpServerDefinition,
    pub state: McpServerState,
    pub tool_count: u32,
    /// How many of the tools the server lists its `include_tools` and
    /// `exclude_tools` filtered out (client protocol 1.16.0); absent when
    /// none were, and from runtimes that do not say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filtered_tools: Option<u32>,
    /// Every tool the server lists, by its own name and in its order, each
    /// with whether its filters left it out (client protocol 1.36.0); empty
    /// while it has listed nothing, and from runtimes that do not say.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub server_tools: Vec<crate::runtime_protocol::McpServerTool>,
    #[serde(deserialize_with = "deserialize_required_option")]
    #[schemars(with = "crate::NullableSchema<String>", required)]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_in_progress: Option<bool>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct McpServerListParams {}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct McpServerListResult {
    pub servers: Vec<McpServerInfo>,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct McpServerAddParams {
    /// The runtime whose `[runtimes.<id>]` table holds the server (client
    /// protocol 1.37.0); `global`'s top-level `[mcp]` servers when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<RuntimeId>,
    pub name: String,
    pub definition: McpServerDefinition,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct McpServerEditParams {
    /// The runtime whose `[runtimes.<id>]` table holds the server (client
    /// protocol 1.37.0); `global`'s top-level `[mcp]` servers when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<RuntimeId>,
    pub name: String,
    pub definition: McpServerDefinition,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct McpServerNameParams {
    /// The runtime whose `[runtimes.<id>]` table holds the server (client
    /// protocol 1.37.0); `global`'s top-level `[mcp]` servers when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<RuntimeId>,
    pub name: String,
}

/// `mcp.server.rename` (client protocol 1.37.0): moves the server `name` to
/// `new_name` in one configuration edit.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct McpServerRenameParams {
    /// The runtime whose `[runtimes.<id>]` table holds the server (client
    /// protocol 1.37.0); `global`'s top-level `[mcp]` servers when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<RuntimeId>,
    pub name: String,
    pub new_name: String,
}

/// `mcp.server.reconnect`: reconnects one server now. A server hosted by a
/// runtime other than `global` is named with its runtime ID and the
/// instance's workspace, as `mcp.server.list` reports them.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct McpServerReconnectParams {
    pub name: String,
    /// The hosting runtime; `global` when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<RuntimeId>,
    /// The hosting instance's workspace, when its runtime has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct McpServerSetEnabledParams {
    /// The runtime whose `[runtimes.<id>]` table holds the server (client
    /// protocol 1.37.0); `global`'s top-level `[mcp]` servers when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<RuntimeId>,
    pub name: String,
    pub enabled: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct McpServerPersistParams {
    pub name: String,
    pub target: McpConfigTarget,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct McpServerMutationResult {
    #[serde(deserialize_with = "deserialize_required_option")]
    #[schemars(with = "crate::NullableSchema<McpServerInfo>", required)]
    pub server: Option<McpServerInfo>,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct McpAuthBeginParams {
    pub server: String,
    /// Where the browser lands after authorizing, which the client catches
    /// and hands to `mcp.auth.complete`: the client's own loopback callback,
    /// plain `http` to a loopback IP literal or `localhost`
    /// (`http://127.0.0.1:{port}/{path}`), or an `https` address, such as a
    /// web page's own with `?oauth=callback` (client protocol 1.11.0; before
    /// it, loopback IP literals with a port only). Any path and query; no
    /// user info or fragment.
    pub redirect_uri: String,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct McpAuthBeginResult {
    pub server: String,
    pub authorization_url: String,
}

/// The browser's redirect to the client's callback, carried back to the daemon
/// that holds the PKCE verifier. Only the single-use authorization code
/// crosses the connection; tokens stay in the daemon.
#[derive(Clone, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct McpAuthCompleteParams {
    pub server: String,
    pub callback_url: String,
}

impl std::fmt::Debug for McpAuthCompleteParams {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("McpAuthCompleteParams")
            .field("server", &self.server)
            .field("callback_url", &"<redacted>")
            .finish()
    }
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct McpAuthCompleteResult {
    pub server: String,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct McpAuthCancelParams {
    pub server: String,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct McpAuthCancelResult {
    pub server: String,
}

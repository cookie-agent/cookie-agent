use std::{borrow::Cow, fmt, str::FromStr};

use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WireStringError {
    Empty,
    TooLong { found: usize, maximum: usize },
    Invalid(&'static str),
}

impl fmt::Display for WireStringError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => formatter.write_str("value must not be empty"),
            Self::TooLong { found, maximum } => write!(
                formatter,
                "value is {found} bytes, exceeding the {maximum}-byte limit"
            ),
            Self::Invalid(requirement) => write!(formatter, "value {requirement}"),
        }
    }
}

impl std::error::Error for WireStringError {}

fn validate_bounded(value: &str, maximum: usize) -> Result<(), WireStringError> {
    if value.is_empty() {
        return Err(WireStringError::Empty);
    }
    if value.len() > maximum {
        return Err(WireStringError::TooLong {
            found: value.len(),
            maximum,
        });
    }
    Ok(())
}

fn validate_control_free(value: &str, maximum: usize) -> Result<(), WireStringError> {
    validate_bounded(value, maximum)?;
    if value.chars().any(char::is_control) {
        return Err(WireStringError::Invalid(
            "must not contain control characters",
        ));
    }
    Ok(())
}

macro_rules! string_wire_impl {
    ($name:ident, $max:expr, $pattern:literal, $description:literal, $validator:expr) => {
        impl $name {
            pub const MAX_BYTES: usize = $max;

            pub fn new(value: impl Into<String>) -> Result<Self, WireStringError> {
                let value = value.into();
                ($validator)(&value)?;
                Ok(Self(value))
            }

            #[must_use]
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                self.0.fmt(formatter)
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

            fn json_schema(_generator: &mut SchemaGenerator) -> Schema {
                json_schema!({
                    "type": "string",
                    "minLength": 1,
                    "maxLength": $max,
                    "pattern": $pattern,
                    "description": $description
                })
            }
        }
    };
}

macro_rules! bounded_control_free_type {
    ($name:ident, $max:expr, $description:literal) => {
        #[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
        pub struct $name(String);
        string_wire_impl!(
            $name,
            $max,
            "^[^\\p{Cc}\\p{Cf}]+$",
            $description,
            |value: &str| validate_control_free(value, $name::MAX_BYTES)
        );
    };
}

bounded_control_free_type!(ClientRunId, 256, "Bounded run idempotency key.");
bounded_control_free_type!(
    ProducerIdempotencyKey,
    256,
    "Sender-chosen idempotency key scoped to a session and stable producer owner."
);
bounded_control_free_type!(
    ClientResponseId,
    256,
    "Bounded approval response idempotency key."
);
bounded_control_free_type!(
    ClientConnectId,
    256,
    "Bounded provider connection idempotency key."
);
bounded_control_free_type!(
    ClientRequestId,
    256,
    "Bounded provider mutation idempotency key."
);
bounded_control_free_type!(
    ClientRenameId,
    256,
    "Bounded title mutation idempotency key."
);
bounded_control_free_type!(ClientForkId, 256, "Bounded fork idempotency key.");
bounded_control_free_type!(
    ModelCallId,
    512,
    "Bounded semantic model tool-call identity."
);
bounded_control_free_type!(ProviderItemId, 512, "Bounded provider item identity.");
bounded_control_free_type!(CwdIdentity, 4096, "Opaque canonical workspace identity.");
/// A cron job's ID (`docs/site/specs/cron.md` section 3): `cron_` and
/// eight lowercase ASCII letters and digits, assigned by the daemon. The
/// prefix names the kind (`docs/site/specs/tool-naming.md` section 6.1);
/// nothing accepts the bare eight characters (client protocol 2.0.0,
/// history format 5).
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct CronJobId(String);
string_wire_impl!(
    CronJobId,
    13,
    "^cron_[a-z0-9]{8}$",
    "A cron job's ID: `cron_` and eight lowercase ASCII letters and digits.",
    validate_cron_job_id
);

impl CronJobId {
    /// The ID's prefix.
    pub const PREFIX: &'static str = "cron_";

    /// The ID whose eight letters and digits are `suffix`.
    pub fn from_suffix(suffix: &str) -> Result<Self, WireStringError> {
        Self::new(format!("{}{suffix}", Self::PREFIX))
    }
}

fn validate_cron_job_id(value: &str) -> Result<(), WireStringError> {
    validate_prefixed_id(
        value,
        CronJobId::PREFIX,
        "must be `cron_` and eight lowercase ASCII letters and digits, such as `cron_k3v9q2xa`",
        "must be `cron_` and eight lowercase ASCII letters and digits: a bare eight-character ID takes the `cron_` prefix, such as `cron_k3v9q2xa`",
    )
}

/// Whether `value` is eight lowercase ASCII letters and digits: the part of
/// a cron job's or a webhook's ID after its prefix.
#[must_use]
pub fn is_bare_id_suffix(value: &str) -> bool {
    value.len() == 8
        && value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
}

fn validate_prefixed_id(
    value: &str,
    prefix: &str,
    requirement: &'static str,
    bare: &'static str,
) -> Result<(), WireStringError> {
    match value.strip_prefix(prefix) {
        Some(suffix) if is_bare_id_suffix(suffix) => Ok(()),
        _ if is_bare_id_suffix(value) => Err(WireStringError::Invalid(bare)),
        _ => Err(WireStringError::Invalid(requirement)),
    }
}

/// A webhook's ID (`docs/site/specs/webhooks.md` section 4): `wh_` and
/// eight lowercase ASCII letters and digits, assigned by the daemon. It
/// never changes; the URL token does. Nothing accepts the bare eight
/// characters (client protocol 2.0.0, history format 5).
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct WebhookId(String);
string_wire_impl!(
    WebhookId,
    11,
    "^wh_[a-z0-9]{8}$",
    "A webhook's ID: `wh_` and eight lowercase ASCII letters and digits.",
    validate_webhook_id
);

impl WebhookId {
    /// The ID's prefix.
    pub const PREFIX: &'static str = "wh_";

    /// The ID whose eight letters and digits are `suffix`.
    pub fn from_suffix(suffix: &str) -> Result<Self, WireStringError> {
        Self::new(format!("{}{suffix}", Self::PREFIX))
    }
}

fn validate_webhook_id(value: &str) -> Result<(), WireStringError> {
    validate_prefixed_id(
        value,
        WebhookId::PREFIX,
        "must be `wh_` and eight lowercase ASCII letters and digits, such as `wh_w7k2m9qa`",
        "must be `wh_` and eight lowercase ASCII letters and digits: a bare eight-character ID takes the `wh_` prefix, such as `wh_w7k2m9qa`",
    )
}

/// An asset's handle (`docs/site/specs/assets.md` section 3.1): `asset_`
/// and eight lowercase hexadecimal digits, assigned by the daemon. It is
/// what a model names an asset by; clients use the [`AssetId`].
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct AssetHandle(String);
string_wire_impl!(
    AssetHandle,
    14,
    "^asset_[0-9a-f]{8}$",
    "An asset's handle: `asset_` and eight lowercase hexadecimal digits.",
    validate_asset_handle
);

impl AssetHandle {
    /// The handle's prefix.
    pub const PREFIX: &'static str = "asset_";

    /// A random handle: the last eight digits of a UUIDv7, which are
    /// random, unlike its first digits, a timestamp that handles made close
    /// together would share.
    #[must_use]
    pub fn random() -> Self {
        let digits = Uuid::now_v7().simple().to_string();
        Self(format!("{}{}", Self::PREFIX, &digits[digits.len() - 8..]))
    }
}

fn validate_asset_handle(value: &str) -> Result<(), WireStringError> {
    match value.strip_prefix(AssetHandle::PREFIX) {
        Some(digits)
            if digits.len() == 8
                && digits
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)) =>
        {
            Ok(())
        }
        _ => Err(WireStringError::Invalid(
            "must be `asset_` and eight lowercase hexadecimal digits",
        )),
    }
}

/// A share link's ID (`docs/site/specs/share-links.md` section 3): 128
/// random bits as 22 base64url characters. It is the link's secret: its
/// URL is the capability.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct ShareId(String);
string_wire_impl!(
    ShareId,
    22,
    "^[A-Za-z0-9_-]{22}$",
    "A share link's ID: 22 base64url characters.",
    validate_share_id
);

impl ShareId {
    /// How many characters an ID has.
    pub const LEN: usize = 22;
}

fn validate_share_id(value: &str) -> Result<(), WireStringError> {
    if value.len() == ShareId::LEN
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
    {
        Ok(())
    } else {
        Err(WireStringError::Invalid("must be 22 base64url characters"))
    }
}

/// A producer's label, chosen by its sender at registration.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct ProducerName(String);
string_wire_impl!(
    ProducerName,
    64,
    "^[a-z0-9][a-z0-9_.-]{0,63}$",
    "A producer's label, chosen by its sender at registration.",
    validate_producer_name
);

impl ProducerName {
    /// The name a sender that names nothing registers under, and the name
    /// stored `plugin` owners decode with.
    pub const DEFAULT: &'static str = "default";

    /// [`Self::DEFAULT`].
    #[must_use]
    pub fn default_name() -> Self {
        Self(Self::DEFAULT.to_owned())
    }
}

fn validate_producer_name(value: &str) -> Result<(), WireStringError> {
    validate_bounded(value, ProducerName::MAX_BYTES)?;
    let mut characters = value.chars();
    let valid = characters
        .next()
        .is_some_and(|first| first.is_ascii_lowercase() || first.is_ascii_digit())
        && characters.all(|character| {
            character.is_ascii_lowercase()
                || character.is_ascii_digit()
                || matches!(character, '_' | '.' | '-')
        });
    if valid {
        Ok(())
    } else {
        Err(WireStringError::Invalid(
            "must start with a lowercase letter or digit and contain only lowercase letters, digits, `_`, `.`, and `-`",
        ))
    }
}

/// Who produces from outside the daemon, derived by the daemon from the
/// sender's connection: `plugin:<configured plugin name>` or
/// `runtime:<attachment name>`.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct ProducerSource(String);
string_wire_impl!(
    ProducerSource,
    512,
    "^[a-z]+:[^\\p{Cc}\\p{Cf}]+$",
    "Who produces from outside the daemon: `plugin:<name>` or `runtime:<attachment name>`.",
    validate_producer_source
);

impl ProducerSource {
    const PLUGIN: &'static str = "plugin:";
    const RUNTIME: &'static str = "runtime:";
    const CRON: &'static str = "cron:";
    const WEBHOOK: &'static str = "webhook:";

    /// The source of cron job `job`'s fires (`docs/site/specs/cron.md`
    /// section 9): the daemon's own, which no connection can claim, since
    /// a connection's source is always `plugin:` or `runtime:`.
    #[must_use]
    pub fn cron(job: &CronJobId) -> Self {
        Self(format!("{}{job}", Self::CRON))
    }

    /// The cron job ID, for a cron source.
    #[must_use]
    pub fn cron_job(&self) -> Option<&str> {
        self.0.strip_prefix(Self::CRON)
    }

    /// The source of webhook `webhook`'s events
    /// (`docs/site/specs/webhooks.md` section 7.2): the daemon's own, as a
    /// cron job's is (client protocol 1.96.0).
    #[must_use]
    pub fn webhook(webhook: &WebhookId) -> Self {
        Self(format!("{}{webhook}", Self::WEBHOOK))
    }

    /// The webhook ID, for a webhook source.
    #[must_use]
    pub fn webhook_id(&self) -> Option<&str> {
        self.0.strip_prefix(Self::WEBHOOK)
    }

    /// Whether the daemon itself produces from this source (a cron job or
    /// a webhook), which no connection can claim.
    #[must_use]
    pub fn is_daemon_owned(&self) -> bool {
        self.cron_job().is_some() || self.webhook_id().is_some()
    }

    /// The source of the configured plugin `plugin`.
    pub fn plugin(plugin: &str) -> Result<Self, WireStringError> {
        Self::new(format!("{}{plugin}", Self::PLUGIN))
    }

    /// The source of the runtime `runtime_id`.
    pub fn runtime(runtime_id: &str) -> Result<Self, WireStringError> {
        Self::new(format!("{}{runtime_id}", Self::RUNTIME))
    }

    /// The configured plugin name, for a plugin source.
    #[must_use]
    pub fn plugin_name(&self) -> Option<&str> {
        self.0.strip_prefix(Self::PLUGIN)
    }

    /// The runtime ID, for a runtime source.
    #[must_use]
    pub fn runtime_id(&self) -> Option<&str> {
        self.0.strip_prefix(Self::RUNTIME)
    }
}

fn validate_producer_source(value: &str) -> Result<(), WireStringError> {
    validate_control_free(value, ProducerSource::MAX_BYTES)?;
    match value.split_once(':') {
        Some((kind, rest))
            if !kind.is_empty()
                && kind.chars().all(|character| character.is_ascii_lowercase())
                && !rest.trim().is_empty() =>
        {
            Ok(())
        }
        _ => Err(WireStringError::Invalid(
            "must be `<kind>:<name>` with a lowercase kind and a non-blank name",
        )),
    }
}

/// Who a `diagnostic` event is about: `engine:<area>`, `plugin:<name>`, or
/// `runtime:<id>`.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct DiagnosticSource(String);
string_wire_impl!(
    DiagnosticSource,
    512,
    "^(engine|plugin|runtime):[^\\p{Cc}\\p{Cf}]+$",
    "Who a diagnostic is about: `engine:<area>`, `plugin:<name>`, or `runtime:<id>`.",
    validate_diagnostic_source
);

impl DiagnosticSource {
    const ENGINE: &'static str = "engine:";
    const PLUGIN: &'static str = "plugin:";
    const RUNTIME: &'static str = "runtime:";

    /// The engine's own `area`, such as `agent-md` or `auto-compact`.
    pub fn engine(area: &str) -> Result<Self, WireStringError> {
        Self::new(format!("{}{area}", Self::ENGINE))
    }

    /// The configured plugin `plugin`.
    pub fn plugin(plugin: &str) -> Result<Self, WireStringError> {
        Self::new(format!("{}{plugin}", Self::PLUGIN))
    }

    /// The runtime `runtime_id`.
    pub fn runtime(runtime_id: &str) -> Result<Self, WireStringError> {
        Self::new(format!("{}{runtime_id}", Self::RUNTIME))
    }

    /// The engine area, for an engine source.
    #[must_use]
    pub fn engine_area(&self) -> Option<&str> {
        self.0.strip_prefix(Self::ENGINE)
    }

    /// The configured plugin name, for a plugin source.
    #[must_use]
    pub fn plugin_name(&self) -> Option<&str> {
        self.0.strip_prefix(Self::PLUGIN)
    }

    /// The runtime ID, for a runtime source.
    #[must_use]
    pub fn runtime_id(&self) -> Option<&str> {
        self.0.strip_prefix(Self::RUNTIME)
    }
}

impl From<&ProducerSource> for DiagnosticSource {
    /// A producer source is a plugin or a runtime, which a diagnostic names
    /// the same way.
    fn from(source: &ProducerSource) -> Self {
        Self(source.as_str().to_owned())
    }
}

fn validate_diagnostic_source(value: &str) -> Result<(), WireStringError> {
    validate_control_free(value, DiagnosticSource::MAX_BYTES)?;
    match value.split_once(':') {
        Some(("engine" | "plugin" | "runtime", rest)) if !rest.trim().is_empty() => Ok(()),
        _ => Err(WireStringError::Invalid(
            "must be `engine:<area>`, `plugin:<name>`, or `runtime:<id>`",
        )),
    }
}

/// What a `diagnostic` event reports: a snake-case label such as
/// `interception_timeout` or `recovery_failed`. Readers show any label; the
/// set grows without a protocol change.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct DiagnosticKind(String);
string_wire_impl!(
    DiagnosticKind,
    64,
    "^[a-z][a-z0-9_]*$",
    "What a diagnostic reports, as a snake-case label.",
    |value: &str| validate_snake_label(value, DiagnosticKind::MAX_BYTES)
);

/// The `type` of a session event, such as `delegation_reserved`: a
/// snake-case label. It may name a type this build does not know.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct EventType(String);
string_wire_impl!(
    EventType,
    64,
    "^[a-z][a-z0-9_]*$",
    "The type of a session event, as a snake-case label.",
    |value: &str| validate_snake_label(value, EventType::MAX_BYTES)
);

/// The name of a hook a plugin intercepts, such as `tool_before_call`: a
/// snake-case label. A plugin may name a hook this build does not know; the
/// daemon skips it with a diagnostic.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct HookName(String);
string_wire_impl!(
    HookName,
    64,
    "^[a-z][a-z0-9_]*$",
    "The name of a hook, as a snake-case label.",
    |value: &str| validate_snake_label(value, HookName::MAX_BYTES)
);

/// Event types a plugin subscribes to: one type such as `run_finished`, a
/// prefix ending in `*` such as `tool_call_*`, or `*` alone for every type.
/// A pattern matches live-only events (deltas, tool progress) by their type
/// too.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct EventPattern(String);
string_wire_impl!(
    EventPattern,
    64,
    "^(\\*|[a-z][a-z0-9_]*\\*?)$",
    "Event types: a type, a prefix ending in `*`, or `*` for every type.",
    |value: &str| {
        validate_bounded(value, EventPattern::MAX_BYTES)?;
        match value.strip_suffix('*') {
            Some("") => Ok(()),
            Some(prefix) => validate_snake_label(prefix, EventPattern::MAX_BYTES),
            None => validate_snake_label(value, EventPattern::MAX_BYTES),
        }
    }
);

impl EventPattern {
    /// Whether the pattern selects events of type `tag`.
    #[must_use]
    pub fn matches(&self, tag: &str) -> bool {
        match self.0.strip_suffix('*') {
            Some(prefix) => tag.starts_with(prefix),
            None => tag == self.0,
        }
    }
}

fn validate_snake_label(value: &str, maximum: usize) -> Result<(), WireStringError> {
    validate_bounded(value, maximum)?;
    let mut bytes = value.bytes();
    if bytes.next().is_some_and(|byte| byte.is_ascii_lowercase())
        && bytes.all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
    {
        Ok(())
    } else {
        Err(WireStringError::Invalid(
            "must be a lowercase snake-case label",
        ))
    }
}

#[derive(Clone, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct SafeDisplayText(String);
string_wire_impl!(
    SafeDisplayText,
    1024,
    "^[^\\p{Cc}\\p{Cf}]+$",
    "Control-free bounded presentation text.",
    |value: &str| validate_control_free(value, SafeDisplayText::MAX_BYTES)
);
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct BoundedDisplayText(String);
string_wire_impl!(
    BoundedDisplayText,
    1024,
    "^[\\s\\S]+$",
    "Bounded presentation text; byte-capped only, clients sanitize control characters.",
    |value: &str| validate_bounded(value, BoundedDisplayText::MAX_BYTES)
);
bounded_control_free_type!(
    SafeErrorMessage,
    4096,
    "Control-free bounded safe error text."
);
bounded_control_free_type!(CatalogIdentifier, 1024, "Bounded catalog identity.");
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct DiagnosticText(String);
string_wire_impl!(
    DiagnosticText,
    4096,
    "^(?:[^\\p{Cc}\\p{Cf}]|\\n|\\t)+$",
    "Bounded diagnostic text permitting newlines and tabs.",
    |value: &str| {
        validate_bounded(value, DiagnosticText::MAX_BYTES)?;
        if value.chars().any(crate::diagnostics::is_terminal_control) {
            return Err(WireStringError::Invalid(
                "must not contain terminal controls",
            ));
        }
        Ok(())
    }
);

#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct CatalogText(String);
string_wire_impl!(
    CatalogText,
    16_384,
    "^\\S(?:.*\\S)?$",
    "Trimmed bounded catalog display text.",
    |value: &str| {
        validate_control_free(value, CatalogText::MAX_BYTES)?;
        if value.trim() != value {
            return Err(WireStringError::Invalid("must be trimmed and nonblank"));
        }
        Ok(())
    }
);

#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct CredentialFieldName(String);

string_wire_impl!(
    CredentialFieldName,
    1024,
    "^[A-Z0-9_]+$",
    "Strict provider credential field name.",
    |value: &str| {
        validate_bounded(value, CredentialFieldName::MAX_BYTES)?;
        if !value
            .bytes()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_')
        {
            return Err(WireStringError::Invalid(
                "must use only uppercase ASCII letters, digits, or '_'",
            ));
        }
        Ok(())
    }
);

#[derive(Clone, Deserialize, Serialize)]
#[serde(transparent)]
struct TransparentUuid(Uuid);

macro_rules! uuid_id {
    ($name:ident) => {
        #[derive(Clone, Copy, Debug, Eq, Hash, JsonSchema, Ord, PartialEq, PartialOrd)]
        #[schemars(transparent)]
        pub struct $name(pub Uuid);

        impl Serialize for $name {
            fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
            where
                S: serde::Serializer,
            {
                TransparentUuid(self.0).serialize(serializer)
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
            where
                D: serde::Deserializer<'de>,
            {
                TransparentUuid::deserialize(deserializer).map(|uuid| Self(uuid.0))
            }
        }

        impl $name {
            #[must_use]
            pub fn new_v7() -> Self {
                Self(Uuid::now_v7())
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                self.0.fmt(formatter)
            }
        }

        impl FromStr for $name {
            type Err = uuid::Error;
            fn from_str(value: &str) -> Result<Self, Self::Err> {
                value.parse().map(Self)
            }
        }
    };
}

uuid_id!(SessionId);
uuid_id!(RunId);
uuid_id!(AttemptId);
uuid_id!(ToolCallId);
uuid_id!(InvocationId);
uuid_id!(InternalAgentInvocationId);
uuid_id!(InternalAgentRunId);
uuid_id!(ApprovalId);
uuid_id!(TreeApprovalGrantId);
uuid_id!(DurableProviderReceiptId);
uuid_id!(GoalId);
uuid_id!(ProducerId);
uuid_id!(ProducerMessageId);
uuid_id!(ClientInstanceId);
uuid_id!(ElicitationId);
uuid_id!(AssetId);

#[derive(Clone, Eq, Hash, PartialEq)]
pub struct Sha256Digest(String);

impl Sha256Digest {
    pub const HEX_LENGTH: usize = 64;

    pub fn new(value: impl Into<String>) -> Result<Self, WireStringError> {
        let value = value.into();
        if value.len() != Self::HEX_LENGTH
            || !value
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return Err(WireStringError::Invalid(
                "must be exactly 64 lowercase hexadecimal characters",
            ));
        }
        Ok(Self(value))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    #[must_use]
    pub fn of_bytes(bytes: &[u8]) -> Self {
        Self(sha256_hex(bytes))
    }

    #[must_use]
    pub(crate) fn hash_domain_separated(domain: &[u8], bytes: &[u8]) -> Self {
        let mut input = Vec::with_capacity(domain.len() + 8 + bytes.len());
        input.extend_from_slice(domain);
        input.extend_from_slice(&(bytes.len() as u64).to_be_bytes());
        input.extend_from_slice(bytes);
        Self(sha256_hex(&input))
    }
}

impl fmt::Debug for Sha256Digest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}
impl fmt::Display for Sha256Digest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}
impl Serialize for Sha256Digest {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str(&self.0)
    }
}
impl<'de> Deserialize<'de> for Sha256Digest {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        Self::new(String::deserialize(deserializer)?).map_err(serde::de::Error::custom)
    }
}
impl JsonSchema for Sha256Digest {
    fn inline_schema() -> bool {
        true
    }
    fn schema_name() -> Cow<'static, str> {
        Cow::Borrowed("Sha256Digest")
    }
    fn json_schema(_generator: &mut SchemaGenerator) -> Schema {
        json_schema!({"type":"string","pattern":"^[0-9a-f]{64}$","minLength":64,"maxLength":64})
    }
}

fn sha256_hex(input: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(input);
    let mut output = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        write!(&mut output, "{byte:02x}").expect("writing to a string cannot fail");
    }
    output
}

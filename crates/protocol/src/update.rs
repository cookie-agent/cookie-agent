//! Updates on the running daemon's release channel (client protocol 5.3.0).

use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub const UPDATE_STATUS_METHOD: &str = "update.status";
pub const UPDATE_INSTALL_METHOD: &str = "update.install";
pub const UPDATE_CHANGED_METHOD: &str = "update.changed";

#[derive(Clone, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateStatusParams {}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateInstallParams {
    /// Must match the current offer. Never a channel or a user-selected release.
    pub tag: String,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct UpdateStatusResult {
    /// Last successful check. Absent when checks are off or none succeeded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offer: Option<UpdateOffer>,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct UpdateOffer {
    pub tag: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nightly_built_at: Option<Timestamp>,
    pub state: crate::Open<UpdateState>,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum UpdateState {
    Available,
    Installing,
    /// Installed on disk; the running daemon still needs a restart.
    Installed,
    Failed {
        reason: String,
    },
}

crate::open_enum!(tagged UpdateState, tag = "kind", {
    Available => "available", Installing => "installing", Installed => "installed", Failed => "failed",
});

#[derive(Clone, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct UpdateChangedNotification {}

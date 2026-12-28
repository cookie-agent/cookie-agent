//! `address.check` (client protocol 6.3.0): whether an address reaches this
//! daemon (`docs/site/specs/onboarding-address.md` section 2).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub const ADDRESS_CHECK_METHOD: &str = "address.check";

/// The path below an address where the daemon answers a check in progress,
/// before the check's challenge.
pub const ADDRESS_CHECK_PATH: &str = ".well-known/cookie-agent";

/// Asks the daemon to open `url` itself and see whether it answers there.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AddressCheckParams {
    /// An `http://` or `https://` URL with no credentials, query, or
    /// fragment, as `[server] page_url` takes it.
    #[schemars(length(min = 1, max = 2048))]
    pub url: String,
    /// The `address:port` `url` points at, as `[public] listen` takes it:
    /// the daemon serves the public paths there while the check runs, unless
    /// it already does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1, max = 128))]
    pub listen: Option<String>,
}

/// What an `address.check` found. A value this build does not know reads as
/// `unknown`.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
#[schemars(extend("x-open" = true))]
pub enum AddressCheckOutcome {
    /// This daemon answered.
    Reached,
    /// No HTTP answer within the check's time.
    NoAnswer,
    /// Something else answered.
    Other,
    /// `listen` could not be opened.
    CannotListen,
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct AddressCheckResult {
    pub outcome: AddressCheckOutcome,
    /// The HTTP status of what answered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
}

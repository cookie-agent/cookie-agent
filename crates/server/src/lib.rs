//! The cookie-agent client protocol 1.37 JSON-RPC service, transport-neutral.

mod config;
mod onboarding;
mod providers;
mod push;
mod rpc;
mod runtimes;
mod service;
mod store_id;
mod token;

pub use service::{
    DaemonListener, RunningServer, Server, ServerError, TlsConfig, load_tls, page_url,
};
pub use store_id::load_or_create as load_or_create_store_id;
pub use token::{READY_LINE_PREFIX, TokenError, generate_token, ready_line};

#[cfg(test)]
mod corpus_tests;
#[cfg(test)]
#[path = "../../../test-support/eventually.rs"]
mod eventually;
#[cfg(test)]
mod onboarding_tests;
#[cfg(test)]
mod tests;

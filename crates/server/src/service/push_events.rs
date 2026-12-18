//! The push events route (`docs/site/specs/offline-web-app.md` section 5):
//! `GET /push-events/<session>?expires=…&cursor=…&cursor_timestamp=…`, with
//! the ticket in the [`TICKET_HEADER`] header, answers what `event.subscribe`
//! would for one session, as JSON, to the service worker that a push woke.
//! The ticket in the push payload is the whole authority: an HMAC of the
//! daemon token, the session, and the expiry, computed as the page ticket and
//! the content keys are, so nothing is stored and rotating the token revokes
//! every ticket. It travels in a header, not the URL, so access logs on the
//! way (a proxy's, a tunnel's) do not keep it.
//!
//! The answer is the display view, read from the session's log alone: it
//! registers no live tail and takes no ownership. Every failure (an expired
//! or wrong ticket, another session's, an archived or deleted session)
//! answers the same 404. Any origin may read it, without credentials: the
//! worker's origin may differ from the daemon's, so the route also answers
//! the browser's preflight for the ticket header.

use axum::{
    extract::{Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use cookie_agent_protocol::{EventsSubscribeParams, EventsView, SessionId};
use jiff::Timestamp;

use super::{content_pages::percent_decode, websocket::WebSocketState};

pub(crate) const PREFIX: &str = "/push-events/";
/// What the ticket is derived for; a new derivation gets a new label.
const TICKET_LABEL: &[u8] = b"cookie-push-events/1";
/// The bytes of a ticket, before base64.
const TICKET_BYTES: usize = 16;
/// The request header that carries the ticket.
pub(crate) const TICKET_HEADER: &str = "cookie-push-ticket";
/// How long a ticket outlives its push's own lifetime: the push service
/// counts that from when it accepts the push, which delivery retries can
/// delay, and the worker's fetch takes time after the push arrives.
pub(crate) const TICKET_MARGIN_SECONDS: i64 = 10 * 60;

/// The ticket for `session` until `expires` (as the payload spells it), for
/// daemon token `token`: `HMAC-SHA256(token, label ‖ 0 ‖ session ‖ 0 ‖
/// expires)`, cut to [`TICKET_BYTES`], base64url.
pub(crate) fn ticket(token: &str, session: SessionId, expires: &str) -> String {
    use base64::Engine as _;
    let key = aws_lc_rs::hmac::Key::new(aws_lc_rs::hmac::HMAC_SHA256, token.as_bytes());
    let mut context = aws_lc_rs::hmac::Context::with_key(&key);
    context.update(TICKET_LABEL);
    context.update(&[0]);
    context.update(session.to_string().as_bytes());
    context.update(&[0]);
    context.update(expires.as_bytes());
    let tag = context.sign();
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&tag.as_ref()[..TICKET_BYTES])
}

/// A ticket for `session` that opens it for as long as a push kept for
/// `lifetime` seconds from `now` can arrive, plus [`TICKET_MARGIN_SECONDS`]:
/// the ticket and its expiry.
pub(crate) fn issue(
    token: &str,
    session: SessionId,
    now: Timestamp,
    lifetime: u64,
) -> (String, String) {
    let lifetime = i64::try_from(lifetime).unwrap_or(i64::MAX / 2);
    let expires = Timestamp::from_second(
        now.as_second()
            .saturating_add(lifetime)
            .saturating_add(TICKET_MARGIN_SECONDS),
    )
    .unwrap_or(now)
    .to_string();
    (ticket(token, session, &expires), expires)
}

/// Serves `/push-events/<session>`.
pub(super) async fn push_events(State(state): State<WebSocketState>, request: Request) -> Response {
    if request.method() == Method::OPTIONS {
        return preflight();
    }
    if request.method() != Method::GET {
        return gone();
    }
    let Some(session) = request
        .uri()
        .path()
        .strip_prefix(PREFIX)
        .and_then(|session| session.parse::<SessionId>().ok())
    else {
        return gone();
    };
    let query = request.uri().query();
    let given = request
        .headers()
        .get(TICKET_HEADER)
        .and_then(|value| value.to_str().ok());
    let (Some(given), Some(expires)) = (given, query_value(query, "expires")) else {
        return gone();
    };
    let expected = ticket(state.token.as_str(), session, &expires);
    let valid =
        aws_lc_rs::constant_time::verify_slices_are_equal(expected.as_bytes(), given.as_bytes())
            .is_ok();
    let current = expires
        .parse::<Timestamp>()
        .is_ok_and(|expires| expires > Timestamp::now());
    if !valid || !current {
        return gone();
    }
    let Some(server) = state.server.get() else {
        return gone();
    };
    let cursor = query_value(query, "cursor").and_then(|cursor| cursor.parse::<u64>().ok());
    let cursor_timestamp =
        query_value(query, "cursor_timestamp").and_then(|stamp| stamp.parse::<Timestamp>().ok());
    let mut params = EventsSubscribeParams::after(session, cursor);
    params.cursor_timestamp = cursor_timestamp;
    params.view = EventsView::Display;
    let Some(result) = server.snapshot_for_push(&params) else {
        return gone();
    };
    let Ok(body) = serde_json::to_vec(&result) else {
        return gone();
    };
    let mut headers = common_headers();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    (StatusCode::OK, headers, body).into_response()
}

/// The headers every answer carries.
fn common_headers() -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers
}

/// The answer to the browser's CORS preflight: a cross-origin `GET` with
/// the ticket header. It says nothing about the session or the ticket.
fn preflight() -> Response {
    let mut headers = common_headers();
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static("GET"),
    );
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_HEADERS,
        HeaderValue::from_static(TICKET_HEADER),
    );
    headers.insert(
        header::ACCESS_CONTROL_MAX_AGE,
        HeaderValue::from_static("86400"),
    );
    (StatusCode::NO_CONTENT, headers).into_response()
}

/// The one answer to every request that does not work.
fn gone() -> Response {
    (StatusCode::NOT_FOUND, common_headers()).into_response()
}

fn query_value(query: Option<&str>, name: &str) -> Option<String> {
    query?
        .split('&')
        .find_map(|pair| pair.strip_prefix(name)?.strip_prefix('='))
        .and_then(percent_decode)
}

#[cfg(test)]
mod tests;

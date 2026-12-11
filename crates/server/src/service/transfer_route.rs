//! Native-runtime file relays. No browser sessions, daemon-wide credentials,
//! redirect, or path selection on this route; the directional ticket is the
//! only credential, and travels in Authorization only.

use axum::{
    Router,
    body::Body,
    extract::{Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use cookie_agent_engine::transfer_relay::{RelayBroker, RelayError};
use cookie_agent_protocol::runtime_protocol::FS_HTTP_TRANSFER_PATH;
use futures_util::{StreamExt as _, stream};

use super::websocket::WebSocketState;

pub(super) fn routes() -> Router<WebSocketState> {
    Router::new().route(
        FS_HTTP_TRANSFER_PATH,
        // Axum GET normally also runs for HEAD, which would claim a ticket.
        get(download)
            .head(|| async { StatusCode::METHOD_NOT_ALLOWED })
            .put(upload),
    )
}

fn authorize<'a>(
    state: &'a WebSocketState,
    request: &'a Request,
) -> Result<(&'a RelayBroker, &'a str), StatusCode> {
    if request.uri().query().is_some() || request.headers().contains_key(header::ORIGIN) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let mut credentials = request.headers().get_all(header::AUTHORIZATION).iter();
    let bearer = credentials
        .next()
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split_once(' '))
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("Bearer"))
        .map(|(_, bearer)| bearer)
        .filter(|_| credentials.next().is_none())
        .ok_or(StatusCode::UNAUTHORIZED)?;
    let server = state
        .server
        .get()
        .filter(|_| !state.shared.shutdown.is_cancelled())
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    Ok((server.engine.transfer_relay(), bearer))
}

fn status(error: RelayError) -> StatusCode {
    match error {
        RelayError::Ticket => StatusCode::UNAUTHORIZED,
        RelayError::SizeMismatch => StatusCode::UNPROCESSABLE_ENTITY,
        RelayError::Unavailable
        | RelayError::TimedOut
        | RelayError::Disconnected
        | RelayError::Cancelled => StatusCode::SERVICE_UNAVAILABLE,
    }
}

fn headers() -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-store, no-transform"),
    );
    headers
}

async fn download(State(state): State<WebSocketState>, request: Request) -> Response {
    let result = authorize(&state, &request)
        .and_then(|(broker, ticket)| broker.attach_download(ticket).map_err(status));
    let mut headers = headers();
    let reader = match result {
        Ok(reader) => reader,
        Err(status) => return (status, headers).into_response(),
    };
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    headers.insert("x-accel-buffering", HeaderValue::from_static("no"));
    let chunks = stream::unfold(Some(reader), |reader| async move {
        let mut reader = reader?;
        match reader.next_chunk().await {
            Ok(Some(bytes)) => Some((Ok(bytes), Some(reader))),
            Ok(None) => None,
            Err(error) => Some((Err(error), None)),
        }
    });
    // No Content-Length: even once the last approved byte has been sent, a
    // clean HTTP EOF must wait for an exact EOF (no extra bytes) on PUT.
    (headers, Body::from_stream(chunks)).into_response()
}

async fn upload(State(state): State<WebSocketState>, request: Request) -> Response {
    (
        match receive_upload(&state, request).await {
            Ok(()) => StatusCode::NO_CONTENT,
            Err(status) => status,
        },
        headers(),
    )
        .into_response()
}

async fn receive_upload(state: &WebSocketState, request: Request) -> Result<(), StatusCode> {
    let (broker, ticket) = authorize(state, &request)?;
    let mut writer = broker.attach_upload(ticket).map_err(status)?;
    if let Some(length) = request.headers().get(header::CONTENT_LENGTH) {
        let length = length
            .to_str()
            .ok()
            .and_then(|length| length.parse().ok())
            .ok_or(StatusCode::BAD_REQUEST)?;
        writer.check_length(length).map_err(status)?;
    }
    let mut body = request.into_body().into_data_stream();
    loop {
        let next = tokio::select! {
            biased;
            error = writer.stopped() => return Err(status(error)),
            next = body.next() => next,
        };
        match next {
            Some(Ok(bytes)) => writer.forward(bytes).await.map_err(status)?,
            Some(Err(_)) => return Err(status(RelayError::Disconnected)),
            None => return writer.finish().map_err(status),
        }
    }
}

#[cfg(test)]
mod tests;

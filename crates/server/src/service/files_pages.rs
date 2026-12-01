//! The daemon's route of a machine's files (`docs/site/specs/file-browsing.md`
//! section 6.1): `/m/<runtime>/<expires>/<depth>/<key>/<path…>` serves a
//! file of a runtime, read live, with ranges. The key is an HMAC of the
//! daemon token, the runtime, the expiry, and the first `<depth>` segments
//! of the path: a file's URL reaches that file, a page's (`scope: folder`)
//! every file below its folder, until the expiry. Nothing is stored, and
//! every failure answers the same 404. Not served on the public port.

use axum::{
    body::{Body, Bytes},
    extract::{Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use cookie_agent_protocol::{FilesUrl, FilesUrlItem, FilesUrlScope, RuntimeId};

use super::{
    content_pages::{percent_decode, percent_encode, served_type},
    share_pages,
    websocket::WebSocketState,
};

pub(crate) const PREFIX: &str = "/m/";
/// What the key is derived for; a new derivation gets a new label.
const KEY_LABEL: &[u8] = b"cookie-browse/1";
/// The bytes of a key, before base64.
const KEY_BYTES: usize = 16;
/// How long a URL works after `files.urls` made it.
const LIFETIME: std::time::Duration = std::time::Duration::from_secs(12 * 60 * 60);

/// The key of the first `depth` segments of a path on `runtime`, until
/// `expires` (Unix seconds).
fn key(token: &str, runtime: &str, expires: i64, scope: &[String]) -> String {
    use base64::Engine as _;
    let key = aws_lc_rs::hmac::Key::new(aws_lc_rs::hmac::HMAC_SHA256, token.as_bytes());
    let mut context = aws_lc_rs::hmac::Context::with_key(&key);
    context.update(KEY_LABEL);
    context.update(&[0]);
    context.update(runtime.as_bytes());
    context.update(&[0]);
    context.update(expires.to_string().as_bytes());
    for segment in scope {
        context.update(&[0]);
        context.update(segment.as_bytes());
    }
    let tag = context.sign();
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&tag.as_ref()[..KEY_BYTES])
}

/// `path`'s segments, `~` expanded against `home`, `.` and `..` folded;
/// `None` unless it is absolute. A Windows drive (`C:`) is its first
/// segment.
fn segments(path: &str, home: Option<&str>) -> Option<Vec<String>> {
    let path = match path.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => format!("{}{rest}", home?),
        Some(_) => return None,
        None => path.to_owned(),
    };
    let path = path.replace('\\', "/");
    let drive = path
        .split('/')
        .next()
        .filter(|first| first.len() == 2 && first.ends_with(':'));
    if !path.starts_with('/') && drive.is_none() {
        return None;
    }
    let mut out: Vec<String> = Vec::new();
    for segment in path.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                if out.len() > usize::from(drive.is_some()) {
                    out.pop();
                }
            }
            other => out.push(other.to_owned()),
        }
    }
    Some(out)
}

/// The path the runtime reads, from its segments.
fn joined(segments: &[String]) -> String {
    let drive = segments
        .first()
        .is_some_and(|first| first.len() == 2 && first.ends_with(':'));
    if drive {
        segments.join("/")
    } else {
        format!("/{}", segments.join("/"))
    }
}

/// Which runtime's process a URL reads through: a runtime, and for one
/// that runs a process per session tree, the session whose tree it serves.
pub(crate) struct Reach {
    pub(crate) runtime: RuntimeId,
    pub(crate) session: Option<cookie_agent_protocol::SessionId>,
}

impl Reach {
    /// The URL's runtime segment: `runtime`, or `runtime~session`.
    fn segment(&self) -> String {
        match &self.session {
            Some(session) => format!("{}~{session}", self.runtime),
            None => self.runtime.to_string(),
        }
    }

    fn parse(segment: &str) -> Option<Self> {
        let (runtime, session) = match segment.split_once('~') {
            Some((runtime, session)) => (runtime, Some(session.parse().ok()?)),
            None => (segment, None),
        };
        Some(Self {
            runtime: RuntimeId::new(runtime).ok()?,
            session,
        })
    }
}

/// The URL of `item` through `reach`, whose runtime's home is `home`, made
/// with daemon token `token`; `None` for a path that is not absolute.
pub(crate) fn url(
    token: &str,
    reach: &Reach,
    home: Option<&str>,
    item: &FilesUrlItem,
) -> Option<FilesUrl> {
    let runtime = reach.segment();
    let segments = segments(&item.path, home)?;
    if segments.is_empty() {
        return None;
    }
    let home_segments = home.and_then(|home| self::segments(home, None));
    let folder_depth = segments.len() - 1;
    // A page in the home or at the root does not get its folder.
    let page_folder = item.scope == FilesUrlScope::Folder
        && folder_depth > 0
        && home_segments.as_deref() != Some(&segments[..folder_depth]);
    let depth = if page_folder {
        folder_depth
    } else {
        segments.len()
    };
    let expires_at = jiff::Timestamp::now()
        .checked_add(jiff::SignedDuration::try_from(LIFETIME).ok()?)
        .ok()?;
    let expires = expires_at.as_second();
    let key = key(token, &runtime, expires, &segments[..depth]);
    let encoded = |segments: &[String]| {
        segments
            .iter()
            .map(|segment| percent_encode(segment))
            .collect::<Vec<_>>()
            .join("/")
    };
    let prefix = format!("m/{runtime}/{expires}/{depth}/{key}");
    Some(FilesUrl {
        path: format!("{prefix}/{}", encoded(&segments)),
        base: page_folder.then(|| format!("{prefix}/{}/", encoded(&segments[..folder_depth]))),
        expires_at,
    })
}

/// What a path below `/m/` asks for.
#[derive(Debug, Eq, PartialEq)]
struct Wanted {
    runtime: String,
    expires: i64,
    depth: usize,
    key: String,
    segments: Vec<String>,
}

fn wanted(below: &str) -> Option<Wanted> {
    let mut parts = below.splitn(5, '/');
    let runtime = parts.next()?.to_owned();
    let expires = parts.next()?.parse().ok()?;
    let depth = parts.next()?.parse().ok()?;
    let key = parts.next()?.to_owned();
    let segments = parts
        .next()?
        .split('/')
        .map(percent_decode)
        .collect::<Option<Vec<_>>>()?;
    // Decoded segments name the path exactly: no empty, `.`, `..`, or
    // slash smuggled in an escape.
    if segments.iter().any(|segment| {
        segment.is_empty() || segment == "." || segment == ".." || segment.contains(['/', '\\'])
    }) {
        return None;
    }
    Some(Wanted {
        runtime,
        expires,
        depth,
        key,
        segments,
    })
}

/// Serves a path below `/m/`.
pub(crate) async fn files_pages(State(state): State<WebSocketState>, request: Request) -> Response {
    if let Some(rest) = request
        .uri()
        .path()
        .strip_prefix(PREFIX)
        .and_then(|path| path.strip_prefix("up/"))
    {
        let rest = rest.to_owned();
        return upload(state, request, &rest).await;
    }
    let method = request.method().clone();
    if method != Method::GET && method != Method::HEAD {
        return answer(StatusCode::METHOD_NOT_ALLOWED);
    }
    let Some(wanted) = request.uri().path().strip_prefix(PREFIX).and_then(wanted) else {
        return answer(StatusCode::NOT_FOUND);
    };
    if wanted.expires < jiff::Timestamp::now().as_second()
        || wanted.depth == 0
        || wanted.depth > wanted.segments.len()
    {
        return answer(StatusCode::NOT_FOUND);
    }
    let expected = key(
        state.token.as_str(),
        &wanted.runtime,
        wanted.expires,
        &wanted.segments[..wanted.depth],
    );
    if aws_lc_rs::constant_time::verify_slices_are_equal(expected.as_bytes(), wanted.key.as_bytes())
        .is_err()
    {
        return answer(StatusCode::NOT_FOUND);
    }
    let (Some(reach), Some(server)) = (Reach::parse(&wanted.runtime), state.server.get()) else {
        return answer(StatusCode::NOT_FOUND);
    };
    let download = request
        .uri()
        .query()
        .is_some_and(|query| query.split('&').any(|pair| pair == "download"));
    let headers = request.headers().clone();
    let path = joined(&wanted.segments);
    let ranged = headers.clone();
    let opened =
        server
            .engine
            .files_open(&reach.runtime, reach.session, &path, move |size| {
                match share_pages::wanted_part(&ranged, size) {
                    share_pages::Part::Whole => (0, None),
                    share_pages::Part::Range(start, end) => (start, Some(end - start + 1)),
                    share_pages::Part::Unsatisfiable => (0, Some(0)),
                }
            })
            .await;
    let Ok(mut stream) = opened else {
        return answer(StatusCode::NOT_FOUND);
    };
    let total = stream.size;
    let part = share_pages::wanted_part(&headers, total);
    let name = wanted.segments.last().cloned().unwrap_or_default();
    let media_type = stream.media_type.clone();
    let modified = stream.modified.clone();
    let body = if method == Method::HEAD {
        Body::empty()
    } else {
        let first = stream.take_first();
        let chunks =
            futures_util::stream::unfold((stream, first), |(mut stream, first)| async move {
                if let Some(first) = first {
                    return Some((
                        Ok::<Bytes, std::io::Error>(Bytes::from(first)),
                        (stream, None),
                    ));
                }
                match stream.next().await {
                    Ok(Some(data)) => Some((Ok(Bytes::from(data)), (stream, None))),
                    Ok(None) => None,
                    Err(error) => Some((
                        Err(std::io::Error::other(error.to_string())),
                        (stream, None),
                    )),
                }
            });
        Body::from_stream(chunks)
    };
    let mut response = share_pages::body_response_typed(
        &served_type(&media_type),
        &media_type,
        &name,
        download,
        part,
        total,
        body,
    );
    let headers = response.headers_mut();
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    if let Some(value) = modified
        .and_then(|modified| modified.parse::<jiff::Timestamp>().ok())
        .map(|time| time.strftime("%a, %d %b %Y %H:%M:%S GMT").to_string())
        .and_then(|text| HeaderValue::from_str(&text).ok())
    {
        headers.insert(header::LAST_MODIFIED, value);
    }
    response
}

/// An answer with no body.
fn answer(status: StatusCode) -> Response {
    let mut headers = HeaderMap::new();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    (status, headers).into_response()
}

/// What an upload URL's key is derived for.
const UPLOAD_LABEL: &[u8] = b"cookie-upload/1";

/// The key of item `item` of upload `op`.
fn upload_key(token: &str, op: &str, item: u32) -> String {
    use base64::Engine as _;
    let key = aws_lc_rs::hmac::Key::new(aws_lc_rs::hmac::HMAC_SHA256, token.as_bytes());
    let mut context = aws_lc_rs::hmac::Context::with_key(&key);
    context.update(UPLOAD_LABEL);
    context.update(&[0]);
    context.update(op.as_bytes());
    context.update(&[0]);
    context.update(item.to_string().as_bytes());
    let tag = context.sign();
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&tag.as_ref()[..KEY_BYTES])
}

/// Where item `item` of upload `op` is `PUT`, from the daemon's root.
pub(crate) fn upload_url(token: &str, op: &str, item: u32) -> String {
    format!("m/up/{op}/{item}/{}", upload_key(token, op, item))
}

/// `PUT /m/up/<op>/<item>/<key>`: an uploaded item's bytes, streamed to
/// its runtime as they arrive.
async fn upload(state: WebSocketState, request: Request, rest: &str) -> Response {
    if request.method() != Method::PUT {
        return answer(StatusCode::METHOD_NOT_ALLOWED);
    }
    let mut parts = rest.split('/');
    let (Some(op), Some(item), Some(given), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return answer(StatusCode::NOT_FOUND);
    };
    let Ok(item) = item.parse::<u32>() else {
        return answer(StatusCode::NOT_FOUND);
    };
    let expected = upload_key(state.token.as_str(), op, item);
    if aws_lc_rs::constant_time::verify_slices_are_equal(expected.as_bytes(), given.as_bytes())
        .is_err()
    {
        return answer(StatusCode::NOT_FOUND);
    }
    // This route changes files: only the page's own origin may send.
    let headers = request.headers();
    let host = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok());
    let origin_host = headers
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok())
        .and_then(|origin| origin.split_once("://").map(|(_, host)| host));
    if host.is_none() || origin_host != host {
        return answer(StatusCode::FORBIDDEN);
    }
    let Some(server) = state.server.get() else {
        return answer(StatusCode::NOT_FOUND);
    };
    let writer = match server.engine.files_upload_open(op, item).await {
        Ok(Some(writer)) => writer,
        Ok(None) => return answer(StatusCode::NO_CONTENT),
        Err(cookie_agent_engine::EngineError::Files(
            cookie_agent_engine::FilesError::Conflict { .. },
        )) => return answer(StatusCode::CONFLICT),
        Err(error) => return text_answer(StatusCode::UNPROCESSABLE_ENTITY, &error.to_string()),
    };
    let mut writer = writer;
    let mut body = request.into_body().into_data_stream();
    use futures_util::StreamExt as _;
    while let Some(chunk) = body.next().await {
        let chunk = match chunk {
            Ok(chunk) => chunk,
            // The page went away: dropping the writer removes what came.
            Err(_) => return answer(StatusCode::BAD_REQUEST),
        };
        if let Err(error) = writer.write(&chunk).await {
            return text_answer(StatusCode::UNPROCESSABLE_ENTITY, &error.to_string());
        }
    }
    match writer.finish().await {
        Ok(path) => text_answer(StatusCode::CREATED, &path),
        Err(error) => text_answer(StatusCode::UNPROCESSABLE_ENTITY, &error.to_string()),
    }
}

/// An answer with a short text.
fn text_answer(status: StatusCode, text: &str) -> Response {
    let mut headers = HeaderMap::new();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    (status, headers, text.to_owned()).into_response()
}

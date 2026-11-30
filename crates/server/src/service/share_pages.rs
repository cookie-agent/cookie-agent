//! Share links on the daemon's listeners (`docs/site/specs/share-links.md`
//! section 5): `/s/<id>` is a link's landing page, `/s/<id>/raw/<name>` its
//! asset's bytes inline, and `/s/<id>/download/<name>` the same as a
//! download. No token, ticket, or origin is checked: the ID is the only
//! key. Every failure answers the same 404 page, so nobody learns whether
//! a link ever existed.
//!
//! A conversation share's `/s/<id>` is the guest page
//! (`docs/site/specs/conversation-shares.md` section 6): the web client's own
//! page, whose files are at `/s/_app/`, in a sandbox that gives it an opaque
//! origin, so it cannot touch what the daemon's page keeps on this origin.

use axum::{
    body::Body,
    extract::{Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use cookie_agent_engine::{Engine, GuestLink, OpenedLink};
use cookie_agent_protocol::ShareId;

use super::{share_landing, websocket::WebSocketState};

const PREFIX: &str = "/s/";
/// The landing page's font, below [`PREFIX`]: no ID is this short.
pub(super) const FONT_PATH: &str = "_font/inter.woff2";
/// Where the web bundle keeps the font.
const BUNDLED_FONT: &str = "fonts/InterVariable.woff2";

/// The policy of shared HTML: the viewer's, whose `sandbox` gives the page
/// an opaque origin even when opened at the top level.
const HTML_POLICY: &str = cookie_agent_web_assets::VIEWER_POLICY;
/// The policy of shared SVG: sandboxed, and no scripts.
const SVG_POLICY: &str = "sandbox; default-src 'none'; style-src 'unsafe-inline'; \
     img-src data:; font-src data:; frame-ancestors 'self'";
/// The policy of every other inline type but PDF, which the browser's
/// viewer cannot show sandboxed.
const PLAIN_POLICY: &str = "sandbox; default-src 'none'; img-src 'self'; media-src 'self'; \
     style-src 'unsafe-inline'; frame-ancestors 'self'";
const PDF_POLICY: &str = "frame-ancestors 'self'";

/// The directory below `/s/` the guest page's files are in: no ID is this
/// short.
const APP_PREFIX: &str = "_app/";
/// The sandbox of the guest page. Links it opens are ordinary tabs.
const GUEST_SANDBOX: &str = "sandbox allow-scripts allow-forms allow-modals allow-downloads \
     allow-popups allow-popups-to-escape-sandbox";

/// What a path below `/s/` asks for.
#[derive(Debug, Eq, PartialEq)]
enum Wanted {
    Landing(ShareId),
    /// `/s/<id>/`: the landing page without its trailing slash.
    Slash(ShareId),
    Raw(ShareId),
    Download(ShareId),
    /// A guest's content, below `f/` (`docs/site/specs/folder-artifacts.md`
    /// section 6.5).
    Content(ShareId),
    /// A guest's web forward, below `p/` (`docs/site/specs/forwards.md`
    /// section 6.1).
    GuestForward(ShareId),
    /// Any other path of a link, which only a link to a web forward serves.
    Other(ShareId),
    Font,
    /// A file of the guest page.
    App(String),
    /// A guest's connection.
    Socket(ShareId),
}

fn wanted(path: &str) -> Option<Wanted> {
    let below = path.strip_prefix(PREFIX)?;
    if below == FONT_PATH {
        return Some(Wanted::Font);
    }
    if let Some(file) = below.strip_prefix(APP_PREFIX) {
        return Some(Wanted::App(file.to_owned()));
    }
    let (id, rest) = match below.find('/') {
        Some(slash) => (&below[..slash], &below[slash..]),
        None => (below, ""),
    };
    let id = ShareId::new(id).ok()?;
    match rest {
        "" => Some(Wanted::Landing(id)),
        "/" => Some(Wanted::Slash(id)),
        rest => {
            let (kind, _name) = match rest[1..].find('/') {
                Some(slash) => (&rest[1..=slash], &rest[slash + 2..]),
                None => (&rest[1..], ""),
            };
            match kind {
                "raw" => Some(Wanted::Raw(id)),
                "download" => Some(Wanted::Download(id)),
                "f" => Some(Wanted::Content(id)),
                "p" => Some(Wanted::GuestForward(id)),
                "ws" if rest == "/ws" => Some(Wanted::Socket(id)),
                _ => Some(Wanted::Other(id)),
            }
        }
    }
}

/// Serves a path below `/s/`.
pub(crate) async fn share_pages(State(state): State<WebSocketState>, request: Request) -> Response {
    let method = request.method().clone();
    // A web forward's app takes every method; everything else reads.
    let reads = method == Method::GET || method == Method::HEAD;
    let Some(wanted) = wanted(request.uri().path()) else {
        return gone();
    };
    if matches!(wanted, Wanted::Font | Wanted::App(_)) && !reads {
        return gone();
    }
    if wanted == Wanted::Font {
        return font();
    }
    if let Wanted::App(file) = &wanted {
        return app_file(file, request.headers());
    }
    if let Wanted::Socket(id) = wanted {
        return super::guest::guest_upgrade(state, id, request).await;
    }
    let Some(server) = state.server.get() else {
        return gone();
    };
    let engine = &server.engine;
    let id = match &wanted {
        Wanted::Landing(id)
        | Wanted::Slash(id)
        | Wanted::Raw(id)
        | Wanted::Download(id)
        | Wanted::Content(id)
        | Wanted::GuestForward(id)
        | Wanted::Other(id) => id.clone(),
        Wanted::Font | Wanted::App(_) | Wanted::Socket(_) => unreachable!("answered above"),
    };
    let open = match engine.open_share(id.clone()).await {
        Ok(Some(OpenedLink::Asset(open))) => *open,
        Ok(Some(OpenedLink::Forward(handle))) => {
            return forward_link(engine, &id, &handle, request).await;
        }
        Ok(Some(OpenedLink::Session(link))) if !reads => {
            return match wanted {
                Wanted::GuestForward(_) => {
                    let below = after(&request, &id, "p").to_owned();
                    let outside = share_outside(engine, &request);
                    let base = format!("{}/s/{id}/p", outside_root(&outside));
                    super::forward_pages::serve(
                        engine,
                        &below,
                        &base,
                        &outside,
                        Some(link.session),
                        request,
                    )
                    .await
                }
                _ => gone(),
            };
        }
        _ if !reads => return gone(),
        Ok(Some(OpenedLink::Session(link))) => {
            return match wanted {
                Wanted::Slash(id) => redirect(&format!("../{id}")),
                Wanted::Landing(_) => guest_page(engine, &link),
                Wanted::GuestForward(_) => {
                    let below = after(&request, &id, "p").to_owned();
                    let outside = share_outside(engine, &request);
                    let base = format!("{}/s/{id}/p", outside_root(&outside));
                    super::forward_pages::serve(
                        engine,
                        &below,
                        &base,
                        &outside,
                        Some(link.session),
                        request,
                    )
                    .await
                }
                Wanted::Content(_) => {
                    let below = after(&request, &id, "f").to_owned();
                    guest_content(
                        engine,
                        &link,
                        request.uri().query(),
                        request.headers(),
                        &below,
                    )
                    .await
                }
                _ => gone(),
            };
        }
        _ => return gone(),
    };
    // A folder's files are below `raw/`, and its zip is its download.
    if let Some(folder) = open.asset.folder.clone()
        && matches!(wanted, Wanted::Raw(_) | Wanted::Download(_))
    {
        let download = matches!(wanted, Wanted::Download(_));
        let rest = if download {
            String::new()
        } else {
            match super::content_pages::decoded(after(&request, &id, "raw")) {
                Some(rest) if !rest.is_empty() => rest,
                Some(_) => folder.main.clone(),
                None => return gone(),
            }
        };
        let store = cookie_agent_engine::ContentStore::Assets(open.asset.store.clone());
        let wanted = super::content_pages::Wanted {
            store: store.label(),
            sha256: open.asset.sha256.clone(),
            key: String::new(),
            zip: download,
            rest,
        };
        let name = open.share.title.replace(['/', '\\'], "_");
        return super::content_pages::serve(
            engine,
            store,
            &wanted,
            false,
            Some(name),
            request.headers(),
            true,
        )
        .await;
    }
    match wanted {
        Wanted::Slash(id) => redirect(&format!("../{id}")),
        Wanted::Landing(_) => {
            let kind = share_landing::Kind::of(&open.asset.media_type);
            let content = if kind.reads_content() {
                match engine.read_shared_asset(&open.asset).await {
                    Ok(Some(bytes)) => Some(bytes),
                    _ => return gone(),
                }
            } else {
                None
            };
            if method == Method::GET {
                engine.count_share_view(&id);
            }
            let manifest = match open.asset.folder {
                Some(_) => match engine
                    .content_entry(
                        cookie_agent_engine::ContentStore::Assets(open.asset.store.clone()),
                        open.asset.sha256.clone(),
                    )
                    .await
                {
                    Ok(Some(cookie_agent_engine::ContentEntry::Folder(manifest))) => Some(manifest),
                    _ => return gone(),
                },
                None => None,
            };
            let page = share_landing::page_of(
                &open,
                kind,
                content.as_deref(),
                manifest.as_ref(),
                jiff::Timestamp::now(),
            );
            let mut headers = common_headers();
            headers.insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/html; charset=utf-8"),
            );
            headers.insert(
                header::CONTENT_SECURITY_POLICY,
                HeaderValue::from_static(share_landing::POLICY),
            );
            (StatusCode::OK, headers, page).into_response()
        }
        Wanted::Raw(_) | Wanted::Download(_) => {
            let total = open.asset.byte_length;
            let part = wanted_part(request.headers(), total);
            let (offset, length) = part.extent(total);
            let Ok(Some(bytes)) = engine
                .read_shared_asset_part(&open.asset, offset, length)
                .await
            else {
                return gone();
            };
            let download = matches!(wanted, Wanted::Download(_))
                || !share_landing::Kind::of(&open.asset.media_type).inline();
            bytes_response(
                &open.asset.media_type,
                &share_landing::file_name(&open.asset),
                download,
                part,
                total,
                bytes,
            )
        }
        Wanted::Content(_) | Wanted::GuestForward(_) | Wanted::Other(_) => gone(),
        Wanted::Font | Wanted::App(_) | Wanted::Socket(_) => unreachable!("answered above"),
    }
}

/// Where a share's pages are from the outside: the share base, else the
/// request's own address.
fn share_outside(engine: &Engine, request: &Request) -> super::plugin_pages::Outside {
    super::plugin_pages::Outside::of(engine.share_base().as_deref(), request.headers(), false)
}

/// The path the outside's root is at, `""` or `/<root>`.
fn outside_root(outside: &super::plugin_pages::Outside) -> String {
    if outside.root.is_empty() {
        String::new()
    } else {
        format!("/{}", outside.root.trim_start_matches('/'))
    }
}

/// A link to a web forward: its app at the link's root,
/// `/s/<id>/<path>`, for anyone with the link while it and the forward
/// live.
async fn forward_link(engine: &Engine, id: &ShareId, handle: &str, request: Request) -> Response {
    let Some(forward) = engine.web_forward(handle) else {
        return gone();
    };
    let path = request.uri().path().to_owned();
    let rest = path
        .strip_prefix(PREFIX)
        .and_then(|below| below.strip_prefix(id.as_str()))
        .unwrap_or_default()
        .to_owned();
    if rest.is_empty() {
        return redirect(&format!("{id}/"));
    }
    if rest == "/" && request.method() == Method::GET {
        engine.count_share_view(id);
    }
    let outside = share_outside(engine, &request);
    let prefix = format!("{}/s/{id}", outside_root(&outside));
    super::forward_pages::serve_at(engine, &forward, &rest, &prefix, &outside, request).await
}

/// The path after `/s/<id>/<kind>/` of `request`, as it was sent.
fn after<'a>(request: &'a Request, id: &ShareId, kind: &str) -> &'a str {
    let prefix = format!("{PREFIX}{id}/{kind}/");
    request
        .uri()
        .path()
        .strip_prefix(prefix.as_str())
        .unwrap_or_default()
}

/// A guest's content: a file or a folder of the shared session's tree, or
/// of an asset store its transcript can show (`docs/site/specs/
/// folder-artifacts.md` section 6.5). The share is the key, so it ends with
/// the share.
async fn guest_content(
    engine: &Engine,
    link: &cookie_agent_engine::GuestLink,
    query: Option<&str>,
    headers: &HeaderMap,
    below: &str,
) -> Response {
    use cookie_agent_engine::ContentStore;
    use cookie_agent_protocol::AssetStore;
    let Some(wanted) = super::content_pages::wanted_shared(below) else {
        return gone();
    };
    let Some(store) = ContentStore::parse(&wanted.store) else {
        return gone();
    };
    let shows = match &store {
        ContentStore::Artifacts(root) => *root == link.session,
        ContentStore::Assets(AssetStore::Session { session }) => *session == link.session,
        // Named only by content nobody can guess, as `asset.read` names
        // them by IDs nobody can guess.
        ContentStore::Assets(AssetStore::Project { .. } | AssetStore::Shared) => true,
    };
    if !shows {
        return gone();
    }
    let download = query.is_some_and(|query| query.split('&').any(|pair| pair == "download"));
    let name = query.and_then(|query| {
        query
            .split('&')
            .find_map(|pair| pair.strip_prefix("name="))
            .and_then(super::content_pages::decoded)
    });
    super::content_pages::serve(engine, store, &wanted, download, name, headers, true).await
}

/// A file of the guest page. Its page has an opaque origin, so every file it
/// loads is another origin's and answers to any.
fn app_file(file: &str, headers: &HeaderMap) -> Response {
    let policy = guest_file_policy(file);
    // `index.html` is the page itself, which is only served in its sandbox.
    let served = (file != "index.html")
        .then(|| super::page::file(file, headers, &policy))
        .flatten();
    let Some(mut response) = served else {
        return gone();
    };
    response.headers_mut().insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    response
}

/// The policy a file of the guest page is served with: the page's, or a
/// viewer's own (`viewer.html` for HTML assets, `pdf-viewer.html` for
/// PDFs) without its `frame-ancestors`. The guest page frames the viewers,
/// and its origin is opaque, which no source in `frame-ancestors` matches,
/// `*` included: with one, every page and PDF a guest opens is refused. A
/// viewer is sandboxed and holds nothing until its page hands it over.
fn guest_file_policy(file: &str) -> String {
    let policy = cookie_agent_web_assets::policy_of(file);
    if file != cookie_agent_web_assets::VIEWER_PATH
        && file != cookie_agent_web_assets::PDF_VIEWER_PATH
    {
        return policy.to_owned();
    }
    policy
        .split(';')
        .map(str::trim)
        .filter(|directive| !directive.starts_with("frame-ancestors"))
        .collect::<Vec<_>>()
        .join("; ")
}

/// The guest page: the web client's page, reading its files from
/// [`APP_PREFIX`], in its sandbox. The first thing a link preview sees of it
/// is the session's title.
fn guest_page(engine: &Engine, link: &GuestLink) -> Response {
    let Some(index) = cookie_agent_web_assets::get("index.html") else {
        return gone();
    };
    let title = engine
        .session_meta(link.session)
        .ok()
        .and_then(|meta| meta.title)
        .map_or_else(
            || "A shared conversation".to_owned(),
            |title| title.as_str().to_owned(),
        );
    let page = guest_page_html(&String::from_utf8_lossy(index.bytes), &title);
    let mut headers = common_headers();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    if let Ok(policy) = HeaderValue::from_str(&guest_policy()) {
        headers.insert(header::CONTENT_SECURITY_POLICY, policy);
    }
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    (StatusCode::OK, headers, page).into_response()
}

/// The page's own policy with the sandbox, and a `<base>` for its files.
fn guest_policy() -> String {
    let policy = cookie_agent_web_assets::content_security_policy()
        .replace("base-uri 'none'", "base-uri 'self'");
    format!("{GUEST_SANDBOX}; {policy}")
}

/// `index` as the guest page: its relative URLs read below [`APP_PREFIX`],
/// its stylesheet loads across origins as its integrity check needs, and it
/// carries `title` for link previews.
fn guest_page_html(index: &str, title: &str) -> String {
    let title = share_landing::escape(title);
    let head = format!(
        "<head><base href=\"{APP_PREFIX}\" />\
         <meta property=\"og:title\" content=\"{title}\" />\
         <meta property=\"og:type\" content=\"website\" />\
         <meta property=\"og:description\" content=\"A conversation shared from cookie agent\" />"
    );
    index
        .replacen("<head>", &head, 1)
        .replace(
            "<link rel=\"stylesheet\"",
            "<link crossorigin=\"anonymous\" rel=\"stylesheet\"",
        )
        .replacen(
            "<title>Cookie Agent</title>",
            &format!("<title>{title}</title>"),
            1,
        )
}

/// Serves only `/s/…`; anything else on the share-only listener is 404.
pub(crate) async fn not_shared() -> Response {
    StatusCode::NOT_FOUND.into_response()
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
        header::HeaderName::from_static("x-robots-tag"),
        HeaderValue::from_static("noindex, nofollow"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers
}

/// The one answer to every link that does not work. Any page may read it: a
/// guest page, whose origin is opaque, asks after its own link.
fn gone() -> Response {
    let mut headers = common_headers();
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(share_landing::POLICY),
    );
    (StatusCode::NOT_FOUND, headers, share_landing::GONE_PAGE).into_response()
}

fn redirect(location: &str) -> Response {
    let mut headers = common_headers();
    match HeaderValue::from_str(location) {
        Ok(location) => {
            headers.insert(header::LOCATION, location);
            (StatusCode::PERMANENT_REDIRECT, headers).into_response()
        }
        Err(_) => gone(),
    }
}

fn font() -> Response {
    let Some(font) = cookie_agent_web_assets::get(BUNDLED_FONT) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("font/woff2"));
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=86400"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    (StatusCode::OK, headers, font.bytes).into_response()
}

/// The policy a shared asset's bytes are served with inline.
fn inline_policy(media_type: &str) -> &'static str {
    match media_type {
        "text/html" => HTML_POLICY,
        "image/svg+xml" => SVG_POLICY,
        "application/pdf" => PDF_POLICY,
        _ => PLAIN_POLICY,
    }
}

/// The `Content-Type` a shared asset's bytes are served with: text as
/// UTF-8 plain text, so a browser never runs what it is not meant to.
fn served_type(media_type: &str) -> String {
    match media_type {
        "text/html" => "text/html; charset=utf-8".to_owned(),
        "image/svg+xml" => media_type.to_owned(),
        _ if share_landing::Kind::of(media_type) == share_landing::Kind::Text
            || share_landing::Kind::of(media_type) == share_landing::Kind::Markdown =>
        {
            "text/plain; charset=utf-8".to_owned()
        }
        _ => media_type.to_owned(),
    }
}

/// `Content-Disposition` for `name`, with an ASCII fallback and the UTF-8
/// name (RFC 6266).
pub(super) fn disposition(kind: &str, name: &str) -> String {
    let ascii = name
        .chars()
        .map(|character| {
            if character.is_ascii_graphic() && character != '"' && character != '\\' {
                character
            } else if character == ' ' {
                ' '
            } else {
                '_'
            }
        })
        .collect::<String>();
    format!(
        "{kind}; filename=\"{ascii}\"; filename*=UTF-8''{}",
        share_landing::percent_encode(name)
    )
}

fn bytes_response(
    media_type: &str,
    name: &str,
    download: bool,
    part: Part,
    total: u64,
    bytes: Vec<u8>,
) -> Response {
    bytes_response_typed(
        &served_type(media_type),
        media_type,
        name,
        download,
        part,
        total,
        bytes,
    )
}

/// [`bytes_response`] served as `content_type` when inline, its policy
/// chosen by `media_type`.
pub(super) fn bytes_response_typed(
    content_type: &str,
    media_type: &str,
    name: &str,
    download: bool,
    part: Part,
    total: u64,
    bytes: Vec<u8>,
) -> Response {
    body_response_typed(
        content_type,
        media_type,
        name,
        download,
        part,
        total,
        Body::from(bytes),
    )
}

/// [`bytes_response_typed`] with a body that may still be arriving, such
/// as a file streamed from a runtime.
pub(super) fn body_response_typed(
    content_type: &str,
    media_type: &str,
    name: &str,
    download: bool,
    part: Part,
    total: u64,
    body: Body,
) -> Response {
    let mut headers = common_headers();
    let content_type = if download {
        "application/octet-stream".to_owned()
    } else {
        content_type.to_owned()
    };
    if let Ok(value) = HeaderValue::from_str(&content_type) {
        headers.insert(header::CONTENT_TYPE, value);
    }
    if let Ok(value) = HeaderValue::from_str(&disposition(
        if download { "attachment" } else { "inline" },
        name,
    )) {
        headers.insert(header::CONTENT_DISPOSITION, value);
    }
    if !download {
        headers.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static(inline_policy(media_type)),
        );
    }
    headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    match part {
        Part::Whole => (StatusCode::OK, headers, body).into_response(),
        Part::Range(start, end) => {
            if let Ok(value) = HeaderValue::from_str(&format!("bytes {start}-{end}/{total}")) {
                headers.insert(header::CONTENT_RANGE, value);
            }
            (StatusCode::PARTIAL_CONTENT, headers, body).into_response()
        }
        Part::Unsatisfiable => {
            if let Ok(value) = HeaderValue::from_str(&format!("bytes */{total}")) {
                headers.insert(header::CONTENT_RANGE, value);
            }
            (StatusCode::RANGE_NOT_SATISFIABLE, headers).into_response()
        }
    }
}

/// The most bytes one range answer reads. A player asks for `bytes=0-` and
/// seeks away; it asks again from where the answer ended, as `Content-Range`
/// tells it.
const MAX_RANGE_BYTES: u64 = 8 * 1024 * 1024;

/// What of an asset a request wants.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Part {
    Whole,
    /// Inclusive of both ends.
    Range(u64, u64),
    Unsatisfiable,
}

impl Part {
    /// Where to read this part of `total` bytes, and how much.
    pub(super) fn extent(self, total: u64) -> (u64, u64) {
        match self {
            Self::Whole => (0, total),
            Self::Range(start, end) => (start, end - start + 1),
            Self::Unsatisfiable => (0, 0),
        }
    }
}

pub(super) fn wanted_part(request: &HeaderMap, total: u64) -> Part {
    request
        .get(header::RANGE)
        .and_then(|value| value.to_str().ok())
        .map_or(Part::Whole, |value| match byte_range(value, total) {
            Some((start, end)) => {
                Part::Range(start, end.min(start.saturating_add(MAX_RANGE_BYTES - 1)))
            }
            None => Part::Unsatisfiable,
        })
}

/// The one range `bytes=a-b`, `bytes=a-`, or `bytes=-n` asks for of
/// `total` bytes, inclusive; `None` when it cannot be satisfied. Several
/// ranges are answered with the first.
fn byte_range(value: &str, total: u64) -> Option<(u64, u64)> {
    let spec = value.trim().strip_prefix("bytes=")?;
    let first = spec.split(',').next()?.trim();
    let (start, end) = first.split_once('-')?;
    if total == 0 {
        return None;
    }
    let last = total - 1;
    let (start, end) = match (start.trim(), end.trim()) {
        ("", suffix) => {
            let length = suffix.parse::<u64>().ok().filter(|length| *length > 0)?;
            (total.saturating_sub(length), last)
        }
        (start, "") => (start.parse().ok()?, last),
        (start, end) => (start.parse().ok()?, end.parse::<u64>().ok()?.min(last)),
    };
    (start <= end && start <= last).then_some((start, end))
}

#[cfg(test)]
mod daemon_tests;
#[cfg(test)]
mod guest_tests;

#[cfg(test)]
mod tests {
    use super::{MAX_RANGE_BYTES, Part, Wanted, byte_range, disposition, wanted, wanted_part};

    const ID: &str = "q3Vt0x9LmA2bCdEfGh1iJk";

    fn asked(range: &str, total: u64) -> Part {
        let mut headers = axum::http::HeaderMap::new();
        headers.insert(axum::http::header::RANGE, range.parse().unwrap());
        wanted_part(&headers, total)
    }

    #[test]
    fn a_range_reads_only_what_it_asks_for() {
        assert_eq!(asked("bytes=10-19", 1000), Part::Range(10, 19));
        assert_eq!(Part::Range(10, 19).extent(1000), (10, 10));
        assert_eq!(Part::Whole.extent(1000), (0, 1000));
        assert_eq!(
            wanted_part(&axum::http::HeaderMap::new(), 1000),
            Part::Whole
        );
        assert_eq!(asked("bytes=5000-", 1000), Part::Unsatisfiable);
        assert_eq!(Part::Unsatisfiable.extent(1000), (0, 0));
    }

    #[test]
    fn a_range_reads_at_most_its_bound() {
        let total = 10 * MAX_RANGE_BYTES;
        assert_eq!(
            asked("bytes=0-", total),
            Part::Range(0, MAX_RANGE_BYTES - 1)
        );
        assert_eq!(asked("bytes=5-", total).extent(total), (5, MAX_RANGE_BYTES));
        assert_eq!(
            asked(&format!("bytes={}-", total - 1), total),
            Part::Range(total - 1, total - 1)
        );
    }

    #[test]
    fn paths_name_a_link_and_what_of_it() {
        let id = || cookie_agent_protocol::ShareId::new(ID).unwrap();
        assert_eq!(wanted(&format!("/s/{ID}")), Some(Wanted::Landing(id())));
        assert_eq!(wanted(&format!("/s/{ID}/")), Some(Wanted::Slash(id())));
        assert_eq!(
            wanted(&format!("/s/{ID}/raw/loss.html")),
            Some(Wanted::Raw(id()))
        );
        assert_eq!(wanted(&format!("/s/{ID}/raw")), Some(Wanted::Raw(id())));
        assert_eq!(
            wanted(&format!("/s/{ID}/download/a/b.png")),
            Some(Wanted::Download(id()))
        );
        assert_eq!(wanted("/s/_font/inter.woff2"), Some(Wanted::Font));
        // Any other path of a link: a web forward's link serves its app's.
        assert_eq!(
            wanted(&format!("/s/{ID}/other/x")),
            Some(Wanted::Other(id()))
        );
        for path in ["/s/", "/s/short", &format!("/s/{ID}x"), "/plugins/x"] {
            assert_eq!(wanted(path), None, "{path}");
        }
    }

    #[test]
    fn a_range_is_one_satisfiable_span() {
        assert_eq!(byte_range("bytes=0-99", 1000), Some((0, 99)));
        assert_eq!(byte_range("bytes=900-", 1000), Some((900, 999)));
        assert_eq!(byte_range("bytes=-100", 1000), Some((900, 999)));
        assert_eq!(byte_range("bytes=-2000", 1000), Some((0, 999)));
        assert_eq!(byte_range("bytes=990-2000", 1000), Some((990, 999)));
        assert_eq!(byte_range("bytes=0-0,5-9", 1000), Some((0, 0)));
        assert_eq!(byte_range("bytes=1000-", 1000), None);
        assert_eq!(byte_range("bytes=5-4", 1000), None);
        assert_eq!(byte_range("bytes=0-", 0), None);
        assert_eq!(byte_range("items=0-1", 1000), None);
    }

    #[test]
    fn a_disposition_keeps_an_ascii_name_and_the_utf8_one() {
        assert_eq!(
            disposition("attachment", "loss curves.png"),
            "attachment; filename=\"loss curves.png\"; filename*=UTF-8''loss%20curves.png"
        );
        assert_eq!(
            disposition("inline", "résumé\".md"),
            "inline; filename=\"r_sum__.md\"; filename*=UTF-8''r%C3%A9sum%C3%A9%22.md"
        );
    }
}

//! HTTP data legs for open regular-file handles. The control peer supplies
//! only a handle and a one-use ticket, never a URL or a filesystem path.

use std::{future::Future, io, sync::Arc, time::Duration};

use cookie_agent_protocol::runtime_protocol::{FS_HTTP_TRANSFER_PATH, FsStreamSummary};
use futures_util::stream;
use reqwest::{Client, Method, RequestBuilder, Response, StatusCode, Url, header};
use sha2::{Digest as _, Sha256};
use tokio::{
    io::{AsyncSeekExt as _, AsyncWriteExt as _},
    sync::{Notify, mpsc},
};
use tokio_util::sync::CancellationToken;

use super::{Files, FsError, FsResult, Reader, Sink, Writer, write_file};

const HTTP_PIECE: usize = 64 * 1024;
const HTTP_IDLE: Duration = Duration::from_secs(30);

pub(crate) struct HttpRelay {
    endpoint: Url,
    client: Client,
    idle: Duration,
}

impl HttpRelay {
    /// The control connection must already have upgraded this `/runtime`
    /// endpoint. Its query selects the runtime and must not reach HTTP.
    pub(crate) fn from_connected_url(connected: &str) -> Option<Self> {
        let endpoint = relay_endpoint(connected)?;
        let client = Client::builder()
            .https_only(endpoint.scheme() == "https")
            // Match the direct WebSocket connection, not environment proxies.
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .http1_only()
            .no_gzip()
            .no_brotli()
            .no_deflate()
            .no_zstd()
            .build()
            .ok()?;
        Some(Self {
            endpoint,
            client,
            idle: HTTP_IDLE,
        })
    }

    fn request(&self, method: Method, ticket: &str) -> FsResult<RequestBuilder> {
        if ticket.is_empty() || ticket.bytes().any(|byte| byte.is_ascii_whitespace()) {
            return Err(FsError::Invalid("invalid transfer ticket".into()));
        }
        let mut authorization = header::HeaderValue::from_str(&format!("Bearer {ticket}"))
            .map_err(|_| FsError::Invalid("invalid transfer ticket".into()))?;
        authorization.set_sensitive(true);
        Ok(self
            .client
            .request(method, self.endpoint.clone())
            .header(header::AUTHORIZATION, authorization)
            .header(header::ACCEPT_ENCODING, "identity"))
    }
}

fn relay_endpoint(connected: &str) -> Option<Url> {
    let mut url = Url::parse(connected).ok()?;
    let scheme = match url.scheme() {
        "ws" => "http",
        "wss" => "https",
        _ => return None,
    };
    if !url.has_host()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    let base = url.path().strip_suffix("/runtime")?;
    let path = format!("{base}{FS_HTTP_TRANSFER_PATH}");
    url.set_scheme(scheme).ok()?;
    url.set_query(None);
    url.set_path(&path);
    Some(url)
}

// Never include HTTP bodies, headers, or errors from the client in RPC
// faults. Among other things a proxy response might echo a secret.
async fn send(request: RequestBuilder) -> FsResult<Response> {
    let response = request.send().await.map_err(|_| unavailable_io())?;
    let status = response.status();
    if status.is_success() {
        Ok(response)
    } else {
        let detail = format!(
            "the HTTP transfer endpoint returned status {}",
            status.as_u16()
        );
        if matches!(
            status,
            StatusCode::NOT_FOUND
                | StatusCode::METHOD_NOT_ALLOWED
                | StatusCode::NOT_IMPLEMENTED
                | StatusCode::BAD_GATEWAY
                | StatusCode::SERVICE_UNAVAILABLE
                | StatusCode::GATEWAY_TIMEOUT
        ) {
            Err(FsError::HttpUnavailable(detail))
        } else {
            Err(FsError::Failed(detail))
        }
    }
}

fn unavailable_io() -> FsError {
    FsError::HttpUnavailable("the HTTP transfer connection was interrupted".into())
}

/// Reset the idle budget on progress, not on total elapsed transfer time.
/// Dropping `work` closes the HTTP exchange and stops driving disk I/O.
async fn while_active<T>(
    idle: Duration,
    progress: &Notify,
    handle: &CancellationToken,
    connection: &CancellationToken,
    work: impl Future<Output = FsResult<T>>,
) -> FsResult<T> {
    tokio::pin!(work);
    loop {
        tokio::select! {
            biased;
            () = handle.cancelled() => return Err(FsError::Failed("the transfer was closed".into())),
            () = connection.cancelled() => return Err(FsError::Failed("the runtime connection closed".into())),
            result = &mut work => return result,
            () = progress.notified() => {},
            () = tokio::time::sleep(idle) => return Err(FsError::HttpUnavailable("the HTTP transfer stopped making progress".into())),
        }
    }
}

impl Files {
    pub(crate) async fn read_http(
        &self,
        relay: &HttpRelay,
        handle: u64,
        ticket: &str,
        connection: &CancellationToken,
    ) -> FsResult<FsStreamSummary> {
        let open = self.reader(handle)?;
        let mut reader = open.lock(handle).await?;
        let Reader::File {
            size,
            start,
            remaining,
            read: 0,
            done: None,
            ..
        } = &*reader
        else {
            return Err(FsError::Invalid(
                "HTTP needs a fresh regular-file read handle".into(),
            ));
        };
        let (size, start, remaining) = (*size, *start, *remaining);
        let length = remaining.unwrap_or(size - start);
        let request = relay.request(Method::PUT, ticket)?;
        let progress = Arc::new(Notify::new());
        let received = while_active(relay.idle, &progress, &open.closed, connection, async {
            check_source_size(&reader, size).await?;
            upload(&mut reader, request, length, progress.clone()).await
        })
        .await;
        if matches!(&received, Err(FsError::HttpUnavailable(_))) {
            // HTTP might have polled the body before admitting any bytes.
            // The broker alone can authorize fallback; restore the cursor on
            // the same opened file, never re-resolve an approved path.
            let reset = while_active(
                relay.idle,
                &Notify::new(),
                &open.closed,
                connection,
                async {
                    let Reader::File {
                        file,
                        read,
                        remaining: left,
                        hasher,
                        done,
                        ..
                    } = &mut *reader
                    else {
                        unreachable!()
                    };
                    file.seek(io::SeekFrom::Start(start))
                        .await
                        .map_err(|error| {
                            FsError::Failed(format!("rewinding the transfer source: {error}"))
                        })?;
                    *read = 0;
                    *left = remaining;
                    *hasher = Sha256::new();
                    *done = None;
                    Ok(())
                },
            )
            .await;
            if reset.is_err() {
                self.close(handle);
                return Err(FsError::Failed(
                    "the interrupted HTTP source could not be restored".into(),
                ));
            }
        } else if received.is_err() {
            self.close(handle);
        }
        received
    }

    pub(crate) async fn write_http(
        &self,
        relay: &HttpRelay,
        handle: u64,
        ticket: &str,
        connection: &CancellationToken,
    ) -> FsResult<u64> {
        let open = self.writer(handle)?;
        let mut writer = open.lock(handle).await?;
        let Writer {
            sink: Sink::File(_),
            expected_http_bytes: Some(size),
            taken: 0,
            completed_http: false,
            ..
        } = &*writer
        else {
            return Err(FsError::Invalid(
                "HTTP needs a fresh, known-size regular-file write handle".into(),
            ));
        };
        let size = *size;
        let request = relay.request(Method::GET, ticket)?;
        let progress = Notify::new();
        let received = while_active(
            relay.idle,
            &progress,
            &open.closed,
            connection,
            download(&mut writer, request, size, &progress),
        )
        .await;
        match received {
            Ok(bytes) => {
                writer.completed_http = true;
                Ok(bytes)
            }
            Err(error @ FsError::HttpUnavailable(_)) if writer.taken == 0 => Err(error),
            Err(error) => {
                // Neither a partial write nor a permission/size failure can
                // be retried through the chunk path or committed.
                self.close(handle);
                Err(match error {
                    FsError::HttpUnavailable(detail) => FsError::Failed(detail),
                    error => error,
                })
            }
        }
    }
}

async fn check_source_size(reader: &Reader, expected: u64) -> FsResult<()> {
    let Reader::File { file, .. } = reader else {
        unreachable!()
    };
    let size = file
        .metadata()
        .await
        .map_err(|error| FsError::Failed(format!("checking the transfer source: {error}")))?
        .len();
    if size != expected {
        return Err(changed_size());
    }
    Ok(())
}

fn changed_size() -> FsError {
    FsError::Failed("the transfer source changed size".into())
}

async fn upload(
    reader: &mut Reader,
    request: RequestBuilder,
    length: u64,
    progress: Arc<Notify>,
) -> FsResult<FsStreamSummary> {
    // Reserve capacity before reading. No independent producer task can
    // continue to read the file after the HTTP request has been cancelled.
    let (sender, receiver) = mpsc::channel(1);
    let body = stream::unfold(
        (receiver, progress),
        |(mut receiver, progress)| async move {
            let piece = receiver.recv().await?;
            progress.notify_one();
            Some((Ok::<Vec<u8>, io::Error>(piece), (receiver, progress)))
        },
    );
    let send = send(
        request
            .header(header::CONTENT_TYPE, "application/octet-stream")
            .body(reqwest::Body::wrap_stream(body)),
    );
    let pump = async move {
        let mut left = length;
        loop {
            let Ok(slot) = sender.reserve().await else {
                // An early refusal can close the body before `send` reports
                // its status. Let the response classify the failure.
                return Ok(None);
            };
            // Read at most one extra byte to detect growth beyond the open
            // length; nothing past the authorized length reaches HTTP.
            let max = left.saturating_add(1).min(HTTP_PIECE as u64) as usize;
            let (piece, summary) = reader.chunk(max).await?;
            if piece.len() as u64 > left {
                return Err(changed_size());
            }
            left -= piece.len() as u64;
            if let Some(summary) = summary {
                if left != 0 {
                    return Err(changed_size());
                }
                let size = reader.size().expect("the HTTP read is a file");
                check_source_size(reader, size).await?;
                if !piece.is_empty() {
                    slot.send(piece);
                }
                return Ok(Some(summary));
            }
            slot.send(piece);
        }
    };
    // Poll the response first, so an explicit HTTP refusal isn't masked by
    // the HTTP stack dropping the request-body receiver when it refuses.
    let (_, summary) = tokio::try_join!(biased; send, pump)?;
    summary
        .ok_or_else(|| FsError::Failed("the HTTP upload ended before the source was sent".into()))
}

async fn download(
    writer: &mut Writer,
    request: RequestBuilder,
    size: u64,
    progress: &Notify,
) -> FsResult<u64> {
    let mut response = send(request).await?;
    if response.headers().contains_key(header::CONTENT_ENCODING) {
        return Err(FsError::Failed(
            "the transfer response is not raw bytes".into(),
        ));
    }
    if response
        .content_length()
        .is_some_and(|actual| actual != size)
    {
        return Err(FsError::Failed(
            "the HTTP length does not match the approved transfer size".into(),
        ));
    }
    let Sink::File(file) = &mut writer.sink else {
        unreachable!()
    };
    while let Some(piece) = response.chunk().await.map_err(|_| unavailable_io())? {
        if piece.len() as u64 > size - writer.taken {
            return Err(FsError::Failed(
                "the HTTP body exceeds the approved transfer size".into(),
            ));
        }
        for data in piece.chunks(HTTP_PIECE) {
            // Mark progress conservatively before writing: a cancelled write
            // may already have affected the file even if it did not return.
            writer.taken += data.len() as u64;
            write_file(file, &writer.route.shown, data).await?;
            writer.hasher.update(data);
            progress.notify_one();
        }
    }
    if writer.taken != size {
        return Err(if writer.taken == 0 {
            unavailable_io()
        } else {
            FsError::Failed("the HTTP body ended before the approved transfer size".into())
        });
    }
    file.flush()
        .await
        .map_err(|error| FsError::io("writing", &writer.route.shown, &error))?;
    Ok(writer.taken)
}

#[cfg(test)]
mod tests;

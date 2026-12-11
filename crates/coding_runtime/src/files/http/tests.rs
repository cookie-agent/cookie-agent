use std::time::Duration;

use cookie_agent_protocol::runtime_protocol::{FsDirection, FsKind};
use sha2::{Digest as _, Sha256};
use tokio::{
    io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader},
    net::{TcpListener, TcpStream},
    time::timeout,
};

use tokio_util::sync::CancellationToken;

use super::{HTTP_PIECE, HttpRelay, relay_endpoint};
use crate::files::{Files, FsError, PARTIAL_MARKER, hex};

const WAIT: Duration = Duration::from_secs(5);
const TICKET: &str = "direction-specific-ticket";

async fn relay() -> (TcpListener, HttpRelay) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let connected = format!(
        "ws://{}/prefix/runtime?id=test",
        listener.local_addr().unwrap()
    );
    (listener, HttpRelay::from_connected_url(&connected).unwrap())
}

async fn request(listener: &TcpListener, method: &str) -> BufReader<TcpStream> {
    let (socket, _) = listener.accept().await.unwrap();
    let mut socket = BufReader::new(socket);
    let mut line = String::new();
    socket.read_line(&mut line).await.unwrap();
    assert_eq!(
        line,
        format!("{method} /prefix/_cookie/transfer HTTP/1.1\r\n")
    );
    let mut auth = false;
    loop {
        line.clear();
        assert_ne!(socket.read_line(&mut line).await.unwrap(), 0);
        if line == "\r\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("authorization") {
                assert!(!auth);
                assert_eq!(value.trim(), format!("Bearer {TICKET}"));
                auth = true;
            }
            assert!(!name.eq_ignore_ascii_case("cookie"));
        }
    }
    assert!(auth);
    socket
}

async fn upload_piece(socket: &mut BufReader<TcpStream>) -> Vec<u8> {
    let mut line = String::new();
    socket.read_line(&mut line).await.unwrap();
    let len = usize::from_str_radix(line.trim(), 16).unwrap();
    let mut piece = vec![0; len];
    socket.read_exact(&mut piece).await.unwrap();
    let mut crlf = [0; 2];
    socket.read_exact(&mut crlf).await.unwrap();
    assert_eq!(&crlf, b"\r\n");
    piece
}

async fn prepare_source(files: &Files, root: &std::path::Path, offset: Option<u64>) -> u64 {
    let prepared = files
        .prepare(root.to_owned(), "source".into(), FsDirection::Read)
        .await
        .unwrap();
    files
        .read_open(prepared.route, offset, None)
        .await
        .unwrap()
        .handle
}

async fn prepare_sink(files: &Files, root: &std::path::Path, size: u64) -> u64 {
    let prepared = files
        .prepare(root.to_owned(), "sink".into(), FsDirection::Write)
        .await
        .unwrap();
    files
        .write_open(prepared.route, FsKind::File, true, None, Some(size))
        .await
        .unwrap()
}

fn count_partials(root: &std::path::Path) -> usize {
    std::fs::read_dir(root)
        .unwrap()
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().contains(PARTIAL_MARKER))
        .count()
}

#[test]
fn http_relay_endpoint_keeps_the_outbound_origin_and_base() {
    for (connected, expected) in [
        (
            "ws://[::1]:3419/runtime?id=abc",
            "http://[::1]:3419/_cookie/transfer",
        ),
        (
            "wss://example.com:8443/a%2Fb/c/runtime?id=secret",
            "https://example.com:8443/a%2Fb/c/_cookie/transfer",
        ),
        (
            "wss://example.com//outside.example/runtime?id=abc",
            "https://example.com//outside.example/_cookie/transfer",
        ),
    ] {
        assert_eq!(relay_endpoint(connected).unwrap().as_str(), expected);
    }
    for invalid in [
        "wss://user:secret@host/runtime",
        "wss://host/runtime#secret",
        "wss://host/ws",
        "https://host/runtime",
    ] {
        assert!(relay_endpoint(invalid).is_none(), "{invalid}");
    }
}

#[tokio::test]
async fn http_relay_uploads_binary_and_reports_the_source_digest() {
    let (listener, relay) = relay().await;
    let root = tempfile::tempdir().unwrap();
    let data: Vec<u8> = (0..256u16)
        .cycle()
        .take(HTTP_PIECE * 3 + 17)
        .map(|byte| byte as u8)
        .collect();
    std::fs::write(root.path().join("source"), &data).unwrap();
    let files = Files::new(None);
    let handle = prepare_source(&files, root.path(), None).await;
    let peer = async {
        let mut socket = request(&listener, "PUT").await;
        let mut uploaded = Vec::new();
        loop {
            let piece = upload_piece(&mut socket).await;
            if piece.is_empty() {
                break;
            }
            assert!(piece.len() <= HTTP_PIECE);
            uploaded.extend(piece);
        }
        assert_eq!(uploaded, data);
        socket
            .write_all(b"HTTP/1.1 204 No Content\r\n\r\n")
            .await
            .unwrap();
    };
    let stop = CancellationToken::new();
    let (summary, ()) = timeout(WAIT, async {
        tokio::join!(files.read_http(&relay, handle, TICKET, &stop), peer)
    })
    .await
    .unwrap();
    let summary = summary.unwrap();
    assert_eq!(summary.bytes, data.len() as u64);
    assert_eq!(summary.sha256, hex(Sha256::digest(&data)));
}

#[tokio::test]
async fn http_relay_upload_unavailable_preserves_the_authorized_open_cursor() {
    use base64::Engine as _;
    let (listener, relay) = relay().await;
    let root = tempfile::tempdir().unwrap();
    let data = vec![79; 2 * HTTP_PIECE + 7];
    std::fs::write(root.path().join("source"), &data).unwrap();
    let files = Files::new(None);
    let handle = prepare_source(&files, root.path(), Some(7)).await;
    let peer = async {
        let mut socket = request(&listener, "PUT").await;
        assert!(!upload_piece(&mut socket).await.is_empty());
        socket
            .write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\n\r\n")
            .await
            .unwrap();
    };
    let stop = CancellationToken::new();
    let (result, ()) = timeout(WAIT, async {
        tokio::join!(files.read_http(&relay, handle, TICKET, &stop), peer)
    })
    .await
    .unwrap();
    assert!(
        matches!(result, Err(FsError::HttpUnavailable(_))),
        "{result:?}"
    );
    let fallback = files.read_chunk(handle, data.len() as u64).await.unwrap();
    let recovered = base64::engine::general_purpose::STANDARD
        .decode(fallback.data)
        .unwrap();
    assert_eq!(recovered, data[7..]);
    assert_eq!(
        fallback.summary.unwrap().sha256,
        hex(Sha256::digest(&recovered))
    );
}

#[tokio::test]
async fn http_relay_download_streams_into_a_partial_and_leaves_publish_to_commit() {
    let (listener, relay) = relay().await;
    let root = tempfile::tempdir().unwrap();
    let destination = root.path().join("sink");
    let files = Files::new(None);
    let data = b"\x00\x01\x02\xf1\x08\xff";
    let handle = prepare_sink(&files, root.path(), data.len() as u64).await;
    let partial = std::fs::read_dir(root.path())
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let peer = async {
        let mut socket = request(&listener, "GET").await;
        socket
            .write_all(
                b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\n\x00\x01\x02\r\n",
            )
            .await
            .unwrap();
        // The peer has not ended the body or sent the rest yet.
        while std::fs::metadata(&partial).unwrap().len() == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(std::fs::read(&partial).unwrap(), data[..3]);
        assert!(!destination.exists());
        socket
            .write_all(b"3\r\n\xf1\x08\xff\r\n0\r\n\r\n")
            .await
            .unwrap();
    };
    let stop = CancellationToken::new();
    let (received, ()) = timeout(WAIT, async {
        tokio::join!(files.write_http(&relay, handle, TICKET, &stop), peer)
    })
    .await
    .unwrap();
    assert_eq!(received.unwrap(), data.len() as u64);
    assert!(!destination.exists());
    files
        .write_commit(handle, &hex(Sha256::digest(data)))
        .await
        .unwrap();
    assert_eq!(std::fs::read(destination).unwrap(), data);
    assert_eq!(count_partials(root.path()), 0);
}

#[tokio::test]
async fn http_relay_does_not_follow_redirects_or_turn_refusals_into_fallback() {
    for status in [
        "307 Temporary Redirect",
        "403 Forbidden",
        "413 Content Too Large",
    ] {
        let (listener, relay) = relay().await;
        let other = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let root = tempfile::tempdir().unwrap();
        let files = Files::new(None);
        let handle = prepare_sink(&files, root.path(), 5).await;
        let peer = async {
            let mut socket = request(&listener, "GET").await;
            let response = format!(
                "HTTP/1.1 {status}\r\nLocation: http://{}/other\r\nContent-Length: 0\r\n\r\n",
                other.local_addr().unwrap()
            );
            socket.write_all(response.as_bytes()).await.unwrap();
        };
        let stop = CancellationToken::new();
        let (result, ()) = timeout(WAIT, async {
            tokio::join!(files.write_http(&relay, handle, TICKET, &stop), peer)
        })
        .await
        .unwrap();
        assert!(matches!(result, Err(FsError::Failed(_))), "{result:?}");
        assert!(
            timeout(Duration::from_millis(25), other.accept())
                .await
                .is_err()
        );
        assert_eq!(count_partials(root.path()), 0);
    }
}

#[tokio::test]
async fn http_relay_cleans_an_incomplete_download_on_idle_or_close() {
    for cause in ["idle", "handle close", "connection close"] {
        let (listener, mut relay) = relay().await;
        relay.idle = Duration::from_secs(1);
        let root = tempfile::tempdir().unwrap();
        let files = Files::new(None);
        let handle = prepare_sink(&files, root.path(), 5).await;
        let partial = std::fs::read_dir(root.path())
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let stop = CancellationToken::new();
        let peer = async {
            let mut socket = request(&listener, "GET").await;
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nab\r\n")
                .await
                .unwrap();
            if cause != "idle" {
                while std::fs::metadata(&partial).unwrap().len() == 0 {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                if cause == "handle close" {
                    files.close(handle);
                } else {
                    stop.cancel();
                }
            }
            let mut tail = Vec::new();
            socket.read_to_end(&mut tail).await.unwrap();
        };
        let (result, ()) = timeout(WAIT, async {
            tokio::join!(files.write_http(&relay, handle, TICKET, &stop), peer)
        })
        .await
        .unwrap();
        assert!(matches!(result, Err(FsError::Failed(_))), "{result:?}");
        assert_eq!(count_partials(root.path()), 0);
        assert!(!root.path().join("sink").exists());
    }
}

#[tokio::test]
async fn http_relay_download_rejects_wrong_size_and_commit_rejects_wrong_digest() {
    for (expected_size, with_wrong_digest) in [(1, false), (4, false), (2, true)] {
        let (listener, relay) = relay().await;
        let root = tempfile::tempdir().unwrap();
        let destination = root.path().join("sink");
        std::fs::write(&destination, b"keep me").unwrap();
        let files = Files::new(None);
        let handle = prepare_sink(&files, root.path(), expected_size).await;
        let peer = async {
            let mut socket = request(&listener, "GET").await;
            socket
                .write_all(
                    b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nab\r\n0\r\n\r\n",
                )
                .await
                .unwrap();
        };
        let stop = CancellationToken::new();
        let (result, ()) = timeout(WAIT, async {
            tokio::join!(files.write_http(&relay, handle, TICKET, &stop), peer)
        })
        .await
        .unwrap();
        if with_wrong_digest {
            assert_eq!(result.unwrap(), 2);
            let error = files
                .write_commit(handle, &hex(Sha256::digest(b"cd")))
                .await
                .unwrap_err();
            assert!(matches!(error, FsError::Failed(_)));
        } else {
            assert!(matches!(result, Err(FsError::Failed(_))), "{result:?}");
        }
        assert_eq!(std::fs::read(destination).unwrap(), b"keep me");
        assert_eq!(count_partials(root.path()), 0);
    }
}

#[tokio::test]
async fn http_relay_download_unavailable_preserves_the_authorized_write() {
    let (listener, relay) = relay().await;
    let root = tempfile::tempdir().unwrap();
    let files = Files::new(None);
    let handle = prepare_sink(&files, root.path(), 3).await;
    let peer = async {
        let mut socket = request(&listener, "GET").await;
        socket
            .write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\n\r\n")
            .await
            .unwrap();
    };
    let stop = CancellationToken::new();
    let (result, ()) = timeout(WAIT, async {
        tokio::join!(files.write_http(&relay, handle, TICKET, &stop), peer)
    })
    .await
    .unwrap();
    assert!(
        matches!(result, Err(FsError::HttpUnavailable(_))),
        "{result:?}"
    );
    files.write_chunk(handle, 0, "YWJj").await.unwrap();
    files
        .write_commit(handle, &hex(Sha256::digest(b"abc")))
        .await
        .unwrap();
    assert_eq!(std::fs::read(root.path().join("sink")).unwrap(), b"abc");
}

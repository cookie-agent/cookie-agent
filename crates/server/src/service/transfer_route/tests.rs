use std::{net::SocketAddr, sync::Arc, time::Duration};

use axum::body::Bytes;
use reqwest::{Client, redirect::Policy};
use tokio::sync::oneshot;

use super::*;

fn loopback() -> SocketAddr {
    SocketAddr::from(([127, 0, 0, 1], 0))
}

fn client() -> Client {
    Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap()
}

fn url(server: &crate::service::RunningServer) -> String {
    format!("http://{}/_cookie/transfer", server.address())
}

#[tokio::test]
async fn native_http_transfer_streams_before_put_finishes() {
    let harness = crate::tests::harness();
    let token = crate::generate_token().unwrap();
    let server = Arc::clone(&harness.server)
        .serve_on(loopback(), token.clone(), None)
        .await
        .unwrap();
    let url = url(&server);
    let client = client();
    let transfer = harness.engine.transfer_relay().reserve(6, 7).unwrap();
    for request in [
        client.get(&url),
        client.get(&url).bearer_auth(token.as_str()),
        client.get(&url).bearer_auth(transfer.upload_ticket()),
        client.put(&url).bearer_auth(transfer.download_ticket()),
    ] {
        assert_eq!(
            request.send().await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
    }
    assert_eq!(
        client
            .get(format!("{url}?use_header_only"))
            .bearer_auth(transfer.download_ticket())
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        client
            .get(&url)
            .header(header::ORIGIN, "http://localhost")
            .bearer_auth(transfer.download_ticket())
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        client
            .head(&url)
            .bearer_auth(transfer.download_ticket())
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::METHOD_NOT_ALLOWED
    );
    let download = tokio::spawn(
        client
            .get(&url)
            .bearer_auth(transfer.download_ticket())
            .send(),
    );
    // If GET waited for a body byte to signal readiness this would deadlock.
    tokio::time::timeout(Duration::from_secs(5), transfer.receiver_ready())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        client
            .get(&url)
            .bearer_auth(transfer.download_ticket())
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let (end, wait) = oneshot::channel::<()>();
    let pieces = stream::iter(
        ["abc", "def"].map(|part| Ok::<_, std::io::Error>(Bytes::from_static(part.as_bytes()))),
    )
    .chain(stream::once(async move {
        wait.await.unwrap();
        Ok(Bytes::new())
    }));
    let upload = tokio::spawn(
        client
            .put(&url)
            .bearer_auth(transfer.upload_ticket())
            .body(reqwest::Body::wrap_stream(pieces))
            .send(),
    );
    let mut download = download.await.unwrap().unwrap();
    assert_eq!(download.status(), StatusCode::OK);
    assert_eq!(
        download.headers()[header::CACHE_CONTROL],
        "no-store, no-transform"
    );
    assert!(download.headers().get(header::CONTENT_LENGTH).is_none());
    let mut received = Vec::new();
    while received.len() < 6 {
        received.extend(download.chunk().await.unwrap().unwrap());
    }
    assert_eq!(received, b"abcdef");
    assert!(!upload.is_finished());
    let mut eof = std::pin::pin!(download.chunk());
    assert!(futures_util::poll!(&mut eof).is_pending());
    end.send(()).unwrap();
    assert_eq!(
        upload.await.unwrap().unwrap().status(),
        StatusCode::NO_CONTENT
    );
    assert!(eof.await.unwrap().is_none());
    assert_eq!(transfer.completed().await, Ok(()));
    assert_eq!(
        client
            .put(&url)
            .bearer_auth(transfer.upload_ticket())
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    harness.server.shutdown();
    server.wait().await;
}

#[tokio::test]
async fn native_http_transfer_length_violations_are_not_clean_download_eof() {
    let harness = crate::tests::harness();
    let server = Arc::clone(&harness.server)
        .serve_on(loopback(), crate::generate_token().unwrap(), None)
        .await
        .unwrap();
    let url = url(&server);
    let client = client();
    for (chunked, payload) in [(false, "abc"), (true, "abc"), (true, "a")] {
        let transfer = harness.engine.transfer_relay().reserve(2, 2).unwrap();
        let download = tokio::spawn(
            client
                .get(&url)
                .bearer_auth(transfer.download_ticket())
                .send(),
        );
        tokio::time::timeout(Duration::from_secs(5), transfer.receiver_ready())
            .await
            .unwrap()
            .unwrap();
        let body = if chunked {
            reqwest::Body::wrap_stream(stream::iter([Ok::<_, std::io::Error>(Bytes::from_static(
                payload.as_bytes(),
            ))]))
        } else {
            reqwest::Body::from(payload)
        };
        let response = client
            .put(&url)
            .bearer_auth(transfer.upload_ticket())
            .body(body)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
        // Hyper might close before sending headers if the first stream poll
        // fails. If it did send headers, the HTTP body still has to fail.
        if let Ok(download) = download.await.unwrap() {
            assert!(download.bytes().await.is_err());
        }
        assert_eq!(transfer.completed().await, Err(RelayError::SizeMismatch));
    }
    harness.server.shutdown();
    server.wait().await;
}

#[tokio::test]
async fn native_http_transfer_availability_follows_daemon_handover_and_shutdown() {
    let harness = crate::tests::harness();
    let availability = harness.engine.transfer_relay();
    let listener = crate::DaemonListener::new(harness.engine.status_board().clone());
    let public = listener.serve_public_on(loopback()).await.unwrap();
    let native = listener
        .serve_on(loopback(), crate::generate_token().unwrap(), None)
        .await
        .unwrap();
    let client = client();
    assert!(matches!(
        availability.reserve(0, 1),
        Err(RelayError::Unavailable)
    ));
    assert_eq!(
        client
            .get(url(&native))
            .bearer_auth("invalid")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    listener.hand_over(Arc::new(listener.server(harness.engine.clone())));
    let transfer = availability.reserve(0, 1).unwrap();
    assert_eq!(
        client
            .get(url(&public))
            .bearer_auth(transfer.download_ticket())
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    let download = tokio::spawn(
        client
            .get(url(&native))
            .bearer_auth(transfer.download_ticket())
            .send(),
    );
    tokio::time::timeout(Duration::from_secs(5), transfer.receiver_ready())
        .await
        .unwrap()
        .unwrap();
    listener.shutdown();
    assert!(matches!(
        availability.reserve(0, 1),
        Err(RelayError::Unavailable)
    ));
    assert_eq!(transfer.completed().await, Err(RelayError::Unavailable));
    if let Ok(download) = download.await.unwrap() {
        assert!(download.bytes().await.is_err());
    }
    native.wait().await;
    public.wait().await;
}

#[tokio::test]
async fn native_http_transfer_overrun_after_approved_bytes_truncates_get() {
    let harness = crate::tests::harness();
    let server = Arc::clone(&harness.server)
        .serve_on(loopback(), crate::generate_token().unwrap(), None)
        .await
        .unwrap();
    let url = url(&server);
    let client = client();
    let transfer = harness.engine.transfer_relay().reserve(1, 1).unwrap();
    let download = tokio::spawn(
        client
            .get(&url)
            .bearer_auth(transfer.download_ticket())
            .send(),
    );
    tokio::time::timeout(Duration::from_secs(5), transfer.receiver_ready())
        .await
        .unwrap()
        .unwrap();
    let (overrun, wait) = oneshot::channel();
    let body = stream::iter([Ok::<_, std::io::Error>(Bytes::from_static(b"a"))]).chain(
        stream::once(async move {
            wait.await.unwrap();
            Ok(Bytes::from_static(b"b"))
        }),
    );
    let upload = tokio::spawn(
        client
            .put(&url)
            .bearer_auth(transfer.upload_ticket())
            .body(reqwest::Body::wrap_stream(body))
            .send(),
    );
    let mut download = download.await.unwrap().unwrap();
    assert_eq!(
        download.chunk().await.unwrap(),
        Some(Bytes::from_static(b"a"))
    );
    overrun.send(()).unwrap();
    assert_eq!(
        upload.await.unwrap().unwrap().status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert!(download.chunk().await.is_err());
    assert_eq!(transfer.cancel(), 1);
    assert_eq!(transfer.completed().await, Err(RelayError::SizeMismatch));
    harness.server.shutdown();
    server.wait().await;
}

#[tokio::test]
async fn native_http_transfer_put_disconnect_truncates_get() {
    use tokio::{io::AsyncWriteExt as _, net::TcpStream};

    let harness = crate::tests::harness();
    let server = Arc::clone(&harness.server)
        .serve_on(loopback(), crate::generate_token().unwrap(), None)
        .await
        .unwrap();
    let transfer = harness.engine.transfer_relay().reserve(2, 2).unwrap();
    let download = tokio::spawn(
        client()
            .get(url(&server))
            .bearer_auth(transfer.download_ticket())
            .send(),
    );
    tokio::time::timeout(Duration::from_secs(5), transfer.receiver_ready())
        .await
        .unwrap()
        .unwrap();
    let mut put = TcpStream::connect(server.address()).await.unwrap();
    let request = format!(
        "PUT {FS_HTTP_TRANSFER_PATH} HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\nTransfer-Encoding: chunked\r\n\r\n1\r\na\r\n",
        server.address(),
        transfer.upload_ticket(),
    );
    put.write_all(request.as_bytes()).await.unwrap();
    let mut download = download.await.unwrap().unwrap();
    assert_eq!(
        download.chunk().await.unwrap(),
        Some(Bytes::from_static(b"a"))
    );
    drop(put); // No terminating HTTP chunk.
    assert!(download.chunk().await.is_err());
    assert_eq!(transfer.completed().await, Err(RelayError::Disconnected));
    assert_eq!(transfer.cancel(), 1);
    harness.server.shutdown();
    server.wait().await;
}

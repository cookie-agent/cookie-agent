use std::{
    net::{Ipv4Addr, SocketAddr},
    sync::Arc,
    time::Duration,
};

use cookie_agent_protocol::{
    ADDRESS_CHECK_PATH, AddressCheckOutcome, AddressCheckParams, ConfigApplyParams, ConfigChange,
};
use cookie_agent_protocol_transport::Client;
use tokio::{
    io::{AsyncReadExt as _, AsyncWriteExt as _},
    net::{TcpListener, TcpStream},
};

use crate::onboarding_tests::{Fixture, fixture};

const WAIT: Duration = Duration::from_secs(10);

/// An address nothing listens on, let go of just before.
async fn free_address() -> SocketAddr {
    let held = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    held.local_addr().unwrap()
}

/// The status of `GET path` at `address`; `None` when nothing listens.
async fn status(address: SocketAddr, path: &str) -> Option<u16> {
    let mut stream = TcpStream::connect(address).await.ok()?;
    let request = format!("GET {path} HTTP/1.1\r\nhost: {address}\r\nconnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).await.ok()?;
    let mut answer = String::new();
    stream.read_to_string(&mut answer).await.ok()?;
    answer.split_whitespace().nth(1)?.parse().ok()
}

/// A server that answers every request with `answer`, `{path}` in it
/// standing for the path asked for.
async fn answering(answer: &'static str) -> SocketAddr {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut request = [0; 4096];
            let read = stream.read(&mut request).await.unwrap_or(0);
            let request = String::from_utf8_lossy(&request[..read]).into_owned();
            let path = request.split_whitespace().nth(1).unwrap_or_default();
            let _ = stream
                .write_all(answer.replace("{path}", path).as_bytes())
                .await;
        }
    });
    address
}

async fn owner(fixture: &Fixture) -> Client {
    let client = Arc::clone(&fixture.server).connect_in_process();
    client.handshake().await.unwrap();
    client
}

async fn check(
    client: &Client,
    url: String,
    listen: Option<SocketAddr>,
) -> (AddressCheckOutcome, Option<u16>) {
    let result = client
        .check_address(AddressCheckParams {
            url,
            listen: listen.map(|address| address.to_string()),
        })
        .await
        .unwrap();
    (result.outcome, result.status)
}

/// Applies `[public] listen` and answers the diagnostics.
async fn listen_on(client: &Client, address: Option<SocketAddr>) -> Vec<String> {
    let revision = client.get_config().await.unwrap().revision;
    client
        .apply_config(ConfigApplyParams {
            expected_revision: revision,
            changes: vec![ConfigChange::Set {
                key: vec!["public".into(), "listen".into()],
                value: address.map(|address| address.to_string()).into(),
            }],
        })
        .await
        .unwrap()
        .status
        .diagnostics
}

fn about_the_port(diagnostics: &[String]) -> bool {
    diagnostics
        .iter()
        .any(|diagnostic| diagnostic.contains("[public] listen"))
}

#[tokio::test]
async fn a_check_tells_this_daemon_from_silence_and_from_others() {
    let fixture = fixture();
    let client = owner(&fixture).await;
    let running = Arc::clone(&fixture.server)
        .serve_on(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            crate::generate_token().unwrap(),
            None,
        )
        .await
        .unwrap();
    let here = running.address();

    let own = check(&client, format!("http://{here}/"), None).await;
    assert_eq!(own, (AddressCheckOutcome::Reached, Some(200)));

    let silent = free_address().await;
    let nothing = check(&client, format!("http://{silent}"), None).await;
    assert_eq!(nothing, (AddressCheckOutcome::NoAnswer, None));

    for (answer, status) in [
        (
            "HTTP/1.1 200 OK\r\ncontent-length: 5\r\nconnection: close\r\n\r\nhello",
            200,
        ),
        // A page that says back what it was asked for is not the daemon.
        ("HTTP/1.1 200 OK\r\nconnection: close\r\n\r\n{path}", 200),
        (
            "HTTP/1.1 302 Found\r\nlocation: /login\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
            302,
        ),
        (
            "HTTP/1.1 403 Forbidden\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
            403,
        ),
    ] {
        let other = answering(answer).await;
        let found = check(&client, format!("http://{other}"), None).await;
        assert_eq!(found, (AddressCheckOutcome::Other, Some(status)));
    }
}

#[tokio::test]
async fn a_check_follows_no_redirect_even_to_this_daemon() {
    let fixture = fixture();
    let client = owner(&fixture).await;
    let public = free_address().await;
    listen_on(&client, Some(public)).await;
    let answer = format!(
        "HTTP/1.1 302 Found\r\nlocation: http://{public}{{path}}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
    );
    let front = answering(answer.leak()).await;
    let found = check(&client, format!("http://{front}"), None).await;
    assert_eq!(found, (AddressCheckOutcome::Other, Some(302)));
}

#[tokio::test]
async fn a_check_opens_the_public_port_only_while_it_runs() {
    let fixture = fixture();
    let client = owner(&fixture).await;
    let public = free_address().await;
    let found = check(&client, format!("http://{public}"), Some(public)).await;
    assert_eq!(found, (AddressCheckOutcome::Reached, Some(200)));
    assert_eq!(status(public, "/").await, None, "closed again");

    // The daemon's own public port stays open after a check of it.
    listen_on(&client, Some(public)).await;
    let found = check(&client, format!("http://{public}"), Some(public)).await;
    assert_eq!(found, (AddressCheckOutcome::Reached, Some(200)));
    assert_eq!(status(public, "/").await, Some(404));

    let taken = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let taken = (taken.local_addr().unwrap(), taken);
    let found = check(&client, format!("http://{}", taken.0), Some(taken.0)).await;
    assert_eq!(found, (AddressCheckOutcome::CannotListen, None));
}

#[tokio::test]
async fn a_port_saved_while_its_check_runs_stays_open() {
    let fixture = fixture();
    let client = owner(&fixture).await;
    let public = free_address().await;
    // Accepts and never answers, until it is dropped.
    let silent = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let url = format!("http://{}", silent.local_addr().unwrap());
    let checking = tokio::spawn({
        let client = client.clone();
        async move { check(&client, url, Some(public)).await }
    });
    let held = silent.accept().await.unwrap();
    assert!(!about_the_port(&listen_on(&client, Some(public)).await));
    drop((held, silent));
    assert_eq!(
        checking.await.unwrap(),
        (AddressCheckOutcome::NoAnswer, None)
    );
    assert_eq!(status(public, "/").await, Some(404));
}

#[tokio::test]
async fn only_a_challenge_in_progress_is_answered() {
    let fixture = fixture();
    let client = owner(&fixture).await;
    let running = Arc::clone(&fixture.server)
        .serve_on(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            crate::generate_token().unwrap(),
            None,
        )
        .await
        .unwrap();
    let public = free_address().await;
    listen_on(&client, Some(public)).await;

    // The daemon's own challenge, as a front in between sees it.
    let front = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let url = format!("http://{}", front.local_addr().unwrap());
    let checking = tokio::spawn({
        let client = client.clone();
        async move { check(&client, url, None).await }
    });
    let (mut stream, _) = front.accept().await.unwrap();
    let mut request = [0; 4096];
    let read = stream.read(&mut request).await.unwrap();
    let request = String::from_utf8_lossy(&request[..read]).into_owned();
    let path = request.split_whitespace().nth(1).unwrap().to_owned();
    assert!(path.starts_with(&format!("/{ADDRESS_CHECK_PATH}/")));
    for listener in [running.address(), public] {
        assert_eq!(status(listener, &path).await, Some(200));
        let another = format!("/{ADDRESS_CHECK_PATH}/0123");
        assert_eq!(status(listener, &another).await, Some(404));
    }
    drop(stream);
    checking.await.unwrap();
    for listener in [running.address(), public] {
        assert_eq!(status(listener, &path).await, Some(404));
    }
}

#[tokio::test]
async fn what_cannot_be_checked_is_refused() {
    let fixture = fixture();
    let client = owner(&fixture).await;
    for (url, listen) in [
        ("cookie.example.com", None),
        ("ftp://cookie.example.com", None),
        ("https://cookie.example.com/?a=b", None),
        ("https://cookie.example.com", Some("7420")),
        ("https://cookie.example.com", Some("127.0.0.1:0")),
    ] {
        let refused = client
            .check_address(AddressCheckParams {
                url: url.into(),
                listen: listen.map(str::to_owned),
            })
            .await;
        assert!(refused.is_err(), "{url} {listen:?}");
    }
}

#[tokio::test]
async fn the_public_port_moves_and_closes_as_the_configuration_applies() {
    let fixture = fixture();
    let client = owner(&fixture).await;
    let (first, second) = (free_address().await, free_address().await);
    assert!(!about_the_port(&listen_on(&client, Some(first)).await));
    assert_eq!(status(first, "/").await, Some(404));

    listen_on(&client, Some(second)).await;
    assert_eq!(status(first, "/").await, None);
    assert_eq!(status(second, "/").await, Some(404));

    // The same port on every interface: the old one lets go of it first.
    let everywhere = SocketAddr::from((Ipv4Addr::UNSPECIFIED, second.port()));
    assert!(!about_the_port(&listen_on(&client, Some(everywhere)).await));
    assert_eq!(status(second, "/").await, Some(404));

    listen_on(&client, None).await;
    assert_eq!(status(second, "/").await, None);
}

#[tokio::test]
async fn a_port_that_cannot_be_opened_is_told_until_it_opens_or_the_key_goes() {
    let fixture = fixture();
    let client = owner(&fixture).await;
    let held = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let address = held.local_addr().unwrap();
    // It still applies.
    assert!(about_the_port(&listen_on(&client, Some(address)).await));
    let config = client.get_config().await.unwrap();
    assert_eq!(config.revision, config.status.applied_revision);
    assert!(about_the_port(&config.status.diagnostics));

    assert!(!about_the_port(&listen_on(&client, None).await));
    assert!(about_the_port(&listen_on(&client, Some(address)).await));
    drop(held);
    assert!(fixture.server.follow_public_listen().await);
    let status_now = client.get_config().await.unwrap().status;
    assert!(!about_the_port(&status_now.diagnostics));
    assert_eq!(status(address, "/").await, Some(404));
}

#[tokio::test]
async fn a_daemon_follows_a_configuration_applied_without_a_client() {
    let fixture = fixture();
    let listener = crate::DaemonListener {
        shared: Arc::clone(&fixture.server.shared),
        server: Arc::default(),
    };
    listener.hand_over(Arc::clone(&fixture.server));
    let address = free_address().await;
    let file = fixture.directory.path().join(".cookie-agent/config.toml");
    let text = std::fs::read_to_string(&file).unwrap();
    std::fs::write(&file, format!("{text}\n[public]\nlisten = \"{address}\"\n")).unwrap();
    fixture.engine.reload_configuration().await.unwrap();
    tokio::time::timeout(WAIT, async {
        while status(address, "/").await.is_none() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the port opens");
    fixture.server.shutdown();
    listener.wait_public().await;
    assert_eq!(status(address, "/").await, None);
}

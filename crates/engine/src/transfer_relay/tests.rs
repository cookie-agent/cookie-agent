use super::*;
use futures_util::poll;

#[tokio::test]
async fn directional_single_use_tickets_and_exact_eof() {
    let broker = RelayBroker::default();
    assert!(matches!(broker.reserve(3, 5), Err(RelayError::Unavailable)));
    let _listener = broker.begin_listening();
    assert!(matches!(
        broker.reserve(6, 5),
        Err(RelayError::SizeMismatch)
    ));
    let transfer = broker.reserve(3, 5).unwrap();
    assert_ne!(transfer.download_ticket(), transfer.upload_ticket());
    assert!(matches!(
        broker.attach_download(transfer.upload_ticket()),
        Err(RelayError::Ticket)
    ));
    for token in [transfer.download_ticket(), transfer.upload_ticket()] {
        assert!(matches!(
            broker.attach_upload(token),
            Err(RelayError::Ticket)
        ));
    }
    let mut ready = std::pin::pin!(transfer.receiver_ready());
    assert!(poll!(&mut ready).is_pending());
    let mut reader = broker.attach_download(transfer.download_ticket()).unwrap();
    assert_eq!(ready.await, Ok(()));
    assert!(matches!(
        broker.attach_download(transfer.download_ticket()),
        Err(RelayError::Ticket)
    ));
    let mut writer = broker.attach_upload(transfer.upload_ticket()).unwrap();
    assert!(matches!(
        broker.attach_upload(transfer.upload_ticket()),
        Err(RelayError::Ticket)
    ));
    let bytes = Bytes::from_static(b"abc");
    writer.forward(bytes.clone()).await.unwrap();
    assert_eq!(transfer.accepted_bytes(), 3);
    assert_eq!(transfer.forwarded_bytes(), 0);
    assert_eq!(reader.next_chunk().await.unwrap(), Some(bytes));
    assert_eq!(transfer.forwarded_bytes(), 3);
    let mut done = std::pin::pin!(transfer.completed());
    assert!(poll!(&mut done).is_pending());
    assert!(poll!(std::pin::pin!(reader.next_chunk())).is_pending());
    writer.finish().unwrap();
    assert!(poll!(&mut done).is_pending());
    assert_eq!(reader.next_chunk().await.unwrap(), None);
    assert_eq!(done.await, Ok(()));
    assert!(matches!(
        broker.attach_download(transfer.download_ticket()),
        Err(RelayError::Ticket)
    ));
}

#[tokio::test]
async fn backpressure_caps_buffer_and_cancel_unblocks_both_legs() {
    let broker = RelayBroker::default();
    let _listener = broker.begin_listening();
    let length = (CHUNK_BYTES * (QUEUE_CHUNKS + 2)) as u64;
    let transfer = broker.reserve(length, length).unwrap();
    let mut reader = broker.attach_download(transfer.download_ticket()).unwrap();
    let mut writer = broker.attach_upload(transfer.upload_ticket()).unwrap();
    let mut write = std::pin::pin!(writer.forward(Bytes::from(vec![1; length as usize])));
    assert!(poll!(&mut write).is_pending());
    assert_eq!(
        transfer.relay.state.lock().unwrap().queue.len(),
        QUEUE_CHUNKS
    );
    assert_eq!(transfer.forwarded_bytes(), 0);
    assert_eq!(
        reader.next_chunk().await.unwrap().unwrap().len(),
        CHUNK_BYTES
    );
    assert!(poll!(&mut write).is_pending());
    assert_eq!(
        transfer.relay.state.lock().unwrap().queue.len(),
        QUEUE_CHUNKS
    );
    assert_eq!(transfer.cancel(), length);
    assert_eq!(transfer.forwarded_bytes(), CHUNK_BYTES as u64);
    assert_eq!(write.await, Err(RelayError::Cancelled));
    assert_eq!(reader.next_chunk().await, Err(RelayError::Cancelled));
    assert_eq!(transfer.completed().await, Err(RelayError::Cancelled));
    assert!(transfer.relay.state.lock().unwrap().queue.is_empty());
}

#[tokio::test]
async fn short_and_overlong_uploads_fail_only_their_own_relay() {
    let broker = RelayBroker::default();
    let _listener = broker.begin_listening();
    let other = broker.reserve(0, 1).unwrap();
    for too_long in [false, true] {
        let transfer = broker.reserve(2, 3).unwrap();
        let mut reader = broker.attach_download(transfer.download_ticket()).unwrap();
        let mut writer = broker.attach_upload(transfer.upload_ticket()).unwrap();
        let failure = if too_long {
            // Fits the overall transfer cap, but not the approved length.
            writer.forward(Bytes::from_static(b"abc")).await
        } else {
            writer.forward(Bytes::from_static(b"a")).await.unwrap();
            writer.finish()
        };
        assert_eq!(failure, Err(RelayError::SizeMismatch));
        assert_eq!(reader.next_chunk().await, Err(RelayError::SizeMismatch));
        assert_eq!(transfer.cancel(), u64::from(!too_long));
        assert_eq!(transfer.failure(), Some(RelayError::SizeMismatch));
    }
    let mut reader = broker.attach_download(other.download_ticket()).unwrap();
    broker
        .attach_upload(other.upload_ticket())
        .unwrap()
        .finish()
        .unwrap();
    assert_eq!(reader.next_chunk().await.unwrap(), None);
    assert_eq!(other.completed().await, Ok(()));
}

#[tokio::test]
async fn slots_and_listener_availability_follow_owned_leases() {
    let broker = RelayBroker::default();
    let listener = broker.begin_listening();
    let second_listener = broker.begin_listening();
    let mut live: Vec<_> = (0..SLOTS).map(|_| broker.reserve(1, 1).unwrap()).collect();
    assert!(matches!(broker.reserve(1, 1), Err(RelayError::Unavailable)));
    drop(live.pop());
    drop(listener);
    let transfer = broker.reserve(1, 1).unwrap();
    let mut reader = broker.attach_download(transfer.download_ticket()).unwrap();
    assert_eq!(transfer.receiver_ready().await, Ok(()));
    drop(second_listener);
    assert_eq!(transfer.completed().await, Err(RelayError::Unavailable));
    assert_eq!(reader.next_chunk().await, Err(RelayError::Unavailable));
    assert!(matches!(broker.reserve(1, 1), Err(RelayError::Unavailable)));
}

#[tokio::test]
async fn either_http_leg_or_the_control_lease_dropping_aborts_the_relay() {
    let broker = RelayBroker::default();
    let _listener = broker.begin_listening();
    for losing_leg in ["control", "upload", "download"] {
        let transfer = broker.reserve(1, 1).unwrap();
        let mut reader = broker.attach_download(transfer.download_ticket()).unwrap();
        let writer = broker.attach_upload(transfer.upload_ticket()).unwrap();
        match losing_leg {
            "control" => {
                drop(transfer);
                assert_eq!(reader.next_chunk().await, Err(RelayError::Cancelled));
                assert_eq!(writer.stopped().await, RelayError::Cancelled);
            }
            "upload" => {
                drop(writer);
                assert_eq!(reader.next_chunk().await, Err(RelayError::Disconnected));
                assert_eq!(transfer.completed().await, Err(RelayError::Disconnected));
                assert_eq!(transfer.cancel(), 0);
            }
            _ => {
                drop(reader);
                assert_eq!(writer.stopped().await, RelayError::Disconnected);
                assert_eq!(transfer.completed().await, Err(RelayError::Disconnected));
                assert_eq!(transfer.cancel(), 0);
            }
        }
    }
}

#[tokio::test(start_paused = true)]
async fn attachment_expires_but_only_idle_active_relays_expire() {
    let broker = RelayBroker::default();
    let _listener = broker.begin_listening();
    let unseen = broker.reserve(1, 1).unwrap();
    let transfer = broker.reserve(1, 1).unwrap();
    let mut reader = broker.attach_download(transfer.download_ticket()).unwrap();
    assert_eq!(transfer.receiver_ready().await, Ok(()));
    tokio::time::advance(ATTACH_TIMEOUT).await;
    assert!(matches!(
        broker.attach_upload(transfer.upload_ticket()),
        Err(RelayError::Ticket)
    ));
    assert_eq!(reader.next_chunk().await, Err(RelayError::TimedOut));
    assert_eq!(unseen.receiver_ready().await, Err(RelayError::TimedOut));

    let active = broker.reserve(2, 2).unwrap();
    let mut reader = broker.attach_download(active.download_ticket()).unwrap();
    let mut writer = broker.attach_upload(active.upload_ticket()).unwrap();
    let interval = IDLE_TIMEOUT - Duration::from_secs(1);
    for _ in 0..2 {
        tokio::time::advance(interval).await;
        writer.forward(Bytes::from_static(b"a")).await.unwrap();
        assert_eq!(
            reader.next_chunk().await.unwrap(),
            Some(Bytes::from_static(b"a"))
        );
    }
    // A sender that has supplied the approved bytes but hasn't sent EOF
    // cannot leave the GET waiting forever.
    tokio::time::advance(IDLE_TIMEOUT).await;
    assert_eq!(active.completed().await, Err(RelayError::TimedOut));
    assert_eq!(writer.stopped().await, RelayError::TimedOut);
}

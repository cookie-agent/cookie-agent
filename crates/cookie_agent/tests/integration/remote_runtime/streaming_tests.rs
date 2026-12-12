use super::{streaming_fixture::Pair, *};
use sha2::{Digest, Sha256};

const PAYLOAD_MARKER: &[u8] = b"independent runtime file payload: not a daemon artifact";

fn payload() -> Vec<u8> {
    // Well above the HTTP cutoff and long enough to interrupt well
    // before EOF. A varying suffix makes truncation/repetition observable.
    let mut data = vec![0; 16 * 1024 * 1024];
    for (i, block) in data.as_chunks_mut::<4096>().0.iter_mut().enumerate() {
        block[..PAYLOAD_MARKER.len()].copy_from_slice(PAYLOAD_MARKER);
        block[PAYLOAD_MARKER.len()..][..8].copy_from_slice(&(i as u64).to_le_bytes());
    }
    data
}

#[tokio::test]
async fn transfer_streams_large_files_once_and_keeps_small_files_on_chunks() {
    let pair = Pair::start().await;
    let data = payload();
    let digest = format!("{:x}", Sha256::digest(&data));
    fs::write(pair.source_dir.join("large"), &data).unwrap();
    fs::write(pair.destination_dir.join("large"), b"previous").unwrap();
    fs::write(pair.source_dir.join("small"), b"a small file").unwrap();

    pair.copy("large", "large", false).await;
    assert_eq!(pair.http_legs(), (0, 0));
    assert_eq!(
        fs::read(pair.destination_dir.join("large")).unwrap(),
        b"previous"
    );

    let result = pair.copy("large", "large", true).await;
    assert!(
        result.contains(&digest),
        "tool result did not report the file digest"
    );
    assert_eq!(pair.http_legs(), (1, 1));
    assert_eq!(fs::read(pair.destination_dir.join("large")).unwrap(), data);
    assert!(files_holding(&pair.fixture.root.path().join("data"), PAYLOAD_MARKER).is_empty());

    pair.copy("small", "small", false).await;
    assert_eq!(pair.http_legs(), (1, 1));
    assert_eq!(
        fs::read(pair.destination_dir.join("small")).unwrap(),
        b"a small file"
    );

    let args = serde_json::json!({
        "from": {"machine": &pair.source_machine, "path": "large"},
        "to": {"machine": &pair.source_machine, "path": "local-copy"},
    });
    pair.fixture.model.enqueue(tool_call("transfer", &args));
    pair.fixture.model.enqueue(final_answer("done"));
    pair.fixture.run(pair.session, "copy on one machine").await;
    assert_eq!(pair.http_legs(), (1, 1));
    assert_eq!(fs::read(pair.source_dir.join("local-copy")).unwrap(), data);
    // The selection boundary is inclusive. Both copies must still publish
    // the exact contents; below the cutoff neither HTTP leg should start.
    for (size, name, legs) in [
        (1024 * 1024 - 1, "below", (1, 1)),
        (1024 * 1024, "at", (2, 2)),
    ] {
        fs::write(pair.source_dir.join(name), &data[..size]).unwrap();
        pair.copy(name, name, false).await;
        assert_eq!(pair.http_legs(), legs);
        assert_eq!(
            fs::read(pair.destination_dir.join(name)).unwrap(),
            data[..size]
        );
    }
    pair.shutdown().await;
}

#[tokio::test]
async fn transfer_falls_back_when_receiver_cannot_attach_without_starting_upload() {
    let pair = Pair::start().await;
    let data = payload();
    let digest = format!("{:x}", Sha256::digest(&data));
    fs::write(pair.source_dir.join("large"), &data).unwrap();
    pair.fail_next_get();
    let result = pair.copy("large", "copy", false).await;
    assert!(
        result.contains(&digest),
        "the chunk fallback did not finish"
    );
    assert_eq!(pair.http_legs(), (0, 1));
    assert_eq!(fs::read(pair.destination_dir.join("copy")).unwrap(), data);
    pair.shutdown().await;
}

#[tokio::test]
async fn transfer_interrupts_after_bytes_without_retrying_or_publishing_partial_file() {
    let pair = Pair::start().await;
    let data = payload();
    let digest = format!("{:x}", Sha256::digest(&data));
    fs::write(pair.source_dir.join("large"), &data).unwrap();
    fs::write(pair.destination_dir.join("copy"), b"previous").unwrap();
    pair.interrupt_next_upload();
    let result = pair.copy("large", "copy", true).await;
    assert!(
        !result.contains(&digest),
        "interrupted transfer reported success"
    );
    assert_eq!(pair.http_legs(), (1, 1));
    assert_eq!(
        fs::read(pair.destination_dir.join("copy")).unwrap(),
        b"previous"
    );
    eventually(
        WAIT,
        "interrupted transfer removed the partial file",
        || fs::read_dir(&pair.destination_dir).unwrap().count() == 1,
    )
    .await;

    let result = pair.copy("large", "next", false).await;
    assert!(result.contains(&digest), "a later transfer was affected");
    assert_eq!(pair.http_legs(), (2, 2));
    assert_eq!(fs::read(pair.destination_dir.join("next")).unwrap(), data);
    pair.shutdown().await;
}

#[tokio::test]
async fn concurrent_transfers_write_before_eof_without_blocking_another_chat() {
    let pair = Pair::start().await;
    let second_session = pair.new_session().await;
    let chat_session = pair.new_session().await;
    let first_data = payload();
    let mut second_data = first_data.clone();
    second_data[0] ^= 0xff;
    fs::write(pair.source_dir.join("first"), &first_data).unwrap();
    fs::write(pair.source_dir.join("second"), &second_data).unwrap();

    {
        let paused = pair.pause_uploads();
        pair.enqueue_copy("first", "first-copy", false);
        let first = pair.fixture.run(pair.session, "transfer first");
        let second = pair.fixture.run(second_session, "transfer second");
        tokio::pin!(first, second);

        // The model endpoint scripts responses in FIFO order. Stage each run
        // only once its predecessor has used its first reply and hit the PUT
        // gate, so neither transfer can consume the other run's reply.
        let while_paused = Duration::from_secs(20); // under the relay idle limit
        tokio::time::timeout(while_paused, async {
            tokio::select! {
                outcome = &mut first => panic!("first transfer ended before its pause: {outcome:?}"),
                () = paused.wait_for(1) => {},
            }
            pair.enqueue_copy("second", "second-copy", false);
            tokio::select! {
                outcome = &mut first => panic!("first transfer ended while paused: {outcome:?}"),
                outcome = &mut second => panic!("second transfer ended before its pause: {outcome:?}"),
                () = paused.wait_for(2) => {},
            }
            assert_eq!(pair.http_legs(), (2, 2));
            // Data reached both destination temporary files even though the
            // proxy is holding their PUTs open. Neither final name is visible.
            eventually(while_paused, "both unfinished copies wrote file bytes", || {
                fs::read_dir(&pair.destination_dir).unwrap().filter_map(Result::ok).filter(|entry| {
                    entry.metadata().is_ok_and(|metadata| {
                        metadata.is_file() && (1..first_data.len() as u64).contains(&metadata.len())
                    })
                }).count() == 2
            }).await;
            assert!(!pair.destination_dir.join("first-copy").exists());
            assert!(!pair.destination_dir.join("second-copy").exists());

            pair.fixture.model.enqueue(final_answer("chat completed while uploads paused"));
            assert_completed(pair.fixture.run(chat_session, "independent chat").await);
            assert!(!pair.destination_dir.join("first-copy").exists());
            assert!(!pair.destination_dir.join("second-copy").exists());
        }).await.expect("chat and both paused transfers stay responsive");

        pair.fixture.model.enqueue(final_answer("done"));
        pair.fixture.model.enqueue(final_answer("done"));
        drop(paused);
        let (first, second) = tokio::join!(first, second);
        assert_completed(first);
        assert_completed(second);
    }

    assert_eq!(pair.http_legs(), (2, 2));
    assert_eq!(
        fs::read(pair.destination_dir.join("first-copy")).unwrap(),
        first_data
    );
    assert_eq!(
        fs::read(pair.destination_dir.join("second-copy")).unwrap(),
        second_data
    );
    pair.shutdown().await;
}

fn assert_completed(outcome: EventPayload) {
    assert!(
        matches!(
            outcome,
            EventPayload::RunFinished {
                outcome: cookie_agent_protocol::Open::Known(
                    cookie_agent_protocol::RunOutcome::Completed { .. }
                )
            }
        ),
        "{outcome:?}"
    );
}

#[tokio::test]
async fn transfer_reports_unknown_when_a_real_commit_reply_is_lost() {
    let (pair, fault) = Pair::with_lost_commit_ack().await;
    let data = payload();
    fs::write(pair.source_dir.join("large"), &data).unwrap();
    let destination = pair.destination_dir.join("copy");
    let lose_reply = async {
        let timeout = Duration::from_secs(20);
        tokio::time::timeout(timeout, fault.wait_until_withholding())
            .await
            .expect("daemon sent the commit request to the destination runtime");
        eventually(timeout, "destination published before disconnect", || {
            destination.is_file()
        })
        .await;
        fault.sever_control_connection();
    };
    let (_, mut events) = pair
        .fixture
        .engine
        .subscribe(pair.session, None)
        .await
        .unwrap();
    let tool_result = async {
        while let Some(message) = events.recv().await {
            if let EventSubscriptionMessage::Event { event } = message
                && let EventPayload::ToolCallTerminated { termination } = &event.payload
            {
                return termination.clone();
            }
        }
        panic!("no recorded transfer result after losing the commit reply");
    };
    pair.enqueue_copy("large", "copy", false);
    pair.fixture.model.enqueue(final_answer("done"));
    let (_, (), termination) = tokio::join!(
        pair.fixture.run(pair.session, "try the transfer"),
        lose_reply,
        tokio::time::timeout(WAIT, tool_result),
    );
    let termination = termination.unwrap();
    assert_eq!(
        termination.outcome,
        cookie_agent_protocol::ToolTerminationOutcome::Failed
    );
    assert!(
        termination
            .error
            .unwrap()
            .message
            .as_str()
            .contains("outcome is unknown"),
        "the caller must not be told the copy failed before publication"
    );
    assert_eq!(fs::read(destination).unwrap(), data);
    assert_eq!(fault.commit_attempts(), 1);
    assert_eq!(pair.http_legs(), (1, 1));
    pair.shutdown().await;
}

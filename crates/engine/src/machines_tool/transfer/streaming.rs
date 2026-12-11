//! Control plane of the large-file HTTP relay. The runtimes use the same
//! open file handles as the chunk relay; neither HTTP leg names a path.

use std::time::Duration;

use cookie_agent_protocol::{
    Sha256Digest,
    errors::FS_CONFLICT,
    runtime_protocol::{FsKind, FsStreamSummary, FsWritten},
};
use cookie_agent_runtime_api::{ToolExecutionContext, rpc::RpcError};
use tokio_util::sync::CancellationToken;

use super::{Held, Moved, PROGRESS_EVERY, SourceEnd, TransferExecutor};
use crate::{
    runtimes::FsHttpFault,
    transfer_relay::{RelayError, RelayTransfer},
};

/// Internal tuning cutoff; see the measurements in streaming-file-transfers.md.
const HTTP_TRANSFER_MIN_BYTES: u64 = 1024 * 1024;
/// No file bytes reached the relay: resolving abandoned legs only has to
/// release/restore their handles, not flush any destination data.
const FALLBACK_SETTLE_TIMEOUT: Duration = Duration::from_secs(5);
const STOPPED: &str = "the transfer was stopped";

#[derive(Debug, thiserror::Error)]
enum StreamFailure {
    #[error(transparent)]
    Relay(#[from] RelayError),
    #[error(transparent)]
    Leg(#[from] FsHttpFault),
    #[error("{}", STOPPED)]
    Stopped,
    #[error("the transfer lost a runtime control connection: {0}")]
    Disconnected(String),
}

fn route_unavailable(error: RelayError) -> bool {
    matches!(
        error,
        RelayError::Unavailable | RelayError::TimedOut | RelayError::Disconnected
    )
}

fn may_fallback(failure: &StreamFailure, accepted: u64, relay_failure: Option<RelayError>) -> bool {
    accepted == 0
        && relay_failure
            .is_none_or(|error| error == RelayError::Cancelled || route_unavailable(error))
        && match failure {
            StreamFailure::Leg(FsHttpFault::Unavailable(_)) => true,
            StreamFailure::Relay(error) => route_unavailable(*error),
            _ => false,
        }
}

impl TransferExecutor {
    pub(super) fn http_size(&self) -> Option<u64> {
        let SourceEnd::Machine(source) = &self.source else {
            return None;
        };
        if self.same_runtime
            || source.prepared.kind != Some(FsKind::File)
            || !source.route.client.fs_http_transfer()
            || !self.destination.route.client.fs_http_transfer()
        {
            return None;
        }
        source
            .prepared
            .size
            .filter(|size| *size >= HTTP_TRANSFER_MIN_BYTES)
    }

    /// `Ok(None)` means the same handles may now be used by the chunk relay.
    pub(super) async fn stream(
        &self,
        context: &ToolExecutionContext,
        reader: &Held,
        writer: &mut Held,
        size: u64,
        moved: &mut Moved,
    ) -> Result<Option<FsWritten>, String> {
        let relay = match self
            .engine
            .transfer_relay()
            .reserve(size, self.limit.unwrap_or(size))
        {
            Ok(relay) => relay,
            Err(RelayError::Unavailable) => return Ok(None),
            Err(error) => return Err(error.to_string()),
        };
        let report = async {
            let mut bytes = 0;
            loop {
                tokio::time::sleep(PROGRESS_EVERY).await;
                let forwarded = relay.forwarded_bytes();
                if forwarded > bytes {
                    bytes = forwarded;
                    self.progress(context, bytes, Some(size)).await;
                }
            }
        };
        let transfer = stream_file(&relay, reader, writer, &context.cancellation);
        // Progress must not block the relay if the UI's sink stops draining.
        let summaries = tokio::select! {
            result = transfer => result,
            () = report => unreachable!("the progress loop does not end"),
        };
        moved.bytes = relay.forwarded_bytes();
        let Some((source, received)) = summaries? else {
            return Ok(None);
        };
        if received != size || relay.accepted_bytes() != size || moved.bytes != size {
            return Err("the streamed counts do not match the approved file length".into());
        }
        commit_file(context, writer, size, source).await.map(Some)
    }
}

pub(super) async fn commit_file(
    context: &ToolExecutionContext,
    writer: &mut Held,
    size: u64,
    source: FsStreamSummary,
) -> Result<FsWritten, String> {
    if source.bytes != size || source.files != 1 || source.skipped != 0 {
        return Err("the source summary does not match the approved file length".into());
    }
    if Sha256Digest::new(source.sha256.clone()).is_err() {
        return Err("the source did not report a valid SHA-256 digest".into());
    }
    // The destination checks its own independently computed hash against
    // the source hash before publishing. Keep the handle armed until we
    // have a reply so an interrupted commit also gets an fs/close.
    let written = await_commit(
        &context.cancellation,
        writer
            .client
            .fs_write_commit_rpc(writer.id, source.sha256.clone()),
        size,
        &source.sha256,
    )
    .await?;
    writer.spend();
    Ok(written)
}

async fn stream_file(
    relay: &RelayTransfer,
    reader: &Held,
    writer: &Held,
    cancellation: &CancellationToken,
) -> Result<Option<(FsStreamSummary, u64)>, String> {
    let download = writer
        .client
        .fs_write_http(writer.id, relay.download_ticket().to_owned());
    let upload = async {
        // GET must be attached, not merely requested, before PUT can start.
        relay.receiver_ready().await?;
        Ok::<_, StreamFailure>(
            reader
                .client
                .fs_read_http(reader.id, relay.upload_ticket().to_owned())
                .await?,
        )
    };
    let broker = relay.completed();
    let source_closed = reader.client.closed();
    let destination_closed = writer.client.closed();
    tokio::pin!(download, upload, broker, source_closed, destination_closed);
    let mut sent = None;
    let mut received = None;
    let mut complete = false;
    let (mut upload_done, mut download_done) = (false, false);
    let failure = loop {
        if complete && sent.is_some() && received.is_some() {
            return Ok(sent.zip(received));
        }
        tokio::select! {
            biased;
            () = cancellation.cancelled() => break StreamFailure::Stopped,
            reason = &mut source_closed => break StreamFailure::Disconnected(reason),
            reason = &mut destination_closed => break StreamFailure::Disconnected(reason),
            result = &mut download, if !download_done => {
                download_done = true;
                match result {
                    Ok(summary) => received = Some(summary.bytes),
                    Err(error) => break error.into(),
                }
            }
            result = &mut upload, if !upload_done => {
                upload_done = true;
                match result {
                    Ok(summary) => sent = Some(summary),
                    Err(error) => break error,
                }
            }
            result = &mut broker, if !complete => {
                if let Err(error) = result {
                    break error.into();
                }
                // The broker has handed off the bytes, not necessarily
                // flushed the destination. Each runtime bounds its own idle
                // time; don't impose a wall-clock limit on that flush/drain.
                complete = true;
            }
        }
    };

    // Freeze the relay before looking at its byte count. Looking first could
    // race PUT and incorrectly resend data that the HTTP path accepted.
    let accepted = relay.cancel();
    let relay_failure = relay.failure();
    if !may_fallback(&failure, accepted, relay_failure) {
        return Err(match relay_failure {
            Some(error @ (RelayError::SizeMismatch | RelayError::Ticket)) => error.to_string(),
            _ => failure.to_string(),
        });
    }

    // A clean broker is not enough: the source may have read ahead of PUT,
    // and the RPCs may still own the handles. Only reuse them after each
    // started leg confirms it left its handle clean, under the original
    // approval. In particular, never open new routes for the fallback.
    let settle = async {
        let send_clean = async {
            if upload_done {
                return sent
                    .is_none()
                    .then_some(())
                    .ok_or_else(|| "the sender completed".to_owned());
            }
            match upload.await {
                // A relay error here came from receiver_ready: PUT was never started.
                Err(StreamFailure::Relay(_) | StreamFailure::Leg(FsHttpFault::Unavailable(_))) => {
                    Ok(())
                }
                Err(error) => Err(error.to_string()),
                Ok(_) => Err("the sender completed".into()),
            }
        };
        let receive_clean = async {
            if download_done {
                return received
                    .is_none()
                    .then_some(())
                    .ok_or_else(|| "the receiver completed".to_owned());
            }
            match download.await {
                Err(FsHttpFault::Unavailable(_)) => Ok(()),
                Err(error) => Err(error.to_string()),
                Ok(_) => Err("the receiver completed".into()),
            }
        };
        tokio::try_join!(send_clean, receive_clean)
    };
    tokio::select! {
        biased;
        () = cancellation.cancelled() => Err(STOPPED.into()),
        reason = source_closed => Err(StreamFailure::Disconnected(reason).to_string()),
        reason = destination_closed => Err(StreamFailure::Disconnected(reason).to_string()),
        clean = tokio::time::timeout(FALLBACK_SETTLE_TIMEOUT, settle) => match clean {
            Ok(Ok(((), ()))) => Ok(None),
            Ok(Err(reason)) => Err(format!("{failure}; cannot reuse the file handles: {reason}")),
            Err(_) => Err(format!("{failure}; timed out waiting for the HTTP legs to release the file handles")),
        },
    }
}

fn unknown_outcome(reason: impl std::fmt::Display) -> String {
    format!(
        "the destination commit outcome is unknown ({reason}); check the destination before retrying"
    )
}

/// No retry once commit may have been sent, even if the control connection
/// went away or the caller stopped waiting before receiving an answer.
async fn await_commit(
    cancellation: &CancellationToken,
    commit: impl Future<Output = Result<FsWritten, RpcError>>,
    size: u64,
    sha256: &str,
) -> Result<FsWritten, String> {
    if cancellation.is_cancelled() {
        return Err(STOPPED.into());
    }
    let written = tokio::select! {
        biased;
        reply = commit => reply.map_err(|error| {
            // Typed conflict is checked before publication. Generic errors
            // may instead come from the publish itself (e.g. after linking
            // the final name but failing to unlink the partial).
            if error.data_code() == Some(FS_CONFLICT.code) {
                error.to_string()
            } else {
                unknown_outcome(error)
            }
        })?,
        () = cancellation.cancelled() => return Err(unknown_outcome(STOPPED)),
    };
    if written.bytes != size
        || written.files != 1
        || written.skipped != 0
        || written.sha256 != sha256
    {
        return Err(unknown_outcome(
            "the commit reply does not match the verified file",
        ));
    }
    Ok(written)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fallback_requires_unavailability_and_zero_relay_acceptance() {
        let unavailable = StreamFailure::Leg(FsHttpFault::Unavailable("no listener".into()));
        assert!(may_fallback(&unavailable, 0, Some(RelayError::Cancelled)));
        assert!(!may_fallback(&unavailable, 1, Some(RelayError::Cancelled)));
        assert!(!may_fallback(
            &unavailable,
            0,
            Some(RelayError::SizeMismatch)
        ));
        assert!(!may_fallback(&unavailable, 0, Some(RelayError::Ticket)));
        let rejected = StreamFailure::Leg(FsHttpFault::Other("permission refused".into()));
        assert!(!may_fallback(&rejected, 0, Some(RelayError::Cancelled)));
        assert!(!may_fallback(
            &StreamFailure::Stopped,
            0,
            Some(RelayError::Cancelled)
        ));
        let closed = StreamFailure::Disconnected("lost WebSocket".into());
        assert!(!may_fallback(&closed, 0, Some(RelayError::Disconnected)));
        let timed_out = StreamFailure::Relay(RelayError::TimedOut);
        assert!(may_fallback(&timed_out, 0, Some(RelayError::TimedOut)));
        assert!(!may_fallback(&timed_out, 1, Some(RelayError::TimedOut)));
    }

    #[tokio::test]
    async fn a_commit_acknowledgement_must_match_the_verified_file() {
        let cancellation = CancellationToken::new();
        let written = || FsWritten {
            path: "file".into(),
            bytes: 8,
            files: 1,
            sha256: "digest".into(),
            skipped: 0,
        };
        assert!(
            await_commit(&cancellation, async { Ok(written()) }, 8, "digest")
                .await
                .is_ok()
        );
        for (size, sha256) in [(7, "digest"), (8, "other")] {
            let error = await_commit(&cancellation, async { Ok(written()) }, size, sha256)
                .await
                .unwrap_err();
            assert!(error.contains("outcome is unknown"));
        }
    }

    #[tokio::test]
    async fn lost_acknowledgement_after_publication_has_unknown_outcome() {
        let root = tempfile::tempdir().unwrap();
        let destination = root.path().join("published");
        let cancellation = CancellationToken::new();
        let mut attempts = 0;
        let commit = async {
            attempts += 1;
            std::fs::write(&destination, b"verified").unwrap();
            Err(RpcError::Closed("reply lost".into()))
        };
        let error = await_commit(&cancellation, commit, 8, "digest")
            .await
            .unwrap_err();
        assert!(error.contains("outcome is unknown"));
        assert_eq!(attempts, 1);
        assert_eq!(std::fs::read(destination).unwrap(), b"verified");
    }

    #[tokio::test]
    async fn cancellation_does_not_send_an_unstarted_commit_or_retry_an_in_flight_commit() {
        let cancellation = CancellationToken::new();
        cancellation.cancel();
        let commit = async { panic!("cancelled before commit was sent") };
        let error = await_commit(&cancellation, commit, 1, "digest")
            .await
            .unwrap_err();
        assert!(!error.contains("outcome is unknown"));

        let cancellation = CancellationToken::new();
        let mut attempts = 0;
        let commit = async {
            attempts += 1;
            cancellation.cancel();
            std::future::pending().await
        };
        let error = await_commit(&cancellation, commit, 1, "digest")
            .await
            .unwrap_err();
        assert!(error.contains("outcome is unknown"));
        assert_eq!(attempts, 1);
    }
}

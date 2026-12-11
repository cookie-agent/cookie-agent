use cookie_agent_protocol::{ArtifactReadTarget, SessionId, Sha256Digest, ToolOutputManifest};

use std::{
    fs::File,
    io::{self, Read as _, Seek as _, SeekFrom, Write as _},
    sync::Arc,
};

use sha2::{Digest as _, Sha256};
use tokio_util::sync::CancellationToken;

use crate::runtime::{
    Engine,
    artifacts::{ArtifactRouter, ArtifactStore, MAX_TRANSITIVE_ARTIFACT_BYTES},
    blocking_io,
    stream_pages::{StreamInput, StreamPages, not_stored, read_stream_pages},
};
use cookie_agent_runtime_api::{
    ArtifactReadPage,
    text_tools::{LineRequest, MAX_PAGE_BYTES},
};

use crate::ToolError;

impl Engine {
    /// Read an artifact, or one stream of a named-stream manifest, as
    /// `session` sees it: only content stored in that session's own tree
    /// resolves (tree-local D1). No ownership lookup is made. This synchronous
    /// API blocks; async tool executors use
    /// [`crate::ToolExecutionContext::read_artifact`].
    ///
    /// The page is the lines `request` asks for, numbered from 1 as `read`
    /// numbers a file's ([`cookie_agent_runtime_api::text_tools`]).
    pub fn read_artifact(
        &self,
        session: SessionId,
        artifact: &str,
        stream: Option<&str>,
        request: LineRequest,
    ) -> Result<ArtifactReadPage, ToolError> {
        let target = ArtifactReadTarget::parse(artifact, stream).map_err(ToolError::execution)?;
        read_artifact(&self.inner.artifacts, session, &target, request)
    }
}

pub(crate) fn read_artifact(
    store: &ArtifactRouter,
    session: SessionId,
    target: &ArtifactReadTarget,
    request: LineRequest,
) -> Result<ArtifactReadPage, ToolError> {
    let (digest, source) = target_digest(store, session, target)?;
    let window = request
        .resolve_with(|| store.count_lines(session, digest.as_str()))
        .map_err(read_error)?;
    let page = store
        .read_numbered(session, digest.as_str(), window, MAX_PAGE_BYTES)
        .map_err(read_error)?;
    page.check_in_range(&shown(target))?;
    Ok(ArtifactReadPage { page, source })
}

/// The blob `target` names: the artifact itself, or the blob of its named
/// stream; and where the read came from, as a result names it.
fn target_digest(
    store: &ArtifactRouter,
    session: SessionId,
    target: &ArtifactReadTarget,
) -> Result<(cookie_agent_protocol::Sha256Digest, String), ToolError> {
    Ok(if let Some(name) = &target.stream {
        let page = store
            .read_paged(session, target.digest.as_str(), 0, 1)
            .map_err(read_error)?;
        let manifest: ToolOutputManifest = serde_json::from_str(&page.content)
            .map_err(|_| ToolError::execution("artifact is not a named-stream manifest"))?;
        manifest.validate().map_err(ToolError::execution)?;
        let stream = manifest
            .streams
            .into_iter()
            .find(|stream| stream.name.as_ref() == Some(name))
            .ok_or_else(|| {
                ToolError::execution(format!("artifact has no declared stream {name}"))
            })?;
        let digest = stream.sha256.ok_or_else(|| {
            ToolError::execution(format!(
                "stream {name} fit its preview: the tool result already holds all of it"
            ))
        })?;
        (digest, format!("artifact.{name}"))
    } else {
        (target.digest.clone(), "artifact".into())
    })
}

/// A validated named-stream manifest, if the blob is one. Like the other
/// manifest readers, bound the probe so ordinary files don't have to fit in
/// memory. The engine's serialized manifests are much smaller than this.
fn stream_manifest(
    tree: &ArtifactStore,
    digest: &str,
) -> Result<Option<ToolOutputManifest>, ToolError> {
    let bytes = tree
        .read_small_verified_blob(digest, MAX_TRANSITIVE_ARTIFACT_BYTES)
        .map_err(read_error)?;
    Ok(bytes.and_then(|bytes| {
        let manifest: ToolOutputManifest = serde_json::from_slice(&bytes).ok()?;
        manifest.validate().ok()?;
        Some(manifest)
    }))
}

pub(crate) fn read_manifest_pages(
    store: &ArtifactRouter,
    session: SessionId,
    target: &ArtifactReadTarget,
    request: LineRequest,
    label: &str,
) -> Result<Option<StreamPages>, ToolError> {
    let tree = store.read_store(session).map_err(read_error)?;
    let Some(tree) = tree else { return Ok(None) };
    let Some(manifest) = stream_manifest(&tree, target.digest.as_str())? else {
        return Ok(None);
    };
    let mut inputs = Vec::with_capacity(manifest.streams.len());
    for stream in manifest.streams {
        let total_lines = match &stream.sha256 {
            Some(digest) => store
                .count_lines(session, digest.as_str())
                .map_err(read_error)?,
            None => usize::try_from(stream.line_count).unwrap_or(usize::MAX),
        };
        inputs.push(StreamInput {
            name: stream.name.expect("validated manifest"),
            total_lines,
            source: stream.sha256,
        });
    }
    read_stream_pages(inputs, request, label, |digest, window, budget| {
        store
            .read_numbered(session, digest.as_str(), window, budget)
            .map_err(read_error)
    })
    .map(Some)
}

pub(crate) async fn read_manifest_pages_async(
    store: Arc<ArtifactRouter>,
    session: SessionId,
    target: ArtifactReadTarget,
    request: LineRequest,
) -> Result<Option<StreamPages>, ToolError> {
    blocking_io::run(move || {
        read_manifest_pages(&store, session, &target, request, &shown(&target))
    })
    .await?
}

/// The shortest digest prefix a transfer takes: as many hex digits as a
/// file label shows.
pub(crate) const MIN_ARTIFACT_PREFIX: usize = 8;

/// Checks that `artifact` can name an artifact: its digest, or the first
/// [`MIN_ARTIFACT_PREFIX`] or more lowercase hex digits of it.
pub(crate) fn check_artifact_name(artifact: &str) -> Result<(), String> {
    if artifact.len() < MIN_ARTIFACT_PREFIX
        || artifact.len() > 64
        || !artifact
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(format!(
            "`{artifact}` is no artifact: give its digest, or the first {MIN_ARTIFACT_PREFIX} or \
             more lowercase hex digits of it, as a file label shows them"
        ));
    }
    Ok(())
}

/// The digest of the one artifact of `session`'s tree that `artifact`
/// names: its digest, or a prefix of one that [`check_artifact_name`]
/// takes.
pub(crate) fn resolve_artifact(
    store: &ArtifactRouter,
    session: SessionId,
    artifact: &str,
) -> Result<String, ToolError> {
    check_artifact_name(artifact).map_err(ToolError::execution)?;
    let none = || {
        ToolError::execution(format!(
            "no artifact of this session starts with `{artifact}`"
        ))
    };
    let store_of_tree = store
        .read_store(session)
        .map_err(read_error)?
        .ok_or_else(none)?;
    let mut digests = store_of_tree
        .digests_with_prefix(artifact)
        .map_err(read_error)?;
    match digests.len() {
        0 => Err(none()),
        1 => Ok(digests.remove(0)),
        _ => Err(ToolError::execution(format!(
            "`{artifact}` starts several artifacts of this session: {}; give more digits",
            digests.join(", ")
        ))),
    }
}

/// [`resolve_artifact`] off the async runtime.
pub(crate) async fn resolve_artifact_async(
    store: Arc<ArtifactRouter>,
    session: SessionId,
    artifact: String,
) -> Result<String, ToolError> {
    blocking_io::run(move || resolve_artifact(&store, session, &artifact)).await?
}

/// The source digest and exact wire length, with a read-only plan if the
/// source is a whole named-stream manifest.
pub(crate) fn transfer_source(
    store: &ArtifactRouter,
    session: SessionId,
    artifact: &str,
    stream: Option<&str>,
) -> Result<(String, u64, Option<CombinedStreams>), ToolError> {
    let digest = resolve_artifact(store, session, artifact)?;
    let store_of_tree = store
        .read_store(session)
        .map_err(read_error)?
        .ok_or_else(|| ToolError::execution("the session's artifacts are gone"))?;
    let target = ArtifactReadTarget::parse(&digest, stream).map_err(ToolError::execution)?;
    if stream.is_none()
        && let Some(manifest) = stream_manifest(&store_of_tree, &digest)?
    {
        let combined = CombinedStreams::plan(store_of_tree, manifest).map_err(read_error)?;
        return Ok((digest, combined.size, Some(combined)));
    }
    let (digest, _) = target_digest(store, session, &target)?;
    let length = store_of_tree
        .read_range(digest.as_str(), 0, 0)
        .map_err(read_error)?
        .total_bytes;
    Ok((digest.to_string(), length, None))
}

const EMPTY_STREAM: &[u8] = b"(empty)";

struct StoredStream {
    digest: Sha256Digest,
    size: u64,
    ends_with_newline: bool,
}

enum CombinedBody {
    Stored(StoredStream),
    NotStored(String),
}

struct CombinedSection {
    prefix: String,
    body: CombinedBody,
}

/// Plans the combined layout from file lengths and trailing bytes, without
/// reading the stream bodies or creating any blobs before approval.
pub(crate) struct CombinedStreams {
    tree: Arc<ArtifactStore>,
    sections: Vec<CombinedSection>,
    size: u64,
}

impl CombinedStreams {
    fn plan(tree: Arc<ArtifactStore>, manifest: ToolOutputManifest) -> io::Result<Self> {
        let mut sections = Vec::with_capacity(manifest.streams.len());
        let mut separator = "";
        let mut size = 0u64;
        for stream in manifest.streams {
            let name = stream.name.expect("validated manifest");
            let prefix = format!("{separator}[{name}]\n");
            separator = "\n\n";
            let body = if let Some(digest) = stream.sha256 {
                let mut file = open_stream(&tree, &digest)?;
                let size = file.metadata()?.len();
                let mut last = [0];
                if size != 0 {
                    file.seek(SeekFrom::Start(size - 1))?;
                    file.read_exact(&mut last)?;
                }
                let ends_with_newline = last == *b"\n";
                if ends_with_newline {
                    separator = "\n";
                }
                CombinedBody::Stored(StoredStream {
                    digest,
                    size,
                    ends_with_newline,
                })
            } else {
                CombinedBody::NotStored(not_stored(
                    &name,
                    usize::try_from(stream.line_count).unwrap_or(usize::MAX),
                ))
            };
            let body_size = match &body {
                CombinedBody::Stored(stream) if stream.size == 0 => EMPTY_STREAM.len() as u64,
                CombinedBody::Stored(stream) => stream.size,
                CombinedBody::NotStored(note) => note.len() as u64,
            };
            size = size
                .checked_add(prefix.len() as u64)
                .and_then(|size| size.checked_add(body_size))
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::FileTooLarge,
                        "combined artifact is too large",
                    )
                })?;
            sections.push(CombinedSection { prefix, body });
        }
        Ok(Self {
            tree,
            sections,
            size,
        })
    }

    /// Materialize only during execution. The unnamed tempfile is owned by
    /// the transfer and is never published in the artifact tree. Verify each
    /// input as it is copied, before the destination is opened for writing.
    pub(crate) fn spool(
        self,
        cancellation: &CancellationToken,
    ) -> Result<(File, String), ToolError> {
        let spool = || -> io::Result<_> {
            let check_cancelled = || {
                if cancellation.is_cancelled() {
                    Err(io::Error::other("the transfer was stopped"))
                } else {
                    Ok(())
                }
            };
            check_cancelled()?;
            let mut file = tempfile::tempfile()?;
            let mut hash = Sha256::new();
            let mut write = |bytes: &[u8]| -> io::Result<()> {
                file.write_all(bytes)?;
                hash.update(bytes);
                Ok(())
            };
            let mut buffer = vec![0u8; 64 * 1024];
            for section in self.sections {
                check_cancelled()?;
                write(section.prefix.as_bytes())?;
                let stream = match section.body {
                    CombinedBody::Stored(stream) => stream,
                    CombinedBody::NotStored(note) => {
                        write(note.as_bytes())?;
                        continue;
                    }
                };
                let mut source = open_stream(&self.tree, &stream.digest)?;
                let mut source_hash = Sha256::new();
                let mut remaining = stream.size;
                let mut last = 0;
                while remaining != 0 {
                    check_cancelled()?;
                    let length = remaining.min(buffer.len() as u64) as usize;
                    let bytes = &mut buffer[..length];
                    source.read_exact(bytes)?;
                    source_hash.update(&*bytes);
                    write(bytes)?;
                    last = bytes[length - 1];
                    remaining -= length as u64;
                }
                if source.read(&mut buffer[..1])? != 0
                    || (last == b'\n') != stream.ends_with_newline
                    || format!("{:x}", source_hash.finalize()) != stream.digest.as_str()
                {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "artifact content does not match its planned length or digest",
                    ));
                }
                if stream.size == 0 {
                    write(EMPTY_STREAM)?;
                }
            }
            file.rewind()?;
            Ok((file, format!("{:x}", hash.finalize())))
        };
        spool().map_err(read_error)
    }
}

fn open_stream(tree: &ArtifactStore, digest: &Sha256Digest) -> io::Result<File> {
    tree.open_existing(digest.as_str())?
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "artifact missing"))
}

/// `length` bytes of blob `digest` of `session`'s tree from `offset`.
pub(crate) fn read_transfer_chunk(
    store: &ArtifactRouter,
    session: SessionId,
    digest: &str,
    offset: u64,
    length: u64,
) -> Result<Vec<u8>, ToolError> {
    let store = store
        .read_store(session)
        .map_err(read_error)?
        .ok_or_else(|| ToolError::execution("the session's artifacts are gone"))?;
    Ok(store
        .read_range(digest, offset, length)
        .map_err(read_error)?
        .data)
}

/// The artifact as an out-of-range error names it: the start of its
/// digest, and its stream.
fn shown(target: &ArtifactReadTarget) -> String {
    let digest = &target.digest.as_str()[..12];
    match &target.stream {
        Some(stream) => format!("artifact {digest}/{stream}"),
        None => format!("artifact {digest}"),
    }
}

pub(crate) async fn read_artifact_async(
    store: Arc<ArtifactRouter>,
    session: SessionId,
    target: ArtifactReadTarget,
    request: LineRequest,
) -> Result<ArtifactReadPage, ToolError> {
    blocking_io::run(move || read_artifact(&store, session, &target, request)).await?
}

pub(super) fn read_error(error: std::io::Error) -> ToolError {
    match error.kind() {
        std::io::ErrorKind::FileTooLarge => ToolError::resource_limit(error.to_string()),
        // Artifacts are written without fsync, so a crash can lose one a
        // durable event references: say so instead of failing obscurely.
        std::io::ErrorKind::NotFound | std::io::ErrorKind::InvalidData => ToolError::execution(
            format!("output unavailable ({error}): the stored artifact is missing or damaged"),
        ),
        _ => ToolError::execution(error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(digest: &str) -> ArtifactReadTarget {
        ArtifactReadTarget::parse(digest, None).unwrap()
    }

    /// The first line.
    fn line_one() -> LineRequest {
        LineRequest::new(Some(1), Some(1)).unwrap()
    }

    #[tokio::test(flavor = "current_thread")]
    async fn blocked_artifact_verification_leaves_async_tasks_and_other_readers_responsive() {
        let directory = tempfile::tempdir().unwrap();
        let store = ArtifactRouter::open_flat(directory.path().join("artifacts")).unwrap();
        let (_, first) = store.retain(crate::test_session_id(), b"first\n").unwrap();
        let (_, second) = store.retain(crate::test_session_id(), b"second\n").unwrap();
        let (entered, release) =
            blocking_io::gate(store.io_test_hook(), "read", Some(first.clone()));
        let reader = store.clone();
        let blocked = tokio::spawn(async move {
            read_artifact_async(reader, crate::test_session_id(), target(&first), line_one()).await
        });
        tokio::time::timeout(std::time::Duration::from_secs(10), entered)
            .await
            .unwrap()
            .unwrap();
        assert!(!blocked.is_finished());
        assert_eq!(tokio::spawn(async { 7 }).await.unwrap(), 7);
        let other = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            read_artifact_async(store, crate::test_session_id(), target(&second), line_one()),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(other.page.text, "1: second\n");
        assert!(
            !blocked.is_finished(),
            "first reader must remain behind its I/O gate"
        );
        release.send(()).unwrap();
        assert_eq!(blocked.await.unwrap().unwrap().page.text, "1: first\n");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn in_flight_read_does_not_reinsert_a_handle_invalidated_by_a_revert_sweep() {
        let directory = tempfile::tempdir().unwrap();
        let store = ArtifactRouter::open_flat(directory.path().join("artifacts")).unwrap();
        let (_, digest) = store
            .retain(crate::test_session_id(), b"verified\n")
            .unwrap();
        let path = target(&digest);
        read_artifact_async(
            store.clone(),
            crate::test_session_id(),
            path.clone(),
            line_one(),
        )
        .await
        .unwrap();
        let (entered, release) =
            blocking_io::gate(store.io_test_hook(), "read", Some(digest.clone()));
        let reader = store.clone();
        let reading_path = path.clone();
        let reading = tokio::spawn(async move {
            read_artifact_async(reader, crate::test_session_id(), reading_path, line_one()).await
        });
        tokio::time::timeout(std::time::Duration::from_secs(10), entered)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            store
                .collect_reverted(
                    crate::test_session_id(),
                    [digest.clone()].into_iter().collect(),
                    || Ok(Some(std::collections::HashSet::new())),
                )
                .unwrap(),
            1
        );
        release.send(()).unwrap();
        assert_eq!(reading.await.unwrap().unwrap().page.text, "1: verified\n");
        assert!(
            read_artifact_async(store, crate::test_session_id(), path, line_one())
                .await
                .unwrap_err()
                .to_string()
                .contains("artifact missing")
        );
    }

    fn manifest_target(
        store: &ArtifactRouter,
        contents: &[(&str, Option<&str>, u64)],
    ) -> ArtifactReadTarget {
        let session = crate::test_session_id();
        let streams = contents
            .iter()
            .map(|&(name, text, line_count)| {
                let (reference, sha256) = text
                    .map(|text| {
                        let (reference, sha256) = store.retain(session, text.as_bytes()).unwrap();
                        (
                            Some(reference),
                            Some(cookie_agent_protocol::Sha256Digest::new(sha256).unwrap()),
                        )
                    })
                    .unwrap_or_default();
                cookie_agent_protocol::RetainedToolStream {
                    name: Some(name.into()),
                    reference,
                    sha256,
                    byte_length: text.map_or(0, |text| text.len() as u64),
                    line_count,
                    truncated: false,
                    next_offset: None,
                    dropped_bytes: 0,
                }
            })
            .collect();
        let (_, digest) = store
            .retain(
                session,
                &serde_json::to_vec(&ToolOutputManifest { streams }).unwrap(),
            )
            .unwrap();
        target(&digest)
    }

    #[test]
    fn a_manifest_pages_each_stream_but_the_single_page_api_still_reads_the_blob() {
        let directory = tempfile::tempdir().unwrap();
        let store = ArtifactRouter::open_flat(directory.path().join("artifacts")).unwrap();
        let session = crate::test_session_id();
        let target = manifest_target(
            &store,
            &[
                ("stdout", Some("one\ntwo\nthree\n"), 3),
                ("stderr", Some("warning"), 1),
            ],
        );
        let read = |offset, limit| {
            read_manifest_pages(
                &store,
                session,
                &target,
                LineRequest::new(offset, limit).unwrap(),
                "artifact",
            )
            .map(Option::unwrap)
        };
        let full = read(None, None).unwrap();
        assert_eq!(
            full.text,
            "[stdout]\n1: one\n2: two\n3: three\n\n[stderr]\n1: warning\n"
        );
        let last = read(Some(-1), None).unwrap();
        assert_eq!(last.text, "[stdout]\n3: three\n\n[stderr]\n1: warning\n");
        let partial = read(Some(2), Some(1)).unwrap();
        assert!(partial.text.contains("stream=\"stdout\", offset=3"));
        assert!(partial.text.contains("stderr: 1 line, all before offset 2"));
        assert_eq!(
            serde_json::to_value(partial.streams).unwrap(),
            serde_json::json!([
                {"stream":"stdout", "offset":2, "total_lines":3, "next_offset":3},
                {"stream":"stderr", "offset":2, "total_lines":1, "next_offset":null},
            ])
        );
        assert!(
            read(Some(4), None)
                .unwrap_err()
                .message()
                .contains("offset=4 is past the end")
        );
        assert!(
            read_artifact(&store, session, &target, line_one())
                .unwrap()
                .page
                .text
                .starts_with("1: {\"streams\":")
        );
    }

    #[test]
    fn streams_split_the_budget_and_pass_unused_bytes_to_the_next_stream() {
        let directory = tempfile::tempdir().unwrap();
        let store = ArtifactRouter::open_flat(directory.path().join("artifacts")).unwrap();
        let session = crate::test_session_id();
        let large = format!("{}\n", "x".repeat(4200)).repeat(600);
        let target = manifest_target(
            &store,
            &[
                ("first", Some(&large), 600),
                ("middle", Some("small\n"), 1),
                ("last", Some(&large), 600),
            ],
        );
        let page = read_manifest_pages(
            &store,
            session,
            &target,
            LineRequest::new(None, None).unwrap(),
            "artifact",
        )
        .unwrap()
        .unwrap();
        assert!(page.text.contains("[middle]\n1: small"));
        assert!(page.text.contains("line truncated: 104 more bytes"));
        let windows = serde_json::to_value(page.streams).unwrap();
        // The first gets a third; the last gets its third plus the unused
        // space from the small middle stream (and any line rounding).
        assert!(windows[0]["next_offset"].as_u64().unwrap() < 175);
        assert!(windows[2]["next_offset"].as_u64().unwrap() > 300);
        assert!(page.text.len() <= MAX_PAGE_BYTES + 1024);
    }

    #[test]
    fn combined_transfer_preserves_the_stored_bytes_and_notes_legacy_gaps() {
        let directory = tempfile::tempdir().unwrap();
        let store = ArtifactRouter::open_flat(directory.path().join("artifacts")).unwrap();
        let session = crate::test_session_id();
        let tree = store.read_store(session).unwrap().unwrap();
        let stdout = "head\r\n[… 20 bytes not retained]\ntail";
        for stderr in [Some("warn\n"), None] {
            let target = manifest_target(
                &store,
                &[
                    ("stdout", Some(stdout), 3),
                    ("stderr", stderr, 1),
                    ("empty", Some(""), 0),
                ],
            );
            let before = tree.digests_with_prefix("").unwrap();
            let (digest, size, plan) =
                transfer_source(&store, session, &target.digest.as_str()[..8], None).unwrap();
            assert_eq!(digest, target.digest.as_str());
            assert_eq!(tree.digests_with_prefix("").unwrap(), before);
            let (mut scratch, digest) = plan.unwrap().spool(&CancellationToken::new()).unwrap();
            let mut bytes = Vec::new();
            scratch.read_to_end(&mut bytes).unwrap();
            let expected = stderr
                .unwrap_or("[stderr: 1 line, not stored; shown in full in the call's result]");
            let separator = if stderr.is_some() { "\n" } else { "\n\n" };
            let combined =
                format!("[stdout]\n{stdout}\n\n[stderr]\n{expected}{separator}[empty]\n(empty)");
            assert_eq!(bytes, combined.as_bytes());
            assert_eq!(size, combined.len() as u64);
            assert_eq!(digest, format!("{:x}", Sha256::digest(&combined)));
            assert_eq!(tree.digests_with_prefix("").unwrap(), before);
            let (digest, size, plan) =
                transfer_source(&store, session, target.digest.as_str(), Some("stdout")).unwrap();
            assert!(plan.is_none());
            assert_eq!(
                read_transfer_chunk(&store, session, &digest, 0, size).unwrap(),
                stdout.as_bytes()
            );
            if stderr.is_none() {
                let page = read_manifest_pages(&store, session, &target, line_one(), "artifact")
                    .unwrap()
                    .unwrap();
                assert!(page.text.contains(expected));
            }
        }
    }

    #[test]
    fn combined_transfer_spool_refuses_cancellation_and_changed_bytes() {
        let directory = tempfile::tempdir().unwrap();
        let blobs = directory.path().join("artifacts");
        let store = ArtifactRouter::open_flat(blobs.clone()).unwrap();
        let session = crate::test_session_id();
        let target = manifest_target(&store, &[("stdout", Some("original\n"), 1)]);
        let plan = || {
            transfer_source(&store, session, target.digest.as_str(), None)
                .unwrap()
                .2
                .unwrap()
        };
        let cancellation = CancellationToken::new();
        cancellation.cancel();
        assert!(
            plan()
                .spool(&cancellation)
                .unwrap_err()
                .to_string()
                .contains("stopped")
        );

        let planned = plan();
        let digest = format!("{:x}", Sha256::digest(b"original\n"));
        std::fs::write(blobs.join(digest), b"modified\n").unwrap();
        assert!(
            planned
                .spool(&CancellationToken::new())
                .unwrap_err()
                .to_string()
                .contains("missing or damaged")
        );
    }
}

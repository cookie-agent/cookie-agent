//! User media: uploads, artifact reads, leases, admission, and what model
//! history makes of media a model does not accept.

use std::time::{Duration, Instant};

use cookie_agent_protocol::{
    ArtifactRef, ClientRunId, EventOrigin, EventPayload, InputDelivery, Open, RunSelection,
    RunStartParams, SessionId, SessionSubmitInputParams, SessionSubmitInputResult, UserContent,
    UserContentPart,
};
use sha2::{Digest as _, Sha256};

use crate::{EngineError, MediaError};

use super::support::*;
use crate::runtime::artifacts::uploads::UPLOAD_LEASE;

const IMAGE_CAPABILITIES: &str = "input = [\"text\", \"image\"]\noutput = [\"text\"]\ncontext_tokens = 4096\noutput_tokens = 1024\ntool_calling = true\nparallel_tool_calls = true\nstructured_output = false\nreasoning = false\ntemperature = true\ntop_p = true\nseed = false\nnative_replay = \"unsupported\"\nmedia = { image = { mime_types = [\"image/png\"], max_bytes = 20971520, max_count = 1 } }";
const TEXT_CAPABILITIES: &str = "input = [\"text\"]\noutput = [\"text\"]\ncontext_tokens = 4096\noutput_tokens = 1024\ntool_calling = true\nparallel_tool_calls = true\nstructured_output = false\nreasoning = false\ntemperature = true\ntop_p = true\nseed = false\nnative_replay = \"unsupported\"\nmedia = {}";
const PRIMARY: &str = "---\ndescription: Media test agent\nmode: primary\nenabled: true\nmodels:\n  - { model: \"custom.test/group/model\", variant: base }\n  - { model: \"custom.test/group/fallback\", variant: base }\npermissions: {}\n---\nLook at what the user attaches.\n";
const CONNECTION: u64 = 7;

fn media_fixture(endpoint: &str, capabilities: &str) -> (Fixture, RunSelection) {
    custom_fixture_with_capabilities(
        endpoint,
        PRIMARY,
        None,
        None,
        false,
        None,
        None,
        4_096,
        None,
        "anthropic-compatible",
        Some(capabilities),
    )
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0_u32;
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = if crc & 1 == 0 {
                crc >> 1
            } else {
                (crc >> 1) ^ 0xedb8_8320
            };
        }
    }
    !crc
}

fn png_chunk(bytes: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    bytes.extend_from_slice(&u32::try_from(data.len()).unwrap().to_be_bytes());
    let mut checked = kind.to_vec();
    checked.extend_from_slice(data);
    bytes.extend_from_slice(&checked);
    bytes.extend_from_slice(&crc32(&checked).to_be_bytes());
}

/// A structurally complete PNG whose image data is `data_bytes` long; the
/// daemon never decodes pixels.
pub(super) fn png(width: u32, height: u32, data_bytes: usize) -> Vec<u8> {
    let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut header = width.to_be_bytes().to_vec();
    header.extend_from_slice(&height.to_be_bytes());
    header.extend_from_slice(&[8, 6, 0, 0, 0]);
    png_chunk(&mut bytes, b"IHDR", &header);
    let data = (0..data_bytes)
        .map(|index| (index % 251) as u8)
        .collect::<Vec<_>>();
    png_chunk(&mut bytes, b"IDAT", &data);
    png_chunk(&mut bytes, b"IEND", b"");
    bytes
}

fn gif(width: u16, height: u16) -> Vec<u8> {
    let mut bytes = b"GIF89a".to_vec();
    bytes.extend_from_slice(&width.to_le_bytes());
    bytes.extend_from_slice(&height.to_le_bytes());
    bytes.extend_from_slice(&[0, 0, 0, 0x2c, 0, 0, 0, 0]);
    bytes.extend_from_slice(&width.to_le_bytes());
    bytes.extend_from_slice(&height.to_le_bytes());
    bytes.extend_from_slice(&[0, 2, 1, 0, 0, 0x3b]);
    bytes
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// Uploads `bytes` in chunks of at most 1 MiB as `filename`.
async fn upload(
    fixture: &Fixture,
    session: SessionId,
    bytes: &[u8],
    filename: &str,
) -> cookie_agent_protocol::ArtifactUploadFinishResult {
    let id = fixture
        .engine
        .begin_upload(
            CONNECTION,
            session,
            bytes.len() as u64,
            Some(filename.into()),
        )
        .await
        .expect("begin upload");
    for (index, chunk) in bytes.chunks(1024 * 1024).enumerate() {
        fixture
            .engine
            .upload_chunk(
                CONNECTION,
                &id,
                (index * 1024 * 1024) as u64,
                chunk.to_vec(),
            )
            .await
            .expect("upload chunk");
    }
    fixture
        .engine
        .finish_upload(CONNECTION, &id, &digest(bytes))
        .await
        .expect("finish upload")
}

/// Uploads `bytes` as a `file` upload: any file, which a model sees only as
/// its label.
async fn upload_file(
    fixture: &Fixture,
    session: SessionId,
    bytes: &[u8],
    filename: &str,
) -> cookie_agent_protocol::ArtifactUploadFinishResult {
    let id = fixture
        .engine
        .begin_upload_of_kind(
            CONNECTION,
            session,
            bytes.len() as u64,
            Some(filename.into()),
            cookie_agent_protocol::UploadKind::File,
        )
        .await
        .expect("begin upload");
    fixture
        .engine
        .upload_chunk(CONNECTION, &id, 0, bytes.to_vec())
        .await
        .expect("upload chunk");
    fixture
        .engine
        .finish_upload(CONNECTION, &id, &digest(bytes))
        .await
        .expect("finish upload")
}

fn media(error: EngineError) -> MediaError {
    match error {
        EngineError::Media(error) => error,
        other => panic!("expected a media error, got {other:?}"),
    }
}

fn with_file(text: &str, artifact: &ArtifactRef) -> UserContent {
    UserContent::new(vec![
        Open::Known(UserContentPart::Text { text: text.into() }),
        Open::Known(UserContentPart::File {
            artifact: artifact.clone(),
        }),
    ])
    .unwrap()
}

fn origin() -> EventOrigin {
    EventOrigin::new("client:test").unwrap()
}

fn start(
    session: SessionId,
    selection: &RunSelection,
    key: &str,
    content: UserContent,
) -> RunStartParams {
    RunStartParams {
        reset_fallback: false,
        session,
        client_run_id: ClientRunId::new(key).unwrap(),
        selection: selection.clone(),
        content,
    }
}

fn upload_temporaries(fixture: &Fixture) -> Vec<String> {
    walk(fixture._directory.path())
        .into_iter()
        .filter_map(|path| {
            let name = path.file_name()?.to_str()?.to_owned();
            name.starts_with(".upload-").then_some(name)
        })
        .collect()
}

fn walk(directory: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(directory).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            found.extend(walk(&path));
        } else {
            found.push(path);
        }
    }
    found
}

#[tokio::test]
async fn uploads_arrive_in_chunks_and_are_stored_as_their_content_says() {
    let (fixture, selection) = media_fixture("http://127.0.0.1:9/v1", IMAGE_CAPABILITIES);
    let session = fixture.engine.create_session(selection).unwrap();
    let bytes = png(640, 480, 2 * 1024 * 1024 + 4096);
    // The name says JPEG; the content says PNG, and the content wins.
    let finished = upload(&fixture, session.session_id, &bytes, "photo.jpg").await;
    assert_eq!(
        finished.artifact,
        ArtifactRef {
            sha256: digest(&bytes),
            byte_length: bytes.len() as u64,
            media_type: "image/png".into(),
            filename: Some("photo.jpg".into()),
            folder: None,
        }
    );
    let image = finished.image.expect("an image's size");
    assert_eq!((image.width, image.height), (640, 480));
    assert!(
        fixture
            .engine
            .inner
            .artifacts
            .blob_path(session.session_id, &finished.artifact.sha256)
            .is_file()
    );
    assert!(upload_temporaries(&fixture).is_empty());

    // Ranges read back exactly, the last one short.
    let sha256 = &finished.artifact.sha256;
    let total = bytes.len() as u64;
    let (first, length, media_type) = fixture
        .engine
        .read_artifact_range(session.session_id, sha256, None, 0, 1024 * 1024)
        .await
        .unwrap();
    assert_eq!((length, media_type.as_str()), (total, "image/png"));
    assert_eq!(first, bytes[..1024 * 1024]);
    let tail_from = total - 100;
    let (tail, _, _) = fixture
        .engine
        .read_artifact_range(session.session_id, sha256, None, tail_from, 1024 * 1024)
        .await
        .unwrap();
    assert_eq!(tail, bytes[usize::try_from(tail_from).unwrap()..]);
    let (end, _, _) = fixture
        .engine
        .read_artifact_range(session.session_id, sha256, None, total, 10)
        .await
        .unwrap();
    assert!(end.is_empty());
    assert!(matches!(
        media(
            fixture
                .engine
                .read_artifact_range(session.session_id, sha256, None, total + 1, 10)
                .await
                .unwrap_err()
        ),
        MediaError::InvalidRequest(_)
    ));
    assert!(matches!(
        media(
            fixture
                .engine
                .read_artifact_range(session.session_id, sha256, None, 0, 1024 * 1024 + 1)
                .await
                .unwrap_err()
        ),
        MediaError::InvalidRequest(_)
    ));
    assert!(matches!(
        media(
            fixture
                .engine
                .read_artifact_range(session.session_id, &"0".repeat(64), None, 0, 10)
                .await
                .unwrap_err()
        ),
        MediaError::ArtifactNotFound { .. }
    ));
    // A tool's text output reads back as text.
    let (_, text_digest) = fixture
        .engine
        .inner
        .artifacts
        .retain(session.session_id, b"line one\nline two\n")
        .unwrap();
    let (text, _, media_type) = fixture
        .engine
        .read_artifact_range(session.session_id, &text_digest, None, 5, 3)
        .await
        .unwrap();
    assert_eq!(
        (text.as_slice(), media_type.as_str()),
        (&b"one"[..], "text/plain")
    );
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn chunks_must_arrive_in_order_and_fill_the_upload_exactly() {
    let (fixture, selection) = media_fixture("http://127.0.0.1:9/v1", IMAGE_CAPABILITIES);
    let session = fixture.engine.create_session(selection).unwrap();
    let bytes = png(4, 4, 64);
    let engine = &fixture.engine;
    let id = engine
        .begin_upload(CONNECTION, session.session_id, bytes.len() as u64, None)
        .await
        .unwrap();
    let (head, rest) = bytes.split_at(10);
    // A gap is refused, and the upload keeps waiting for the right chunk.
    assert_eq!(
        media(
            engine
                .upload_chunk(CONNECTION, &id, 5, head.to_vec())
                .await
                .unwrap_err()
        ),
        MediaError::OffsetMismatch {
            offset: 5,
            expected_offset: 0
        }
    );
    engine
        .upload_chunk(CONNECTION, &id, 0, head.to_vec())
        .await
        .unwrap();
    // A repeated chunk is out of order too.
    assert_eq!(
        media(
            engine
                .upload_chunk(CONNECTION, &id, 0, head.to_vec())
                .await
                .unwrap_err()
        ),
        MediaError::OffsetMismatch {
            offset: 0,
            expected_offset: 10
        }
    );
    // Finishing early is refused and leaves the upload in progress.
    assert_eq!(
        media(
            engine
                .finish_upload(CONNECTION, &id, &digest(&bytes))
                .await
                .unwrap_err()
        ),
        MediaError::SizeMismatch {
            byte_length: bytes.len() as u64,
            received: 10
        }
    );
    // A chunk past the declared size is refused.
    let mut longer = rest.to_vec();
    longer.push(0);
    assert_eq!(
        media(
            engine
                .upload_chunk(CONNECTION, &id, 10, longer)
                .await
                .unwrap_err()
        ),
        MediaError::SizeMismatch {
            byte_length: bytes.len() as u64,
            received: bytes.len() as u64 + 1
        }
    );
    engine
        .upload_chunk(CONNECTION, &id, 10, rest.to_vec())
        .await
        .unwrap();
    engine
        .finish_upload(CONNECTION, &id, &digest(&bytes))
        .await
        .unwrap();
    // A finished upload is no longer in progress.
    assert_eq!(
        media(
            engine
                .finish_upload(CONNECTION, &id, &digest(&bytes))
                .await
                .unwrap_err()
        ),
        MediaError::UploadNotFound
    );
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn a_digest_mismatch_or_refused_content_drops_the_upload() {
    let (fixture, selection) = media_fixture("http://127.0.0.1:9/v1", IMAGE_CAPABILITIES);
    let session = fixture.engine.create_session(selection).unwrap();
    let engine = &fixture.engine;
    let send = |bytes: Vec<u8>| async move {
        let id = engine
            .begin_upload(CONNECTION, session.session_id, bytes.len() as u64, None)
            .await
            .unwrap();
        engine
            .upload_chunk(CONNECTION, &id, 0, bytes)
            .await
            .unwrap();
        id
    };

    let bytes = png(4, 4, 64);
    let id = send(bytes.clone()).await;
    let MediaError::DigestMismatch { actual } = media(
        engine
            .finish_upload(CONNECTION, &id, &"0".repeat(64))
            .await
            .unwrap_err(),
    ) else {
        panic!("a digest mismatch");
    };
    assert_eq!(actual, digest(&bytes));
    assert_eq!(
        media(
            engine
                .finish_upload(CONNECTION, &id, &digest(&bytes))
                .await
                .unwrap_err()
        ),
        MediaError::UploadNotFound
    );

    // Bytes that are neither a media file nor text.
    let binary = b"\x00\x01\xfe not media".to_vec();
    let id = send(binary.clone()).await;
    assert!(matches!(
        media(engine.finish_upload(CONNECTION, &id, &digest(&binary)).await.unwrap_err()),
        MediaError::TypeUnsupported { media_type, .. } if media_type == "application/octet-stream"
    ));
    let mut torn = png(4, 4, 64);
    torn.truncate(torn.len() - 4);
    let id = send(torn.clone()).await;
    assert!(matches!(
        media(engine.finish_upload(CONNECTION, &id, &digest(&torn)).await.unwrap_err()),
        MediaError::TypeUnsupported { media_type, .. } if media_type == "image/png"
    ));
    let wide = png(20_000, 10, 16);
    let id = send(wide.clone()).await;
    assert_eq!(
        media(
            engine
                .finish_upload(CONNECTION, &id, &digest(&wide))
                .await
                .unwrap_err()
        ),
        MediaError::TooLarge {
            kind: "image".into(),
            byte_length: wide.len() as u64,
            max_bytes: 20 * 1024 * 1024,
            width: Some(20_000),
            height: Some(10),
            max_dimension: Some(16_384),
            max_pixels: Some(16 * 1024 * 1024),
        }
    );
    // Nothing refused was stored, and no temporary file is left behind.
    assert!(upload_temporaries(&fixture).is_empty());
    for refused in [&binary, &torn, &wide] {
        assert!(
            !engine
                .inner
                .artifacts
                .blob_path(session.session_id, &digest(refused))
                .exists()
        );
    }

    // An upload above the largest attachment cap is refused at once.
    assert_eq!(
        media(
            engine
                .begin_upload(CONNECTION, session.session_id, 25 * 1024 * 1024 + 1, None)
                .await
                .unwrap_err()
        ),
        MediaError::TooLarge {
            kind: "file".into(),
            byte_length: 25 * 1024 * 1024 + 1,
            max_bytes: 25 * 1024 * 1024,
            width: None,
            height: None,
            max_dimension: None,
            max_pixels: None,
        }
    );
    assert!(matches!(
        media(
            engine
                .begin_upload(CONNECTION, session.session_id, 10, Some("../x.png".into()))
                .await
                .unwrap_err()
        ),
        MediaError::InvalidRequest(_)
    ));
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn uploads_in_progress_belong_to_their_connection_and_end_with_it() {
    let (fixture, selection) = media_fixture("http://127.0.0.1:9/v1", IMAGE_CAPABILITIES);
    let session = fixture.engine.create_session(selection).unwrap();
    let engine = &fixture.engine;
    let mut ids = Vec::new();
    for _ in 0..crate::MAX_UPLOADS_PER_CONNECTION {
        ids.push(
            engine
                .begin_upload(CONNECTION, session.session_id, 100, None)
                .await
                .unwrap(),
        );
    }
    assert_eq!(
        media(
            engine
                .begin_upload(CONNECTION, session.session_id, 100, None)
                .await
                .unwrap_err()
        ),
        MediaError::TooManyUploads {
            max_uploads: crate::MAX_UPLOADS_PER_CONNECTION
        }
    );
    // Another connection has its own allowance, and cannot touch these.
    let other = engine
        .begin_upload(CONNECTION + 1, session.session_id, 100, None)
        .await
        .unwrap();
    assert_eq!(
        media(
            engine
                .upload_chunk(CONNECTION + 1, &ids[0], 0, vec![1])
                .await
                .unwrap_err()
        ),
        MediaError::UploadNotFound
    );
    assert_eq!(
        media(engine.cancel_upload(CONNECTION + 1, &ids[0]).unwrap_err()),
        MediaError::UploadNotFound
    );
    engine
        .upload_chunk(CONNECTION, &ids[0], 0, vec![1, 2, 3])
        .await
        .unwrap();
    assert_eq!(
        upload_temporaries(&fixture).len(),
        crate::MAX_UPLOADS_PER_CONNECTION + 1
    );
    engine.cancel_upload(CONNECTION, &ids[1]).unwrap();
    assert_eq!(
        upload_temporaries(&fixture).len(),
        crate::MAX_UPLOADS_PER_CONNECTION
    );
    // The connection closes: its uploads and their files go.
    engine.drop_connection_uploads(CONNECTION);
    assert_eq!(upload_temporaries(&fixture).len(), 1);
    assert_eq!(
        media(
            engine
                .upload_chunk(CONNECTION, &ids[0], 3, vec![4])
                .await
                .unwrap_err()
        ),
        MediaError::UploadNotFound
    );
    engine
        .upload_chunk(CONNECTION + 1, &other, 0, vec![1])
        .await
        .unwrap();
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn a_lease_sweep_never_takes_an_upload_an_input_holds_or_references() {
    let (fixture, selection) = media_fixture("http://127.0.0.1:9/v1", IMAGE_CAPABILITIES);
    let session = fixture.engine.create_session(selection.clone()).unwrap();
    let other = fixture.engine.create_session(selection).unwrap().session_id;
    let engine = &fixture.engine;
    let unrelated = upload(&fixture, other, &png(2, 2, 96), "unrelated.png")
        .await
        .artifact;
    let unrelated_path = engine.inner.artifacts.blob_path(other, &unrelated.sha256);
    let bytes = png(4, 4, 64);
    let id = engine
        .begin_upload(CONNECTION, session.session_id, bytes.len() as u64, None)
        .await
        .unwrap();
    engine
        .upload_chunk(CONNECTION, &id, 0, bytes.clone())
        .await
        .unwrap();
    let uploaded = Instant::now();
    let artifact = engine
        .finish_upload_at(CONNECTION, &id, &digest(&bytes), uploaded)
        .unwrap()
        .artifact;
    let path = engine
        .inner
        .artifacts
        .blob_path(session.session_id, &artifact.sha256);
    let expired = uploaded + UPLOAD_LEASE + Duration::from_secs(1);

    // Within its lease the upload stays.
    engine.reap_tree_artifacts(
        session.session_id,
        uploaded + UPLOAD_LEASE - Duration::from_secs(1),
    );
    assert!(path.is_file());
    // An input being admitted holds it past its lease: the sweep that would
    // race the submit leaves it alone.
    let pinned = engine
        .pin_input_artifacts(session.session_id, &[&artifact])
        .unwrap();
    engine.reap_tree_artifacts(session.session_id, expired);
    assert!(path.is_file(), "a pinned upload survives the sweep");
    engine.reap_tree_artifacts(other, expired);
    assert!(
        !unrelated_path.exists(),
        "a pin in another tree does not defer collection"
    );
    // Had the submit failed, the next sweep takes it.
    drop(pinned);
    engine.reap_tree_artifacts(session.session_id, expired);
    assert!(
        !path.exists(),
        "an unreferenced upload goes after its lease"
    );
    // And a submit after the sweep finds it gone instead of naming a blob
    // that no longer exists.
    assert!(matches!(
        media(
            engine
                .pin_input_artifacts(session.session_id, &[&artifact])
                .err()
                .unwrap()
        ),
        MediaError::ArtifactNotFound { .. }
    ));

    // An upload an event references outlives its lease.
    let id = engine
        .begin_upload(CONNECTION, session.session_id, bytes.len() as u64, None)
        .await
        .unwrap();
    engine
        .upload_chunk(CONNECTION, &id, 0, bytes.clone())
        .await
        .unwrap();
    let artifact = engine
        .finish_upload_at(CONNECTION, &id, &digest(&bytes), uploaded)
        .unwrap()
        .artifact;
    engine
        .append(
            session.session_id,
            None,
            origin(),
            EventPayload::UserInputQueued {
                content: with_file("later", &artifact),
                selection: session.creation_selection.clone(),
                client_run_id: ClientRunId::new("queued-with-file").unwrap(),
            },
        )
        .await
        .unwrap();
    engine.reap_tree_artifacts(session.session_id, expired);
    assert!(path.is_file(), "a referenced upload is durable");
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn artifact_candidates_survive_restart_without_loading_tree() {
    let (fixture, selection) = media_fixture("http://127.0.0.1:9/v1", IMAGE_CAPABILITIES);
    let root = fixture
        .engine
        .create_session(selection.clone())
        .unwrap()
        .session_id;
    let abandoned = upload(&fixture, root, &png(4, 4, 64), "abandoned.png")
        .await
        .artifact;
    let queued = upload(&fixture, root, &png(4, 4, 96), "queued.png")
        .await
        .artifact;
    fixture
        .engine
        .append(
            root,
            None,
            origin(),
            EventPayload::UserInputQueued {
                content: with_file("after restart", &queued),
                selection,
                client_run_id: ClientRunId::new("queued-across-restart").unwrap(),
            },
        )
        .await
        .unwrap();
    let abandoned_path = fixture
        .engine
        .inner
        .artifacts
        .blob_path(root, &abandoned.sha256);
    let queued_path = fixture
        .engine
        .inner
        .artifacts
        .blob_path(root, &queued.sha256);
    fixture.engine.shutdown().await;

    let reopened = reopen_engine(&fixture);
    assert!(!reopened.inner.store.is_resident(root));
    assert!(!reopened.inner.store.is_tree_loaded(root));
    assert!(abandoned_path.is_file());
    // One small fixture fits within the janitor's discovery and GC budgets.
    if std::env::var_os("COOKIE_AGENT_RC_TRACE").is_some() {
        eprintln!(
            "RC_BEGIN engine_janitor {}",
            fixture._directory.path().display()
        );
    }
    reopened.sweep_artifact_candidates(Instant::now());
    if std::env::var_os("COOKIE_AGENT_RC_TRACE").is_some() {
        eprintln!("RC_END engine_janitor");
    }
    assert!(
        !abandoned_path.exists(),
        "the restart discovered an abandoned upload"
    );
    assert!(
        queued_path.is_file(),
        "a persisted queue entry is a durable owner"
    );
    assert!(!reopened.inner.store.is_resident(root));
    assert!(!reopened.inner.store.is_tree_loaded(root));
    reopened.shutdown().await;
}

#[tokio::test]
async fn cancelling_an_append_caller_does_not_drop_its_mailbox_handoff() {
    let (fixture, selection) = media_fixture("http://127.0.0.1:9/v1", IMAGE_CAPABILITIES);
    let engine = &fixture.engine;
    let root = engine.create_session(selection.clone()).unwrap().session_id;
    let live = upload(&fixture, root, &png(4, 4, 64), "queued.png")
        .await
        .artifact;
    let abandoned = upload(&fixture, root, &png(4, 4, 96), "abandoned.png")
        .await
        .artifact;
    let (blocked, waiting) = tokio::sync::oneshot::channel();
    let (release, resume) = tokio::sync::oneshot::channel();
    let pausing = engine.clone();
    let blocker = tokio::spawn(async move {
        pausing
            .on_actor_async(root, move |_| async move {
                blocked.send(()).unwrap();
                resume.await.unwrap();
                Ok(())
            })
            .await
            .unwrap();
    });
    waiting.await.unwrap();

    let client_run_id = ClientRunId::new("append-caller-cancelled").unwrap();
    let mut append = Box::pin(engine.append(
        root,
        None,
        origin(),
        EventPayload::UserInputQueued {
            content: with_file("queued", &live),
            selection,
            client_run_id: client_run_id.clone(),
        },
    ));
    // The idle mailbox can accept the command, but the blocked actor cannot
    // reply. Drop the future just as a disconnected caller would.
    assert!(futures_util::poll!(append.as_mut()).is_pending());
    drop(append);
    let expired = Instant::now() + UPLOAD_LEASE;
    engine.reap_tree_artifacts(root, expired);
    let has = |artifact: &ArtifactRef| {
        engine
            .inner
            .artifacts
            .blob_path(root, &artifact.sha256)
            .is_file()
    };
    assert!(
        has(&live) && has(&abandoned),
        "the mailbox command still holds its tree"
    );

    release.send(()).unwrap();
    blocker.await.unwrap();
    engine
        .on_actor_unreconciled(root, |_| Ok(()))
        .await
        .unwrap();
    assert!(
        engine
            .inner
            .store
            .log(root)
            .unwrap()
            .state()
            .queue()
            .entries()
            .iter()
            .any(|entry| entry.client_run_id == client_run_id),
        "the cancelled caller's command committed"
    );
    engine.reap_tree_artifacts(root, expired);
    assert!(has(&live), "the durable owner keeps the former upload");
    assert!(
        !has(&abandoned),
        "the mailbox's hold ended when its command committed"
    );
    engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn queue_precedes_upload_publication_and_tree_delete_serializes_with_finish() {
    use std::sync::{Arc, Mutex};

    let (fixture, selection) = media_fixture("http://127.0.0.1:9/v1", IMAGE_CAPABILITIES);
    let engine = &fixture.engine;
    let root = engine.create_session(selection.clone()).unwrap().session_id;
    let other = engine.create_session(selection).unwrap().session_id;
    let abandoned = upload(&fixture, other, &png(4, 4, 96), "other.png")
        .await
        .artifact;
    let bytes = png(4, 4, 64);
    let sha256 = digest(&bytes);
    let id = engine
        .begin_upload(CONNECTION, root, bytes.len() as u64, None)
        .await
        .unwrap();
    engine
        .upload_chunk(CONNECTION, &id, 0, bytes)
        .await
        .unwrap();
    let blob = engine.inner.artifacts.blob_path(root, &sha256);
    let tree = engine.inner.store.root_dir(root);
    let tip = engine.session_meta(root).unwrap().last_event_seq;
    let (publishing, in_publish) = tokio::sync::oneshot::channel();
    let (deleting, in_delete) = tokio::sync::oneshot::channel();
    let (release, resume) = std::sync::mpsc::channel();
    let hooks = Mutex::new((Some(publishing), Some(deleting), resume));
    engine
        .inner
        .artifacts
        .io_test_hook()
        .set(Arc::new(move |operation, _| {
            match operation {
                "capture_finalize" => {
                    let (reached, resume) = {
                        let mut hooks = hooks.lock().unwrap();
                        // Move the receiver out so the deletion hook need not wait
                        // while the publisher still owns the lease lock.
                        let (_, unused) = std::sync::mpsc::channel();
                        (hooks.0.take(), std::mem::replace(&mut hooks.2, unused))
                    };
                    let _ = reached.unwrap().send(());
                    resume.recv().unwrap();
                }
                "before_delete_leases" => {
                    let _ = hooks.lock().unwrap().1.take().unwrap().send(());
                }
                _ => {}
            }
            Ok(())
        }));
    let publisher = engine.clone();
    let finishing =
        tokio::spawn(async move { publisher.finish_upload(CONNECTION, &id, &sha256).await });
    tokio::time::timeout(Duration::from_secs(10), in_publish)
        .await
        .unwrap()
        .unwrap();
    assert!(!blob.exists(), "finish is gated just before publishing");
    assert!(
        engine
            .inner
            .store
            .discover_artifact_candidate_roots(256)
            .unwrap()
            .contains(&root),
        "the candidate is already durable"
    );
    let deleter = engine.clone();
    let deleting = tokio::spawn(async move { deleter.delete_session(root, tip).await });
    tokio::time::timeout(Duration::from_secs(10), in_delete)
        .await
        .unwrap()
        .unwrap();
    assert!(tree.is_dir(), "delete must wait for the lease handoff");
    let expiry = Instant::now() + UPLOAD_LEASE;
    engine.sweep_artifact_candidates(expiry);
    assert!(
        !engine
            .inner
            .artifacts
            .blob_path(other, &abandoned.sha256)
            .exists(),
        "the unrelated tree still collects"
    );
    release.send(()).unwrap();
    finishing.await.unwrap().unwrap();
    assert_eq!(deleting.await.unwrap().unwrap(), [root]);
    assert!(
        !tree.exists(),
        "the late publication did not recreate a deleted tree"
    );
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn a_leased_folder_holds_transitive_entries_and_an_incomplete_walk_defers_reaping() {
    let (fixture, selection) = media_fixture("http://127.0.0.1:9/v1", IMAGE_CAPABILITIES);
    let engine = &fixture.engine;
    let root = engine.create_session(selection).unwrap().session_id;
    engine.inner.store.persist_buffered_session(root).unwrap();
    let router = &engine.inner.artifacts;
    let content = b"one leaf";
    let (_, leaf) = router.retain(root, content).unwrap();
    let (_, unrelated) = router.retain(root, b"unrelated").unwrap();
    let manifest = |file: &str, sha256: String, bytes: usize| {
        cookie_agent_protocol::FolderManifest::new(
            file.into(),
            vec![cookie_agent_protocol::FolderEntry {
                path: file.into(),
                sha256,
                byte_length: bytes as u64,
                media_type: "application/octet-stream".into(),
            }],
        )
        .unwrap()
        .to_canonical_json()
    };
    let inner = manifest("leaf", leaf.clone(), content.len());
    let (_, nested) = router.retain(root, &inner).unwrap();
    let outer = manifest("nested", nested.clone(), inner.len());
    let id = engine
        .begin_upload_of_kind(
            CONNECTION,
            root,
            outer.len() as u64,
            None,
            cookie_agent_protocol::UploadKind::File,
        )
        .await
        .unwrap();
    let outer_digest = digest(&outer);
    engine
        .upload_chunk(CONNECTION, &id, 0, outer)
        .await
        .unwrap();
    let uploaded = Instant::now();
    engine
        .finish_upload_at(CONNECTION, &id, &outer_digest, uploaded)
        .unwrap();
    engine.reap_tree_artifacts_with_lease_limit(root, uploaded, 2);
    let has = |digest: &str| router.blob_path(root, digest).is_file();
    assert!(
        has(&unrelated),
        "the incomplete lease walk did not authorize any unlink"
    );
    engine.reap_tree_artifacts(root, uploaded);
    assert!(!has(&unrelated));
    assert!(has(&leaf) && has(&nested) && has(&outer_digest));
    engine.reap_tree_artifacts(root, uploaded + UPLOAD_LEASE);
    assert!(!has(&leaf) && !has(&nested) && !has(&outer_digest));
    engine.shutdown().await;
}

#[tokio::test]
async fn identical_tool_and_upload_bytes_keep_their_owner_in_both_orders() {
    let (fixture, selection) = media_fixture("http://127.0.0.1:9/v1", IMAGE_CAPABILITIES);
    let engine = &fixture.engine;
    for upload_first in [false, true] {
        let root = engine.create_session(selection.clone()).unwrap().session_id;
        let bytes = png(4, 4, 64);
        engine.inner.store.persist_buffered_session(root).unwrap();
        if upload_first {
            upload(&fixture, root, &bytes, "same.png").await;
        }
        let (reference, owned_digest) = engine.inner.artifacts.retain(root, &bytes).unwrap();
        // Seed the persisted tool report itself; the producer actor would
        // wake a model run and correctly defer reaping while that run lives.
        engine
            .inner
            .store
            .append(
                root,
                None,
                origin(),
                EventPayload::ProducerMessageAccepted {
                    message_id: cookie_agent_protocol::ProducerMessageId::new_v7(),
                    producer_owner: cookie_agent_protocol::ProducerOwner::Tool {
                        tool_call_id: cookie_agent_protocol::ToolCallId::new_v7(),
                    },
                    mode: cookie_agent_protocol::ProducerDeliveryMode::Steer,
                    idempotency_key: cookie_agent_protocol::ProducerIdempotencyKey::new("job")
                        .unwrap(),
                    description: cookie_agent_protocol::SafeDisplayText::new("Tool output")
                        .unwrap(),
                    body: reference.uri.into(),
                    reminder: None,
                    agent_hop: None,
                    retained_output: None,
                },
            )
            .unwrap();
        if !upload_first {
            upload(&fixture, root, &bytes, "same.png").await;
        }
        let abandoned = upload(&fixture, root, &png(4, 4, 96), "abandoned.png")
            .await
            .artifact;
        engine.reap_tree_artifacts(root, Instant::now() + UPLOAD_LEASE);
        let (read, _, _) = engine
            .read_artifact_range(root, &owned_digest, None, 0, bytes.len() as u64)
            .await
            .unwrap();
        assert_eq!(read, bytes, "upload-first: {upload_first}");
        assert!(
            !engine
                .inner
                .artifacts
                .blob_path(root, &abandoned.sha256)
                .exists()
        );
    }
    engine.shutdown().await;
}

#[tokio::test]
async fn admission_refuses_a_file_the_store_does_not_hold() {
    let (fixture, selection) = media_fixture("http://127.0.0.1:9/v1", IMAGE_CAPABILITIES);
    let session = fixture.engine.create_session(selection.clone()).unwrap();
    let image = upload(&fixture, session.session_id, &png(2, 2, 200), "a.png")
        .await
        .artifact;
    let content = with_file(
        "gone",
        &ArtifactRef {
            sha256: "e".repeat(64),
            ..image.clone()
        },
    );
    let error = media(
        fixture
            .engine
            .start_run(
                start(session.session_id, &selection, "missing", content),
                origin(),
            )
            .await
            .unwrap_err(),
    );
    assert!(matches!(error, MediaError::ArtifactNotFound { .. }));
    // Nothing of the run was recorded.
    let projection = fixture.engine.inner.store.get(session.session_id).unwrap();
    assert!(projection.runs.is_empty());
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn files_the_run_model_cannot_take_are_admitted_and_reach_it_as_labels() {
    let small_image = IMAGE_CAPABILITIES.replace("max_bytes = 20971520", "max_bytes = 100");
    for (capabilities, case, reason) in [
        (
            TEXT_CAPABILITIES.to_owned(),
            "unsupported",
            "does not accept images",
        ),
        (small_image, "too_large", "larger than the 100 B"),
        (
            IMAGE_CAPABILITIES.to_owned(),
            "type",
            "does not accept image/gif",
        ),
        (IMAGE_CAPABILITIES.to_owned(), "file", ""),
    ] {
        let (endpoint, captured, _reached, _release) = scripted_server_with_delayed_response(
            vec![anthropic_usage_body("noted", 1, 0, 0)],
            usize::MAX,
        )
        .await;
        let (fixture, selection) = media_fixture(&endpoint, &capabilities);
        let session = fixture.engine.create_session(selection.clone()).unwrap();
        let artifact = match case {
            "type" => {
                upload(&fixture, session.session_id, &gif(2, 2), "a.gif")
                    .await
                    .artifact
            }
            "file" => {
                upload_file(
                    &fixture,
                    session.session_id,
                    b"PK\x03\x04 an archive",
                    "a.zip",
                )
                .await
                .artifact
            }
            _ => {
                upload(&fixture, session.session_id, &png(2, 2, 200), "a.png")
                    .await
                    .artifact
            }
        };
        fixture
            .engine
            .start_run(
                start(
                    session.session_id,
                    &selection,
                    case,
                    with_file("look", &artifact),
                ),
                origin(),
            )
            .await
            .unwrap_or_else(|error| panic!("{case}: {error}"));
        wait_for_session_not_running(&fixture.engine, session.session_id).await;
        let requests = with_watchdog("captured requests", captured).await.unwrap();
        let body = request_body(&requests[0]).to_string();
        let name = artifact.filename.clone().unwrap();
        let label = format!("[file {name} attached to this user message · ");
        assert!(body.contains(&label), "{case}: {body}");
        assert!(
            body.contains(&format!("artifact {}", &artifact.sha256[..8])),
            "{case}: {body}"
        );
        assert!(body.contains(reason), "{case}: {body}");
        assert!(!body.contains("\"type\":\"image\""), "{case}: {body}");
        fixture.engine.shutdown().await;
    }
}

#[tokio::test]
async fn a_reference_must_say_what_the_stored_content_is() {
    let (fixture, selection) = media_fixture("http://127.0.0.1:9/v1", IMAGE_CAPABILITIES);
    let session = fixture.engine.create_session(selection.clone()).unwrap();
    // A tool's text output is in the store, but it is no image.
    let text = b"not an image at all";
    fixture
        .engine
        .inner
        .artifacts
        .retain(session.session_id, text)
        .unwrap();
    let claimed = ArtifactRef {
        sha256: digest(text),
        byte_length: text.len() as u64,
        media_type: "image/png".into(),
        filename: None,
        folder: None,
    };
    let error = media(
        fixture
            .engine
            .start_run(
                start(
                    session.session_id,
                    &selection,
                    "claimed",
                    with_file("x", &claimed),
                ),
                origin(),
            )
            .await
            .unwrap_err(),
    );
    // The stored bytes are text, which the reference does not say.
    assert!(
        matches!(error, MediaError::ArtifactNotFound { ref reason, .. } if reason.contains("text/plain, not image/png")),
        "{error:?}"
    );
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn an_uploaded_image_reaches_the_model_forks_with_its_session_and_goes_after_a_revert() {
    let (endpoint, captured, _reached, _release) = scripted_server_with_delayed_response(
        vec![anthropic_usage_body("a pixel", 1, 0, 0)],
        usize::MAX,
    )
    .await;
    let (fixture, selection) = media_fixture(&endpoint, IMAGE_CAPABILITIES);
    let engine = &fixture.engine;
    let session = engine.create_session(selection.clone()).unwrap();
    let bytes = png(2, 2, 32);
    let id = engine
        .begin_upload(
            CONNECTION,
            session.session_id,
            bytes.len() as u64,
            Some("pixel.png".into()),
        )
        .await
        .unwrap();
    engine
        .upload_chunk(CONNECTION, &id, 0, bytes.clone())
        .await
        .unwrap();
    let uploaded = Instant::now();
    let artifact = engine
        .finish_upload_at(CONNECTION, &id, &digest(&bytes), uploaded)
        .unwrap()
        .artifact;
    let started = engine
        .submit_input(
            SessionSubmitInputParams {
                session: session.session_id,
                content: with_file("what is this?", &artifact),
                mode: InputDelivery::Steer,
                selection: None,
                client_run_id: ClientRunId::new("with-image").unwrap(),
                reset_fallback: false,
            },
            origin(),
        )
        .await
        .unwrap();
    assert!(matches!(started, SessionSubmitInputResult::Started { .. }));
    wait_for_session_not_running(engine, session.session_id).await;
    let requests = with_watchdog("captured request", captured).await.unwrap();
    let body = request_body(&requests[0]);
    let user = body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .rfind(|message| message["role"] == "user")
        .unwrap();
    let parts = user["content"].as_array().unwrap();
    assert!(
        parts
            .iter()
            .any(|part| part["type"] == "text" && part["text"] == "what is this?"),
        "{user}"
    );
    let image = parts
        .iter()
        .find(|part| part["type"] == "image")
        .unwrap_or_else(|| panic!("the request carries the image: {user}"));
    assert_eq!(image["source"]["media_type"], "image/png");
    {
        use base64::Engine as _;
        assert_eq!(
            base64::engine::general_purpose::STANDARD
                .decode(image["source"]["data"].as_str().unwrap())
                .unwrap(),
            bytes
        );
    }

    // A fork through the submit takes the blob into its own tree.
    let events = engine
        .inner
        .store
        .get(session.session_id)
        .unwrap()
        .log
        .event_snapshot();
    let tip = events.last().unwrap().seq;
    let run_started = events
        .iter()
        .find(|event| matches!(event.payload, EventPayload::RunStarted { .. }))
        .unwrap()
        .seq;
    let forked = engine
        .fork_session(session.session_id, tip, origin(), None)
        .await
        .unwrap()
        .session;
    let root_path = engine
        .inner
        .artifacts
        .blob_path(session.session_id, &artifact.sha256);
    let fork_path = engine.inner.artifacts.blob_path(forked, &artifact.sha256);
    assert_ne!(root_path, fork_path);
    assert!(fork_path.is_file(), "the fork's tree has the blob");

    // A revert past the submit leaves the blob to its lease.
    engine
        .revert_session(session.session_id, run_started - 1, origin(), Some(tip))
        .await
        .unwrap();
    assert!(root_path.is_file(), "the lease keeps it for now");
    engine.reap_tree_artifacts(
        session.session_id,
        uploaded + UPLOAD_LEASE + Duration::from_secs(1),
    );
    assert!(!root_path.exists(), "unreferenced once the lease ends");
    assert!(fork_path.is_file(), "the fork still references its copy");
    fixture.engine.shutdown().await;
}

/// [`media_fixture`] with images on `group/model` and text only on
/// `group/fallback`.
async fn image_then_text_fixture(endpoint: &str) -> (Fixture, RunSelection) {
    use cookie_agent_models::{ModelManager, ProviderDefinition, provider_store::ProviderStore};
    let (mut fixture, selection) = media_fixture(endpoint, IMAGE_CAPABILITIES);
    fixture.engine.shutdown().await;
    let provider_id = cookie_agent_protocol::ProviderId::new("custom.test").unwrap();
    let Some(ProviderDefinition::Custom(provider)) =
        fixture.config.runtime.providers.get_mut(&provider_id)
    else {
        panic!("the custom test provider");
    };
    let fallback = provider
        .models
        .get_mut(&cookie_agent_protocol::ProviderModelId::new("group/fallback").unwrap())
        .unwrap();
    fallback
        .capabilities
        .input
        .remove(&cookie_agent_models::authoring::Modality::Image);
    fallback.capabilities.media.clear();
    let current = fixture.manager.current();
    let manager = std::sync::Arc::new(
        ModelManager::new(
            fixture.config.runtime.providers.clone(),
            std::sync::Arc::clone(current.catalog()),
            ProviderStore::open(fixture._directory.path().join("provider-store")).unwrap(),
        )
        .unwrap(),
    );
    fixture.engine = crate::Engine::open(crate::EngineOptions {
        data_dir: fixture._directory.path().join("data"),
        cwd: fixture._directory.path().to_owned(),
        config: fixture.config.clone(),
        model_manager: std::sync::Arc::clone(&manager),
        runtimes: cookie_agent_runtime_api::RuntimeOptions::new(fixture._directory.path()),
    })
    .unwrap();
    fixture.manager = manager;
    (fixture, selection)
}

#[tokio::test]
async fn an_image_in_history_reaches_a_text_only_model_as_its_label() {
    let (endpoint, captured, _reached, _release) = scripted_server_with_delayed_response(
        vec![
            anthropic_usage_body("a pixel", 1, 0, 0),
            anthropic_usage_body("still a pixel", 1, 0, 0),
        ],
        usize::MAX,
    )
    .await;
    let (fixture, selection) = image_then_text_fixture(&endpoint).await;
    let engine = &fixture.engine;
    let session = engine.create_session(selection.clone()).unwrap();
    let bytes = png(2, 2, 32);
    let artifact = upload(&fixture, session.session_id, &bytes, "pixel.png")
        .await
        .artifact;
    engine
        .start_run(
            start(
                session.session_id,
                &selection,
                "with-image",
                with_file("what is this?", &artifact),
            ),
            origin(),
        )
        .await
        .unwrap();
    wait_for_session_not_running(engine, session.session_id).await;

    // The next run goes to the text-only model, with the image in history.
    let text_only = RunSelection {
        model: cookie_agent_protocol::ModelSelection {
            model: "custom.test/group/fallback".parse().unwrap(),
            variant: None,
        },
        ..selection.clone()
    };
    engine
        .start_run(
            start(
                session.session_id,
                &text_only,
                "text-only",
                "and now?".into(),
            ),
            origin(),
        )
        .await
        .unwrap();
    wait_for_session_not_running(engine, session.session_id).await;
    assert_eq!(
        engine.get_session(session.session_id).unwrap().status,
        cookie_agent_protocol::SessionStatus::Completed
    );
    let requests = with_watchdog("captured requests", captured).await.unwrap();
    assert_eq!(requests.len(), 2);
    let first = request_body(&requests[0]);
    assert!(first.to_string().contains("\"type\":\"image\""), "{first}");
    let second = request_body(&requests[1]);
    assert!(
        !second.to_string().contains("\"type\":\"image\""),
        "{second}"
    );
    // The file's label, which still names the artifact, says the request
    // does not carry it, and the placeholder after it says why.
    let label = format!(
        "[file pixel.png attached to this user message · image/png · {} B · artifact {} · not \
         included",
        bytes.len(),
        &artifact.sha256[..8]
    );
    let placeholder = format!(
        "[image omitted: custom.test/group/fallback does not accept images (pixel.png, {} B)]",
        bytes.len()
    );
    let texts = second["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|message| message["content"].as_array())
        .flatten()
        .filter_map(|part| part["text"].as_str())
        .collect::<Vec<_>>();
    let at = texts
        .iter()
        .position(|text| text.starts_with(&label))
        .unwrap_or_else(|| panic!("{second}"));
    assert_eq!(texts.get(at + 1), Some(&placeholder.as_str()), "{second}");
    fixture.engine.shutdown().await;
}

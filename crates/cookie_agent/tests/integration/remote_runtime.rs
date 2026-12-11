#![cfg(unix)]
//! A configured `[runtimes.<id>]` template whose command runs the real
//! `cookie runtime serve --stdio` binary, as an ssh template would on the
//! remote machine, and the same binary dialing in with
//! `cookie runtime serve --daemon`, driven by an in-process daemon and a
//! scripted model.

mod stream_bench;
mod streaming_fixture;
mod streaming_tests;

use std::{
    collections::VecDeque,
    fs,
    io::{Read as _, Write as _},
    net::{TcpListener, TcpStream},
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

use cookie_agent_engine::{
    Engine, EngineOptions, RuntimeInstanceStatus, SessionRuntimeRequest, SessionRuntimes,
};
use cookie_agent_models::{
    ModelManager,
    catalog::{
        CatalogManager, CatalogTransport, CatalogTransportFuture, CatalogTransportResponse,
        MODELS_DEV_BOOTSTRAP,
    },
    provider_store::ProviderStore,
};
use cookie_agent_protocol::{
    ClientRunId, EventOrigin, EventPayload, EventSubscriptionMessage, ModelSelection,
    PermissionMode, RunSelection, RunStartParams, SessionId,
};
use tempfile::TempDir;

use crate::eventually::eventually;

const WAIT: Duration = Duration::from_secs(60);

/// A model endpoint that answers each request with the next queued SSE
/// body and records the request.
struct MockModel {
    address: std::net::SocketAddr,
    responses: Arc<Mutex<VecDeque<String>>>,
    requests: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    task: Option<thread::JoinHandle<()>>,
}

impl MockModel {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock model");
        listener
            .set_nonblocking(true)
            .expect("nonblocking listener");
        let address = listener.local_addr().expect("mock address");
        let responses = Arc::new(Mutex::new(VecDeque::<String>::new()));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let (task_responses, task_requests, task_stop) = (
            Arc::clone(&responses),
            Arc::clone(&requests),
            Arc::clone(&stop),
        );
        let task = thread::spawn(move || {
            while !task_stop.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let Some(request) = read_request(&mut stream) else {
                            continue;
                        };
                        task_requests.lock().unwrap().push(request);
                        let Some(body) = task_responses.lock().unwrap().pop_front() else {
                            continue;
                        };
                        let _ = write!(
                            stream,
                            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                            body.len()
                        );
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(2));
                    }
                    Err(error) => panic!("mock model accept failed: {error}"),
                }
            }
        });
        Self {
            address,
            responses,
            requests,
            stop,
            task: Some(task),
        }
    }

    fn enqueue(&self, body: String) {
        self.responses.lock().unwrap().push_back(body);
    }

    fn requests(&self) -> Vec<String> {
        self.requests.lock().unwrap().clone()
    }
}

impl Drop for MockModel {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let _ = TcpStream::connect(self.address);
        if let Some(task) = self.task.take() {
            let _ = task.join();
        }
    }
}

fn read_request(stream: &mut TcpStream) -> Option<String> {
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("request timeout");
    let mut bytes = Vec::new();
    let header_end = loop {
        let mut buffer = [0_u8; 4096];
        let read = stream.read(&mut buffer).ok()?;
        if read == 0 {
            return None;
        }
        bytes.extend_from_slice(&buffer[..read]);
        if let Some(index) = bytes.windows(4).position(|window| window == b"\r\n\r\n") {
            break index + 4;
        }
    };
    let headers = String::from_utf8_lossy(&bytes[..header_end]).into_owned();
    let length = headers
        .lines()
        .filter_map(|line| line.split_once(':'))
        .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, value)| value.trim().parse::<usize>().ok())
        .unwrap_or(0);
    while bytes.len() < header_end + length {
        let mut buffer = [0_u8; 4096];
        let read = stream.read(&mut buffer).ok()?;
        if read == 0 {
            break;
        }
        bytes.extend_from_slice(&buffer[..read]);
    }
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

fn tool_call(name: &str, arguments: &serde_json::Value) -> String {
    let call = serde_json::json!({"choices":[{"delta":{"tool_calls":[{
        "index": 0,
        "id": format!("call-{}", uuid::Uuid::now_v7()),
        "type": "function",
        "function": {"name": name, "arguments": arguments.to_string()},
    }]},"finish_reason":null}]});
    format!(
        "data: {call}\n\ndata: {{\"choices\":[{{\"delta\":{{}},\"finish_reason\":\"tool_calls\"}}],\"usage\":{{\"prompt_tokens\":10,\"completion_tokens\":2,\"total_tokens\":12}}}}\n\n"
    )
}

fn final_answer(text: &str) -> String {
    format!(
        "data: {{\"choices\":[{{\"delta\":{{\"content\":{}}},\"finish_reason\":null}}]}}\n\ndata: {{\"choices\":[{{\"delta\":{{}},\"finish_reason\":\"stop\"}}],\"usage\":{{\"prompt_tokens\":10,\"completion_tokens\":2,\"total_tokens\":12}}}}\n\n",
        serde_json::Value::from(text)
    )
}

/// The tool names a model request offered.
fn offered_tools(request: &str) -> Vec<String> {
    let body = &request[request.find("\r\n\r\n").expect("request body") + 4..];
    let body: serde_json::Value = serde_json::from_str(body).expect("JSON request body");
    body["tools"]
        .as_array()
        .map(|tools| {
            tools
                .iter()
                .filter_map(|tool| tool["function"]["name"].as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

#[derive(Clone, Copy)]
struct BundledCatalog;

impl CatalogTransport for BundledCatalog {
    fn fetch(&self, _etag: Option<String>) -> CatalogTransportFuture<'_> {
        Box::pin(async {
            Ok(CatalogTransportResponse::from_bytes(
                200,
                MODELS_DEV_BOOTSTRAP.to_vec(),
            ))
        })
    }
}

fn private_dir(path: &Path) {
    fs::create_dir_all(path).expect("directory");
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).expect("private directory");
}

struct Fixture {
    root: TempDir,
    /// The daemon's working directory: the `local` runtime's workspace.
    web: PathBuf,
    /// The `HOME` the remote runtime sees.
    remote_home: PathBuf,
    /// `~/repo` on the "remote machine".
    repo: PathBuf,
    model: MockModel,
    engine: Engine,
}

impl Fixture {
    /// A daemon whose `remote` template runs `cookie runtime coding` through
    /// `env`, which passes its arguments on unchanged as `ssh` passes them
    /// to the remote command.
    async fn new(startup_timeout_ms: u64) -> Self {
        Self::with_config(startup_timeout_ms, "").await
    }

    /// [`Self::new`] with `extra` appended to `config.toml`.
    async fn with_config(startup_timeout_ms: u64, extra: &str) -> Self {
        let root = tempfile::tempdir().expect("fixture root");
        private_dir(root.path());
        let web = root.path().join("web");
        let remote_home = root.path().join("remote-home");
        let repo = remote_home.join("repo");
        let config_root = root.path().join("config");
        for directory in [&web, &remote_home, &repo, &config_root] {
            private_dir(directory);
        }
        fs::write(repo.join("note.txt"), "remote note\n").expect("note");
        let model = MockModel::start();
        let command = serde_json::to_string(&[
            "env",
            "COOKIE_RUNTIME_VIA=env",
            env!("CARGO_BIN_EXE_cookie"),
            "runtime",
            "serve",
            "--stdio",
        ])
        .expect("command");
        fs::write(
            config_root.join("config.toml"),
            format!(
                r#"[session_title]
generate_on_first_turn = false

[providers."custom.local"]
source = "custom"
endpoint = "http://{address}/v1"
adaptor = "openai-compatible"
auth = {{ method = "no-auth-v1", values = {{}} }}

[providers."custom.local".models.test]
display_name = "Remote Runtime Test"
capabilities = {{ input = ["text"], output = ["text"], context_tokens = 65536, output_tokens = 2048, tool_calling = true, parallel_tool_calls = false, structured_output = false, reasoning = false, temperature = true, top_p = true, seed = false, native_replay = "unsupported", media = {{}} }}

[runtimes.remote]
command = {command}
env = {{ HOME = {home}, COOKIE_AGENT_TEST_MACHINE_ID = "remote-machine" }}
startup_timeout_ms = {startup_timeout_ms}
shutdown_grace_ms = 2000
{extra}"#,
                address = model.address,
                home = serde_json::Value::from(remote_home.to_string_lossy().into_owned()),
            ),
        )
        .expect("config");
        let agents = config_root.join("agents");
        private_dir(&agents);
        fs::write(
            agents.join("primary.md"),
            "---\ndescription: Remote runtime agent\nmode: primary\nenabled: true\nmodels:\n  - { model: \"custom.local/test\", variant: null }\npermissions:\n  read: allow\n  write: allow\n  bash: allow\n  mcp: allow\n---\nUse the tools.\n",
        )
        .expect("agent");
        let configuration =
            cookie_agent_config::load_from_user_root(Some(&config_root)).expect("configuration");
        let catalog = Arc::new(
            CatalogManager::in_directory(BundledCatalog, root.path(), "catalog")
                .refresh()
                .await
                .expect("bundled catalog"),
        );
        let providers = root.path().join("providers");
        private_dir(&providers);
        let model_manager = Arc::new(
            ModelManager::new_with_headers(
                configuration.runtime.providers.clone(),
                configuration.runtime.headers.clone(),
                catalog,
                ProviderStore::open(&providers).expect("provider store"),
            )
            .expect("model manager"),
        );
        let engine = Engine::open_async(EngineOptions {
            data_dir: root.path().join("data"),
            cwd: web.clone(),
            config: configuration,
            model_manager,
            runtimes: cookie_agent_coding_runtime::runtime_options(&web),
        })
        .await
        .expect("engine");
        Self {
            root,
            web,
            remote_home,
            repo,
            model,
            engine,
        }
    }

    fn selection() -> RunSelection {
        RunSelection {
            agent: "primary".parse().expect("agent"),
            model: ModelSelection {
                model: "custom.local/test".parse().expect("model"),
                variant: None,
            },
            preset: None,
            acp_runtime: None,
        }
    }

    /// A session attached to `global`, `local`, and `remote` at `~/repo`.
    async fn session(&self) -> SessionId {
        self.engine
            .create_session_with_permissions(
                Self::selection(),
                Some(PermissionMode::Yolo),
                Vec::new(),
                SessionRuntimes {
                    runtimes: Some(vec![
                        SessionRuntimeRequest {
                            runtime_id: "local".into(),
                            capability: None,
                            workspace: None,
                        },
                        SessionRuntimeRequest {
                            runtime_id: "remote".into(),
                            capability: None,
                            workspace: Some("~/repo".into()),
                        },
                    ]),
                    global: true,
                    cwd: None,
                },
            )
            .await
            .expect("session")
            .session_id
    }

    /// Runs one prompt to its end.
    async fn run(&self, session: SessionId, prompt: &str) -> EventPayload {
        let (_, mut events) = self.engine.subscribe(session, None).await.expect("events");
        let run = self
            .engine
            .start_run(
                RunStartParams {
                    session,
                    client_run_id: ClientRunId::new(uuid::Uuid::now_v7().to_string())
                        .expect("client run ID"),
                    selection: Self::selection(),
                    content: prompt.into(),
                    reset_fallback: false,
                },
                EventOrigin::new("client:test").expect("origin"),
            )
            .await
            .expect("run starts")
            .run_id;
        tokio::time::timeout(WAIT, async {
            while let Some(message) = events.recv().await {
                if let EventSubscriptionMessage::Event { event } = message
                    && event.run_id == Some(run)
                    && matches!(event.payload, EventPayload::RunFinished { .. })
                {
                    return event.payload.clone();
                }
            }
            panic!("the event stream ended before the run did");
        })
        .await
        .expect("the run ends")
    }

    fn remote_status(&self) -> Option<RuntimeInstanceStatus> {
        self.engine
            .runtime_instances()
            .into_iter()
            .find(|instance| instance.runtime_id == "remote")
            .map(|instance| instance.status)
    }

    async fn wait_for_remote(&self, status: RuntimeInstanceStatus) {
        eventually(WAIT, format!("`remote` {status:?}"), || {
            self.remote_status() == Some(status)
        })
        .await;
    }

    /// The machine the remote runtime is on, as calls name it.
    fn remote_machine(&self) -> String {
        self.engine
            .runtime_machine("remote")
            .expect("the remote runtime's machine")
            .to_string()
    }

    /// Runs `bash` on the remote runtime to record its process ID in
    /// `file` (relative to the remote workspace) and returns it.
    async fn remote_pid(&self, session: SessionId, file: &str) -> i32 {
        self.model.enqueue(tool_call(
            "bash",
            &serde_json::json!({
                "command": format!("echo $PPID > {file}"),
                "machine": self.remote_machine(),
            }),
        ));
        self.model.enqueue(final_answer("recorded"));
        let ended = self.run(session, "record the runtime process").await;
        assert!(
            matches!(
                ended,
                EventPayload::RunFinished {
                    outcome: cookie_agent_protocol::Open::Known(
                        cookie_agent_protocol::RunOutcome::Completed { .. }
                    )
                }
            ),
            "{ended:?}"
        );
        fs::read_to_string(self.repo.join(file))
            .expect("the bash call ran in the remote workspace")
            .trim()
            .parse()
            .expect("process ID")
    }
}

fn kill(pid: i32) {
    // SAFETY: plain signal delivery to a child process this test started.
    assert_eq!(unsafe { libc::kill(pid, libc::SIGKILL) }, 0, "kill {pid}");
}

#[tokio::test]
async fn a_configured_runtime_runs_tools_in_its_workspace_next_to_local() {
    let fixture = Fixture::new(30_000).await;
    let templates = fixture.engine.runtime_templates();
    assert!(
        templates
            .iter()
            .any(|template| template.runtime_id == "remote"
                && template.lifetime == cookie_agent_protocol::RuntimeLifetime::Spawned
                && !template.listing.connected),
        "{templates:?}"
    );
    let session = fixture.session().await;

    // The runtime resolved `~/repo` on its machine (its HOME came from the
    // template's env); the session records the canonical path.
    let canonical = fixture.repo.canonicalize().unwrap();
    let attachments = fixture.engine.session_runtimes(session).unwrap();
    let remote = attachments
        .iter()
        .find(|attachment| attachment.runtime_id.as_str() == "remote")
        .expect("remote attachment");
    assert_eq!(remote.name.as_str(), "remote_repo");
    assert_eq!(
        remote.workspace.as_deref(),
        Some(canonical.to_string_lossy().as_ref())
    );
    let local = attachments
        .iter()
        .find(|attachment| attachment.runtime_id.as_str() == "local")
        .expect("local attachment");
    assert_eq!(local.name.as_str(), "local_web");

    // One `bash` and one `read` for both machines, each call naming where
    // it runs (machines on demand, section 5).
    let machine = fixture.remote_machine();
    fixture.model.enqueue(tool_call(
        "bash",
        &serde_json::json!({"command": "pwd > where.txt", "machine": machine}),
    ));
    fixture.model.enqueue(tool_call(
        "read",
        &serde_json::json!({"path": "note.txt", "machine": machine}),
    ));
    fixture.model.enqueue(final_answer("done"));
    let ended = fixture.run(session, "look at the remote repository").await;
    assert!(
        matches!(
            ended,
            EventPayload::RunFinished {
                outcome: cookie_agent_protocol::Open::Known(
                    cookie_agent_protocol::RunOutcome::Completed { .. }
                )
            }
        ),
        "{ended:?}"
    );

    // Both coding runtimes offer the same tools, published once each and
    // routed by `machine` (the agent may use only `read` and `bash`).
    let requests = fixture.model.requests();
    assert_eq!(requests.len(), 3, "{requests:#?}");
    let tools = offered_tools(&requests[0]);
    for name in ["bash", "read"] {
        assert!(tools.iter().any(|tool| tool == name), "{name}: {tools:?}");
    }
    assert!(
        !tools
            .iter()
            .any(|tool| tool.starts_with("remote_repo_") || tool.starts_with("local_web_")),
        "{tools:?}"
    );
    // `bash` ran in the remote workspace, and `read` read from it.
    assert_eq!(
        fs::read_to_string(fixture.repo.join("where.txt"))
            .unwrap()
            .trim(),
        canonical.to_string_lossy()
    );
    assert!(!fixture.web.join("where.txt").exists());
    assert!(requests[2].contains("remote note"), "{}", requests[2]);

    // Another spelling of the same workspace shares the instance.
    let instance = fixture
        .engine
        .reconnect_runtime("remote", None, Some(canonical.clone()))
        .await
        .unwrap();
    assert_eq!(instance.status, RuntimeInstanceStatus::Ready);
    let remote_instances = fixture
        .engine
        .runtime_instances()
        .into_iter()
        .filter(|instance| instance.runtime_id == "remote")
        .count();
    assert_eq!(remote_instances, 1);
    fixture.engine.shutdown().await;
    drop(fixture.root);
}

/// Every file below `root` whose bytes hold `needle`.
fn files_holding(root: &Path, needle: &[u8]) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut folders = vec![root.to_owned()];
    while let Some(folder) = folders.pop() {
        let Ok(entries) = fs::read_dir(&folder) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                folders.push(path);
            } else if fs::read(&path)
                .is_ok_and(|bytes| bytes.windows(needle.len()).any(|window| window == needle))
            {
                found.push(path);
            }
        }
    }
    found
}

#[tokio::test]
async fn transfer_relays_files_and_folders_between_machines_and_keeps_none_of_them() {
    let fixture = Fixture::new(30_000).await;
    let session = fixture.session().await;
    let remote = fixture.remote_machine();
    let local = fixture
        .engine
        .runtime_machine("local")
        .expect("the local runtime's machine")
        .to_string();
    assert_ne!(local, remote);
    fs::create_dir_all(fixture.web.join("site/assets")).unwrap();
    fs::write(
        fixture.web.join("site/index.html"),
        "<h1>only in transit</h1>",
    )
    .unwrap();
    fs::write(fixture.web.join("site/assets/app.js"), "run();").unwrap();
    let copy_note = serde_json::json!({
        "from": {"machine": remote, "path": "note.txt"},
        "to": {"machine": local, "path": "copies/note.txt"},
    });
    fixture.model.enqueue(tool_call("transfer", &copy_note));
    fixture.model.enqueue(tool_call(
        "transfer",
        &serde_json::json!({
            "from": {"machine": local, "path": "site"},
            "to": {"machine": remote, "path": "~/deployed"},
        }),
    ));
    // The copy exists now: without overwrite the second is refused.
    fixture.model.enqueue(tool_call("transfer", &copy_note));
    fixture.model.enqueue(final_answer("done"));
    let ended = fixture.run(session, "move the files").await;
    assert!(
        matches!(
            ended,
            EventPayload::RunFinished {
                outcome: cookie_agent_protocol::Open::Known(
                    cookie_agent_protocol::RunOutcome::Completed { .. }
                )
            }
        ),
        "{ended:?}"
    );
    let requests = fixture.model.requests();
    assert_eq!(requests.len(), 4, "{requests:#?}");
    assert!(
        offered_tools(&requests[0])
            .iter()
            .any(|tool| tool == "transfer")
    );
    assert!(requests[1].contains("SHA-256"), "{}", requests[1]);
    assert!(requests[2].contains("2 files"), "{}", requests[2]);
    assert!(requests[3].contains("exists already"), "{}", requests[3]);
    assert_eq!(
        fs::read_to_string(fixture.web.join("copies/note.txt")).unwrap(),
        "remote note\n"
    );
    let deployed = fixture.remote_home.join("deployed");
    assert_eq!(
        fs::read_to_string(deployed.join("index.html")).unwrap(),
        "<h1>only in transit</h1>"
    );
    assert_eq!(
        fs::read_to_string(deployed.join("assets/app.js")).unwrap(),
        "run();"
    );
    // The bytes passed through the daemon and stayed nowhere in its data.
    assert_eq!(
        files_holding(&fixture.root.path().join("data"), b"only in transit"),
        Vec::<PathBuf>::new()
    );
    fixture.engine.shutdown().await;
    drop(fixture.root);
}

#[tokio::test]
async fn combined_artifact_transfer_never_publishes_a_tree_blob() {
    use cookie_agent_engine::{events::blobs::BLOBS_DIR, session};
    use cookie_agent_protocol::{
        ARTIFACT_CHUNK_BYTES, ApprovalRespondParams, ApprovalStatus, ApprovalUserDecision,
        ArtifactReference, ClientResponseId, PermissionAction, PermissionEffect,
        RetainedToolStream, ToolOutputManifest, UploadKind,
    };
    use sha2::{Digest as _, Sha256};

    fn digest(bytes: &[u8]) -> String {
        format!("{:x}", Sha256::digest(bytes))
    }

    async fn upload(engine: &Engine, session: SessionId, bytes: &[u8]) -> String {
        let upload = engine
            .begin_upload_of_kind(1, session, bytes.len() as u64, None, UploadKind::File)
            .await
            .unwrap();
        let mut offset = 0;
        for chunk in bytes.chunks(ARTIFACT_CHUNK_BYTES as usize) {
            engine
                .upload_chunk(1, &upload, offset, chunk.to_vec())
                .await
                .unwrap();
            offset += chunk.len() as u64;
        }
        let digest = digest(bytes);
        engine.finish_upload(1, &upload, &digest).await.unwrap();
        digest
    }

    // The allowed combination lands exactly on the cap and spans multiple
    // relay chunks. The same stream under a longer header exceeds the cap.
    let body = vec![b'x'; cookie_agent_protocol::runtime_protocol::MAX_FS_CHUNK_BYTES as usize];
    let expected = [b"[stdout]\n".as_slice(), &body].concat();
    let fixture = Fixture::with_config(
        30_000,
        &format!("\n[transfer]\nmax_bytes = {}\n", expected.len()),
    )
    .await;
    let session = fixture.session().await;
    let blob = upload(&fixture.engine, session, &body).await;
    let mut manifests = Vec::new();
    for name in ["stdout", "oversized"] {
        let manifest = ToolOutputManifest {
            streams: vec![RetainedToolStream {
                name: Some(name.into()),
                reference: Some(ArtifactReference {
                    uri: format!("artifact://sha256/{blob}"),
                }),
                sha256: Some(cookie_agent_protocol::Sha256Digest::new(&blob).unwrap()),
                byte_length: body.len() as u64,
                line_count: 1,
                truncated: false,
                next_offset: None,
                dropped_bytes: 0,
            }],
        };
        manifests.push(
            upload(
                &fixture.engine,
                session,
                &serde_json::to_vec(&manifest).unwrap(),
            )
            .await,
        );
    }
    let blobs = session::root_dir_in(
        &fixture
            .root
            .path()
            .join("data")
            .join(session::SESSIONS_ROOT_DIR),
        session,
    )
    .join(BLOBS_DIR);
    assert!(manifests.iter().all(|digest| blobs.join(digest).is_file()));
    let expected_digest = digest(&expected);
    let oversized_digest = digest(&[b"[oversized]\n".as_slice(), &body].concat());
    let no_combined_blobs = || {
        assert!(!blobs.join(&expected_digest).exists());
        assert!(!blobs.join(&oversized_digest).exists());
    };

    let machine = fixture.remote_machine();
    let args = |artifact: &str, path: &str, overwrite| {
        serde_json::json!({
            "from": {"artifact": &artifact[..8]},
            "to": {"machine": machine, "path": path},
            "overwrite": overwrite,
        })
    };
    let destination = fixture.repo.join("note.txt");
    for (artifact, path, refusal) in [
        (&manifests[1], "oversized.txt", "[transfer] max_bytes"),
        (&manifests[0], "note.txt", "exists already"),
    ] {
        fixture
            .model
            .enqueue(tool_call("transfer", &args(artifact, path, false)));
        fixture.model.enqueue(final_answer("done"));
        fixture.run(session, "try the transfer").await;
        let requests = fixture.model.requests();
        assert!(
            requests.last().unwrap().contains(refusal),
            "{:?}",
            requests.last()
        );
        no_combined_blobs();
    }
    assert!(!fixture.repo.join("oversized.txt").exists());
    assert_eq!(fs::read(&destination).unwrap(), b"remote note\n");

    let origin = EventOrigin::new("client:test").unwrap();
    fixture
        .engine
        .set_permission_mode(session, PermissionMode::Ask, origin.clone())
        .await
        .unwrap();
    fixture
        .engine
        .set_session_permission(
            session,
            &PermissionAction::WRITE,
            None,
            "*".parse().unwrap(),
            PermissionEffect::Ask,
            origin.clone(),
        )
        .await
        .unwrap();
    for (id, decision) in [
        ("reject", ApprovalUserDecision::Reject),
        ("approve", ApprovalUserDecision::ApproveOnce),
    ] {
        fixture.model.enqueue(tool_call(
            "transfer",
            &args(&manifests[0], "note.txt", true),
        ));
        fixture.model.enqueue(final_answer("done"));
        tokio::join!(fixture.run(session, "overwrite the note"), async {
            let approval = crate::eventually::eventually_some(WAIT, "transfer approval", || {
                fixture
                    .engine
                    .list_approvals(session, Some(ApprovalStatus::Escalated))
                    .unwrap()
                    .approvals
                    .into_iter()
                    .next()
            })
            .await;
            no_combined_blobs();
            assert_eq!(fs::read(&destination).unwrap(), b"remote note\n");
            fixture
                .engine
                .approval_respond(
                    ApprovalRespondParams {
                        session,
                        approval_id: approval.request.approval_id(),
                        request_revision: approval.request.revision(),
                        operation_fingerprint: approval.request.operation_fingerprint().clone(),
                        client_response_id: ClientResponseId::new(id).unwrap(),
                        decision,
                        feedback: None,
                        agent_option: None,
                        session_rule: None,
                    },
                    origin.clone(),
                )
                .await
                .unwrap();
        });
        no_combined_blobs();
        if decision == ApprovalUserDecision::Reject {
            assert_eq!(fs::read(&destination).unwrap(), b"remote note\n");
        }
    }
    assert_eq!(fs::read(&destination).unwrap(), expected);
    let requests = fixture.model.requests();
    let result = requests.last().unwrap();
    assert!(result.contains(&expected_digest));
    assert!(result.contains(&format!("artifact {}", &expected_digest[..12])));
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn a_killed_runtime_reconnects_and_one_that_cannot_is_dropped() {
    let fixture = Fixture::new(30_000).await;
    let session = fixture.session().await;
    let mut failures = fixture.engine.subscribe_runtime_failures();
    let first = fixture.remote_pid(session, "pid-1").await;

    // A crash: the instance reconnects with its tools published meanwhile.
    kill(first);
    fixture
        .wait_for_remote(RuntimeInstanceStatus::Reconnecting)
        .await;
    fixture.wait_for_remote(RuntimeInstanceStatus::Ready).await;
    let second = fixture.remote_pid(session, "pid-2").await;
    assert_ne!(first, second, "a new runtime process");
    assert!(failures.try_recv().is_err(), "a reconnect is no failure");

    // A crash the runtime cannot recover from: its workspace is gone, so
    // every restart fails (1 s, 2 s, 4 s), its tools are dropped, and
    // clients are told why, with the runtime's stderr.
    let moved = fixture.remote_home.join("moved");
    fs::rename(&fixture.repo, &moved).unwrap();
    kill(second);
    let failure = tokio::time::timeout(WAIT, failures.recv())
        .await
        .expect("the failure is reported")
        .expect("failure");
    assert_eq!(failure.runtime_id, "remote");
    assert!(
        failure.reason.contains("reconnecting failed 3 times"),
        "{}",
        failure.reason
    );
    assert!(
        failure.reason.contains("workspace") && failure.reason.contains("unavailable"),
        "the runtime's stderr: {}",
        failure.reason
    );
    assert_eq!(fixture.remote_status(), Some(RuntimeInstanceStatus::Failed));

    // Without the remote runtime its machine no longer offers the tools,
    // but `bash` stays, named the same, for `local`'s machine.
    fixture.model.enqueue(final_answer("only local"));
    let before = fixture.model.requests().len();
    fixture.run(session, "what can you use?").await;
    let tools = offered_tools(&fixture.model.requests()[before]);
    assert!(tools.iter().any(|tool| tool == "bash"), "{tools:?}");
    assert!(
        !tools
            .iter()
            .any(|tool| tool.starts_with("remote_repo_") || tool.starts_with("local_web_")),
        "{tools:?}"
    );

    // Retrying once the workspace is back restores the instance.
    fs::rename(&moved, &fixture.repo).unwrap();
    let canonical = fixture.repo.canonicalize().unwrap();
    let instance = fixture
        .engine
        .reconnect_runtime("remote", None, Some(canonical))
        .await
        .expect("retry");
    assert_eq!(instance.status, RuntimeInstanceStatus::Ready);
    let third = fixture.remote_pid(session, "pid-3").await;
    assert_ne!(third, second);
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn a_disconnected_runtime_stays_down_until_used_or_connected() {
    let fixture = Fixture::new(30_000).await;
    let session = fixture.session().await;
    let first = fixture.remote_pid(session, "pid-1").await;
    let connected = || {
        fixture
            .engine
            .runtime_templates()
            .into_iter()
            .find(|template| template.runtime_id == "remote")
            .expect("remote template")
            .listing
            .connected
    };
    assert!(connected());

    fixture
        .engine
        .disconnect_runtime("remote", None)
        .await
        .expect("disconnect");
    assert!(!connected());
    assert_eq!(
        fixture.remote_status(),
        Some(RuntimeInstanceStatus::Stopped)
    );
    // Opening the session does not start it again.
    fixture.engine.resume(session).await.expect("resume");
    assert!(!connected());
    assert_eq!(
        fixture.remote_status(),
        Some(RuntimeInstanceStatus::Stopped)
    );

    // Connecting tries the runtime alone: no instance opens.
    fixture
        .engine
        .connect_runtime("remote")
        .await
        .expect("connect");
    assert!(connected());
    assert_eq!(
        fixture.remote_status(),
        Some(RuntimeInstanceStatus::Stopped)
    );

    // A run uses it: the instance opens on a new process.
    let second = fixture.remote_pid(session, "pid-2").await;
    assert_ne!(first, second, "a new runtime process");
    assert_eq!(fixture.remote_status(), Some(RuntimeInstanceStatus::Ready));
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn failed_starts_name_the_reason_and_the_runtime_stderr() {
    let fixture = Fixture::new(30_000).await;
    let session = fixture
        .engine
        .create_session(Fixture::selection())
        .expect("session")
        .session_id;
    let mut failures = fixture.engine.subscribe_runtime_failures();
    let origin = EventOrigin::new("client:test").unwrap();

    // The runtime refuses a workspace that does not exist on its machine.
    let error = fixture
        .engine
        .attach_runtime(
            session,
            "remote",
            None,
            Some("~/missing".into()),
            origin.clone(),
        )
        .await
        .expect_err("no such workspace");
    let error = error.to_string();
    assert!(
        error.contains("could not open `coding` for workspace `~/missing`"),
        "{error}"
    );
    assert!(!error.contains("failed to start"), "{error}");
    // Nothing was attached or recorded: no session uses the instance.
    assert!(
        !fixture
            .engine
            .session_runtimes(session)
            .unwrap()
            .iter()
            .any(|attachment| attachment.runtime_id.as_str() == "remote")
    );
    assert_eq!(fixture.remote_status(), None);
    assert!(failures.try_recv().is_err());
    fixture.engine.shutdown().await;

    // A runtime that does not answer `runtime/initialize` in time.
    let fixture = Fixture::new(1).await;
    let session = fixture
        .engine
        .create_session(Fixture::selection())
        .expect("session")
        .session_id;
    let error = fixture
        .engine
        .attach_runtime(session, "remote", None, Some("~/repo".into()), origin)
        .await
        .expect_err("startup timeout")
        .to_string();
    assert!(error.contains("did not start within 1 ms"), "{error}");
    // No capability was named, so the runtime itself reports the failure.
    let remote = fixture
        .engine
        .runtime_templates()
        .into_iter()
        .find(|template| template.runtime_id == "remote")
        .expect("remote");
    assert!(!remote.listing.connected);
    assert!(
        remote
            .listing
            .message
            .as_deref()
            .is_some_and(|message| message.contains("did not start within 1 ms")),
        "{remote:?}"
    );
    fixture.engine.shutdown().await;
}

/// A runtime serving only some directories refuses a workspace outside
/// them: attaching it, creating a session with it, and retrying it say the
/// capability could not open there and give the runtime's reason, and
/// leave no instance behind. The runtime itself stays connected.
#[tokio::test]
async fn a_workspace_outside_the_runtime_roots_is_refused_and_records_nothing() {
    let served = tempfile::tempdir().expect("served directory");
    let root = served.path().to_string_lossy().into_owned();
    let command = serde_json::to_string(&[
        env!("CARGO_BIN_EXE_cookie"),
        "runtime",
        "serve",
        "--stdio",
        "--root",
        root.as_str(),
    ])
    .unwrap();
    let fixture = Fixture::with_config(
        30_000,
        &format!(
            "\n[runtimes.rooted]\ncommand = {command}\nenv = {{ COOKIE_AGENT_TEST_MACHINE_ID = \"rooted-machine\" }}\nstartup_timeout_ms = 30000\n"
        ),
    )
    .await;
    let outside = fixture.web.canonicalize().unwrap();
    let session = fixture
        .engine
        .create_session(Fixture::selection())
        .expect("session")
        .session_id;
    let mut failures = fixture.engine.subscribe_runtime_failures();
    let rooted_recorded = |engine: &Engine| {
        engine
            .runtime_instances()
            .into_iter()
            .any(|instance| instance.runtime_id == "rooted")
    };
    let refused = |error: String| {
        assert!(
            error.contains(&format!(
                "runtime `rooted` could not open `coding` for workspace `{}`",
                outside.display()
            )),
            "{error}"
        );
        assert!(
            error.contains("outside the directories this runtime serves"),
            "{error}"
        );
        assert!(!error.contains("failed to start"), "{error}");
    };

    let error = fixture
        .engine
        .attach_runtime(
            session,
            "rooted",
            None,
            Some(outside.clone()),
            EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect_err("outside the roots");
    refused(error.to_string());
    assert!(!rooted_recorded(&fixture.engine));
    assert!(
        !fixture
            .engine
            .session_runtimes(session)
            .unwrap()
            .iter()
            .any(|attachment| attachment.runtime_id.as_str() == "rooted")
    );
    // The runtime itself is up.
    let rooted = fixture
        .engine
        .runtime_templates()
        .into_iter()
        .find(|template| template.runtime_id == "rooted")
        .expect("rooted");
    assert!(rooted.listing.connected, "{rooted:?}");

    let error = fixture
        .engine
        .create_session_with_permissions(
            Fixture::selection(),
            None,
            Vec::new(),
            SessionRuntimes {
                runtimes: Some(vec![SessionRuntimeRequest {
                    runtime_id: "rooted".into(),
                    capability: Some("coding".into()),
                    workspace: Some(outside.clone()),
                }]),
                global: true,
                cwd: None,
            },
        )
        .await
        .expect_err("a session outside the roots");
    refused(error.to_string());
    assert!(!rooted_recorded(&fixture.engine));

    let error = fixture
        .engine
        .reconnect_runtime("rooted", Some("coding"), Some(outside.clone()))
        .await
        .expect_err("a retry outside the roots");
    refused(error.to_string());
    assert!(!rooted_recorded(&fixture.engine));
    assert!(failures.try_recv().is_err());

    // A workspace under the roots still opens.
    fixture
        .engine
        .attach_runtime(
            session,
            "rooted",
            None,
            Some(served.path().to_owned()),
            EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("inside the roots");
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn a_configured_runtime_hosts_its_template_mcp_servers() {
    let fixture = Fixture::with_config(
        30_000,
        &format!(
            "\n[runtimes.remote.mcp.servers.fixture]\ncommand = \"python3\"\nargs = [{}]\n",
            serde_json::Value::from(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../mcp/tests/fixtures/mcp_server.py"
            ))
        ),
    )
    .await;
    let session = fixture.session().await;

    // Its tools reach the model under their `<server>_<tool>` names, and a
    // call runs on the runtime's machine.
    fixture.model.enqueue(tool_call(
        "fixture_echo_text",
        &serde_json::json!({"text": "echoed by the remote MCP server"}),
    ));
    fixture.model.enqueue(final_answer("done"));
    let ended = fixture.run(session, "use the MCP tool").await;
    assert!(
        matches!(
            ended,
            EventPayload::RunFinished {
                outcome: cookie_agent_protocol::Open::Known(
                    cookie_agent_protocol::RunOutcome::Completed { .. }
                )
            }
        ),
        "{ended:?}"
    );
    // The run's session wanted the server, so the runtime connected it
    // (servers connect on demand).
    let canonical = fixture.repo.canonicalize().unwrap();
    let servers = fixture.engine.list_mcp_servers();
    let hosted = servers
        .iter()
        .find(|server| server.runtime_id.as_str() == "remote")
        .unwrap_or_else(|| panic!("the remote runtime's server is listed: {servers:?}"));
    assert_eq!(hosted.name, "fixture");
    assert_eq!(
        hosted.workspace.as_deref(),
        Some(canonical.to_string_lossy().as_ref())
    );
    assert_eq!(
        hosted.state,
        cookie_agent_protocol::McpServerState::Connected
    );
    assert_eq!(hosted.tool_count, 2);

    let requests = fixture.model.requests();
    assert_eq!(requests.len(), 2, "{requests:#?}");
    // This model cannot load deferred tools: the server's tool is listed
    // behind `tool_search`, and `tool_call` runs it.
    let tools = offered_tools(&requests[0]);
    assert!(tools.iter().any(|tool| tool == "tool_call"), "{tools:?}");
    assert!(requests[0].contains("fixture_echo_text"), "{requests:#?}");
    assert!(
        requests[1].contains("echoed by the remote MCP server"),
        "{}",
        requests[1]
    );

    // A reconnect is routed to the runtime that hosts the server, which
    // reports the new connection.
    let mut changes = fixture.engine.subscribe_mcp_changes();
    changes.mark_unchanged();
    fixture
        .engine
        .reconnect_runtime_mcp_server(
            "remote",
            Some(canonical.to_string_lossy().as_ref()),
            "fixture".into(),
        )
        .await
        .expect("reconnect");
    tokio::time::timeout(WAIT, async {
        loop {
            let state = fixture
                .engine
                .list_mcp_servers()
                .into_iter()
                .find(|server| server.runtime_id.as_str() == "remote")
                .map(|server| server.state);
            if state == Some(cookie_agent_protocol::McpServerState::Connected) {
                break;
            }
            changes.changed().await.expect("changes");
        }
    })
    .await
    .expect("the server is connected again");
    fixture.engine.shutdown().await;
}

/// The real binary dials in to the daemon its machine's configuration names,
/// with the token it holds, serves a session's workspace, stops cleanly on
/// `SIGTERM` with a WebSocket close handshake, and shows as disconnected
/// once it exits.
#[tokio::test]
async fn a_runtime_dials_in_and_serves_a_session() {
    let fixture = Fixture::new(30_000).await;
    let token = cookie_agent_server::generate_token().expect("token");
    let server = Arc::new(cookie_agent_server::Server::new(fixture.engine.clone()));
    let listening = server
        .clone()
        .serve(0, token.clone())
        .await
        .expect("serve the daemon");
    // The runtime's machine names the daemon and its token in its own
    // configuration, so `--daemon` needs no URL.
    let remote_config = fixture.remote_home.join(".cookie-agent");
    private_dir(&remote_config);
    fs::write(
        remote_config.join("config.toml"),
        format!(
            "[server]\nurl = \"ws://{}/ws\"\ntoken = \"{}\"\n",
            listening.address(),
            token.as_str()
        ),
    )
    .expect("remote config");
    let mut runtime = tokio::process::Command::new(env!("CARGO_BIN_EXE_cookie"))
        .args(["runtime", "serve", "--daemon", "--id", "labpc"])
        .env("HOME", &fixture.remote_home)
        // A machine of its own, as another computer's runtime has.
        .env("COOKIE_AGENT_TEST_MACHINE_ID", "labpc-machine")
        .env_remove("COOKIE_DAEMON_TOKEN")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .expect("spawn the dialing runtime");
    let labpc_connected = |engine: &Engine| {
        engine
            .runtime_templates()
            .into_iter()
            .find(|template| template.runtime_id == "labpc")
            .map(|template| (template.lifetime, template.listing.connected))
    };
    eventually(WAIT, "the runtime dials in", || {
        labpc_connected(&fixture.engine).is_some_and(|(_, connected)| connected)
    })
    .await;
    assert_eq!(
        labpc_connected(&fixture.engine),
        Some((cookie_agent_protocol::RuntimeLifetime::DialIn, true))
    );

    let session = fixture
        .engine
        .create_session(Fixture::selection())
        .expect("session")
        .session_id;
    let attachment = fixture
        .engine
        .attach_runtime(
            session,
            "labpc",
            None,
            Some("~/repo".into()),
            EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("attach the dial-in runtime");
    let canonical = fixture.repo.canonicalize().unwrap();
    assert_eq!(attachment.name.as_str(), "labpc_repo");
    assert_eq!(
        attachment.workspace.as_deref(),
        Some(canonical.to_string_lossy().as_ref())
    );

    let pid = i32::try_from(runtime.id().expect("runtime pid")).expect("pid fits");
    // SAFETY: plain signal delivery to a child process this test started.
    assert_eq!(unsafe { libc::kill(pid, libc::SIGTERM) }, 0, "signal {pid}");
    let status = tokio::time::timeout(WAIT, runtime.wait())
        .await
        .expect("the runtime stops")
        .expect("exit status");
    assert!(status.success(), "{status}");
    eventually(WAIT, "the runtime shows disconnected", || {
        labpc_connected(&fixture.engine).is_none_or(|(_, connected)| !connected)
    })
    .await;
    // It closed the WebSocket with a close handshake: the daemon records a
    // disconnect, not a reset connection.
    let message = fixture
        .engine
        .runtime_templates()
        .into_iter()
        .find(|template| template.runtime_id == "labpc")
        .and_then(|template| template.listing.message)
        .expect("why labpc is not connected");
    assert_eq!(
        message,
        "runtime `labpc` disconnected: the other end closed the connection"
    );
    // Its instance follows the reconnect timeline to `failed`, saying the
    // runtime disconnected.
    let labpc_instance = |engine: &Engine| {
        engine
            .runtime_instances()
            .into_iter()
            .find(|instance| instance.runtime_id == "labpc")
    };
    eventually(
        WAIT,
        "the instance fails once reconnecting finds no runtime",
        || {
            labpc_instance(&fixture.engine)
                .is_some_and(|instance| instance.status == RuntimeInstanceStatus::Failed)
        },
    )
    .await;
    let reason = labpc_instance(&fixture.engine)
        .and_then(|instance| instance.message)
        .expect("failure reason");
    assert!(
        reason.starts_with(
            "runtime `labpc` disconnected: the other end closed the connection; reconnecting \
             failed"
        ),
        "{reason}"
    );
    assert!(!reason.contains("reset"), "{reason}");
    server.shutdown();
    listening.wait().await;
    fixture.engine.shutdown().await;
}

/// `cookie runtime serve --daemon` dialing in to a daemon serving `fixture`
/// at `address` as `id` with `token`, its standard error piped.
fn dial_in_command(
    fixture: &Fixture,
    address: std::net::SocketAddr,
    id: &str,
    token: &str,
) -> tokio::process::Child {
    tokio::process::Command::new(env!("CARGO_BIN_EXE_cookie"))
        .args(["runtime", "serve", "--daemon"])
        .arg(format!("ws://{address}/ws"))
        .args(["--id", id, "--token", token])
        .env("HOME", &fixture.remote_home)
        // A machine of its own, as another computer's runtime has.
        .env("COOKIE_AGENT_TEST_MACHINE_ID", format!("{id}-machine"))
        .env_remove("COOKIE_DAEMON_TOKEN")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .expect("spawn the dialing runtime")
}

/// Waits for `runtime` to exit and returns whether it succeeded and what it
/// wrote to standard error.
async fn exited(runtime: tokio::process::Child) -> (bool, String) {
    let output = tokio::time::timeout(WAIT, runtime.wait_with_output())
        .await
        .expect("the runtime exits")
        .expect("runtime output");
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

/// A daemon refuses a runtime dialing in under an ID it configures, or with
/// a wrong token, for good: the runtime prints the daemon's reason and exits
/// with an error instead of dialing in again. A reserved ID fails before
/// dialing. An ID a connected runtime holds is refused for now: the runtime
/// prints why and keeps trying.
#[tokio::test]
async fn a_refused_dial_in_prints_the_reason_and_stops_when_it_is_permanent() {
    let fixture = Fixture::new(30_000).await;
    let token = cookie_agent_server::generate_token().expect("token");
    let server = Arc::new(cookie_agent_server::Server::new(fixture.engine.clone()));
    let listening = server
        .clone()
        .serve(0, token.clone())
        .await
        .expect("serve the daemon");
    let address = listening.address();

    // `remote` is a configured template.
    let (success, stderr) =
        exited(dial_in_command(&fixture, address, "remote", token.as_str())).await;
    assert!(!success, "{stderr}");
    assert!(
        stderr.contains(
            "the daemon refused the runtime (HTTP 403): runtime `remote` is configured on the \
             daemon ([runtimes.remote]) and cannot dial in"
        ),
        "{stderr}"
    );
    assert!(!stderr.contains("connected to"), "{stderr}");
    assert!(!stderr.contains("retrying"), "{stderr}");

    // A well-formed token that is not the daemon's.
    let wrong = cookie_agent_server::generate_token().expect("another token");
    let (success, stderr) =
        exited(dial_in_command(&fixture, address, "labpc", wrong.as_str())).await;
    assert!(!success, "{stderr}");
    assert!(
        stderr.contains(
            "the daemon refused the runtime (HTTP 401): the runtime token is missing or wrong"
        ),
        "{stderr}"
    );

    // Reserved IDs never reach the daemon.
    for reserved in ["global", "local"] {
        let (success, stderr) =
            exited(dial_in_command(&fixture, address, reserved, token.as_str())).await;
        assert!(!success, "{stderr}");
        assert!(
            stderr.contains(&format!(
                "runtime ID `{reserved}` is reserved for the daemon's built-in runtime"
            )),
            "{stderr}"
        );
    }
    assert!(
        fixture
            .engine
            .runtime_templates()
            .iter()
            .all(|template| template.runtime_id != "labpc"),
        "refused runtimes leave nothing behind"
    );

    // A second runtime under a connected runtime's ID waits its turn.
    let mut first = dial_in_command(&fixture, address, "labpc", token.as_str());
    eventually(WAIT, "the first runtime dials in", || {
        fixture
            .engine
            .runtime_templates()
            .iter()
            .any(|template| template.runtime_id == "labpc" && template.listing.connected)
    })
    .await;
    let mut second = dial_in_command(&fixture, address, "labpc", token.as_str());
    let mut lines = tokio::io::AsyncBufReadExt::lines(tokio::io::BufReader::new(
        second.stderr.take().expect("stderr"),
    ));
    let mut next_refusal = async || {
        tokio::time::timeout(WAIT, async {
            loop {
                let line = lines
                    .next_line()
                    .await
                    .expect("stderr line")
                    .expect("the second runtime keeps running");
                if line.contains("cannot dial in") {
                    return line;
                }
            }
        })
        .await
        .expect("the second runtime reports the refusal")
    };
    let refused = next_refusal().await;
    assert!(
        refused.contains(
            "the daemon refused the runtime (HTTP 409): runtime `labpc` is already connected; \
             retrying in 1 s"
        ),
        "{refused}"
    );
    let retried = next_refusal().await;
    assert!(retried.contains("retrying in 2 s"), "{retried}");
    assert!(
        second.try_wait().expect("status").is_none(),
        "it keeps trying"
    );
    second.kill().await.expect("stop the second runtime");
    first.kill().await.expect("stop the first runtime");
    server.shutdown();
    listening.wait().await;
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn assets_are_saved_from_a_machine_shown_listed_replaced_and_deleted() {
    use cookie_agent_protocol::{AssetStore, AssetsListParams};

    let fixture = Fixture::new(30_000).await;
    let session = fixture.session().await;
    let remote = fixture.remote_machine();
    fs::write(
        fixture.web.join("plot.svg"),
        "<svg xmlns=\"http://www.w3.org/2000/svg\"><rect/></svg>",
    )
    .unwrap();
    fs::write(fixture.repo.join("report.md"), "# Report\n\nAll good.\n").unwrap();
    // The workspace's machine by default, and the remote one by name.
    fixture.model.enqueue(tool_call(
        "asset_write",
        &serde_json::json!({"path": "plot.svg", "title": "Loss curves"}),
    ));
    fixture.model.enqueue(tool_call(
        "asset_write",
        &serde_json::json!({"path": "report.md", "machine": remote, "scope": "project"}),
    ));
    fixture.model.enqueue(tool_call(
        "asset_write",
        &serde_json::json!({"path": "missing.png"}),
    ));
    // The reply attaches a file, one that is not there, and an asset no
    // session has.
    fixture.model.enqueue(final_answer(
        "Saved.\n\n<attach src=\"plot.svg\" title=\"The plot\"/> <attach src=\"nowhere.png\"/>\n\nAnd `<attach src=\"code.png\"/>` is text. <attach asset=\"asset_00000000\"/>",
    ));
    fixture.run(session, "make the figures").await;
    let requests = fixture.model.requests();
    // Assets are deferred: listed behind `tool_search` for this model.
    assert!(
        offered_tools(&requests[0])
            .iter()
            .any(|tool| tool == "tool_call")
            && requests[0].contains("asset_write"),
        "{}",
        requests[0]
    );
    assert!(requests[1].contains("Saved asset_"), "{}", requests[1]);
    assert!(requests[2].contains("project scope"), "{}", requests[2]);
    assert!(requests[3].contains("does not exist"), "{}", requests[3]);
    // Every tag of the reply resolves, in the background, once: the one in
    // code is text.
    let attachments = {
        let mut found = Vec::new();
        for _ in 0..100 {
            let (events, _) = fixture.engine.subscribe(session, None).await.unwrap();
            found = events
                .events
                .iter()
                .filter_map(|event| match &event.payload {
                    EventPayload::AssistantAttachment {
                        ordinal, outcome, ..
                    } => Some((*ordinal, outcome.clone())),
                    _ => None,
                })
                .collect::<Vec<_>>();
            if found.len() == 3 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        found
    };
    assert_eq!(attachments.len(), 3, "{attachments:?}");
    let cookie_agent_protocol::AttachmentOutcome::Attached { file } = &attachments[0].1 else {
        panic!("the plot is attached: {attachments:?}");
    };
    assert_eq!(file.media_type.as_str(), "image/svg+xml");
    assert_eq!(file.filename.as_deref(), Some("plot.svg"));
    assert!(
        matches!(&attachments[1].1, cookie_agent_protocol::AttachmentOutcome::Failed { reason } if reason.contains("does not exist")),
        "{attachments:?}"
    );
    assert!(
        matches!(&attachments[2].1, cookie_agent_protocol::AttachmentOutcome::Failed { reason } if reason.contains("there is no asset")),
        "{attachments:?}"
    );
    // The user saves the attached plot as an asset of the project.
    let EventPayload::ModelTurnCommitted { model_turn_seq, .. } = fixture
        .engine
        .subscribe(session, None)
        .await
        .unwrap()
        .0
        .events
        .iter()
        .rev()
        .find(|event| matches!(event.payload, EventPayload::ModelTurnCommitted { .. }))
        .unwrap()
        .payload
        .clone()
    else {
        unreachable!()
    };
    let saved = fixture
        .engine
        .save_attachment_asset(cookie_agent_protocol::AttachmentSaveAssetParams {
            session,
            model_turn_seq,
            content_index: 0,
            ordinal: 0,
            scope: cookie_agent_protocol::AssetScope::Project,
        })
        .await
        .unwrap()
        .asset;
    assert_eq!(saved.title, "The plot");
    assert_eq!(saved.store, AssetStore::Shared);
    fixture
        .engine
        .delete_asset(cookie_agent_protocol::AssetDeleteParams {
            store: AssetStore::Shared,
            asset: saved.id,
        })
        .await
        .unwrap();

    let session_store = AssetStore::Session { session };
    let mine = fixture
        .engine
        .list_assets(AssetsListParams {
            store: session_store.clone(),
        })
        .await
        .unwrap()
        .assets;
    assert_eq!(mine.len(), 1, "{mine:?}");
    let plot = &mine[0];
    assert_eq!(plot.title, "Loss curves");
    assert_eq!(plot.media_type, "image/svg+xml");
    let shared = fixture
        .engine
        .list_assets(AssetsListParams {
            store: AssetStore::Shared,
        })
        .await
        .unwrap()
        .assets;
    assert_eq!(shared.len(), 1, "a session in no project shares one store");
    assert_eq!(shared[0].media_type, "text/markdown");
    assert_eq!(shared[0].filename.as_deref(), Some("report.md"));
    // The tree's own store lives apart from its session.
    assert!(
        fixture
            .root
            .path()
            .join("data/session-assets")
            .join(session.to_string())
            .join("index.json")
            .is_file()
    );

    // A search across stores, by project and by level.
    let search = |project, scope| {
        let engine = fixture.engine.clone();
        async move {
            engine
                .search_assets(cookie_agent_protocol::AssetsSearchParams { project, scope })
                .await
        }
    };
    let titles = |result: &cookie_agent_protocol::AssetsSearchResult| {
        let mut titles = result
            .assets
            .iter()
            .map(|asset| asset.title.clone())
            .collect::<Vec<_>>();
        titles.sort();
        titles
    };
    let everything = search(None, None).await.unwrap();
    assert_eq!(titles(&everything), ["Loss curves", "report.md"]);
    assert_eq!(everything.sessions.len(), 1);
    assert_eq!(everything.sessions[0].session, session);
    assert_eq!(everything.sessions[0].project, None);
    use cookie_agent_protocol::{AssetProjectFilter, AssetScope};
    assert_eq!(
        titles(&search(None, Some(AssetScope::Session)).await.unwrap()),
        ["Loss curves"]
    );
    let kept = search(None, Some(AssetScope::Project)).await.unwrap();
    assert_eq!(titles(&kept), ["report.md"]);
    assert!(kept.sessions.is_empty());
    assert_eq!(
        titles(
            &search(Some(AssetProjectFilter::NoProject), None)
                .await
                .unwrap()
        ),
        ["Loss curves", "report.md"]
    );
    assert!(
        search(
            Some(AssetProjectFilter::Project {
                project: cookie_agent_protocol::ProjectId::new(
                    "0192f0c4-7d6e-7a1b-9c2d-3e4f5a6b7c8d"
                )
                .unwrap()
            }),
            None
        )
        .await
        .is_err(),
        "a project the daemon does not have"
    );

    // A second run reads, lists, replaces, and deletes them by handle.
    fs::write(
        fixture.web.join("plot.svg"),
        "<svg xmlns=\"http://www.w3.org/2000/svg\"><circle/></svg>",
    )
    .unwrap();
    let handle = plot.handle.to_string();
    fixture.model.enqueue(tool_call(
        "asset_read",
        &serde_json::json!({"asset": handle}),
    ));
    fixture
        .model
        .enqueue(tool_call("asset_list", &serde_json::json!({})));
    fixture.model.enqueue(tool_call(
        "asset_write",
        &serde_json::json!({"path": "plot.svg", "asset": handle}),
    ));
    fixture.model.enqueue(tool_call(
        "asset_write",
        &serde_json::json!({"path": "plot.svg", "asset": handle, "scope": "project"}),
    ));
    fixture.model.enqueue(tool_call(
        "asset_delete",
        &serde_json::json!({"asset": shared[0].handle.to_string()}),
    ));
    fixture.model.enqueue(final_answer("done"));
    let before = fixture.model.requests().len();
    fixture.run(session, "update the plot").await;
    let requests = fixture.model.requests()[before..].to_vec();
    // The failed attachments are told before the next request.
    assert!(
        requests[0].contains("Attachments of your last reply that were not attached:")
            && requests[0].contains("- nowhere.png: ")
            && requests[0].contains("- asset_00000000: "),
        "{}",
        requests[0]
    );
    assert!(
        requests[1].contains("<rect/>"),
        "read as text: {}",
        requests[1]
    );
    assert!(
        requests[2].contains("saved by this session") && requests[2].contains("report.md"),
        "{}",
        requests[2]
    );
    assert!(requests[3].contains("replaced"), "{}", requests[3]);
    assert!(requests[4].contains("keeps its scope"), "{}", requests[4]);
    assert!(requests[5].contains("Deleted asset_"), "{}", requests[5]);
    let replaced = fixture
        .engine
        .get_asset(cookie_agent_protocol::AssetGetParams {
            store: session_store.clone(),
            asset: plot.id,
        })
        .await
        .unwrap()
        .asset;
    assert_eq!(
        replaced.title, "Loss curves",
        "a replaced asset keeps its title"
    );
    assert_ne!(replaced.sha256, plot.sha256);
    let old_blobs = files_holding(&fixture.root.path().join("data"), b"<rect/>")
        .into_iter()
        .filter(|path| {
            path.components()
                .any(|part| part.as_os_str() == "assets" || part.as_os_str() == "session-assets")
        })
        .collect::<Vec<_>>();
    assert_eq!(
        old_blobs,
        Vec::<PathBuf>::new(),
        "the replaced content was freed"
    );
    assert!(
        fixture
            .engine
            .list_assets(AssetsListParams {
                store: AssetStore::Shared
            })
            .await
            .unwrap()
            .assets
            .is_empty()
    );
    // The agent shares the plot; a second call gets the same link back.
    fixture.model.enqueue(tool_call(
        "share_link",
        &serde_json::json!({"asset": handle, "expires_in_hours": 24}),
    ));
    fixture.model.enqueue(tool_call(
        "share_link",
        &serde_json::json!({"asset": handle}),
    ));
    fixture.model.enqueue(final_answer("shared"));
    let before = fixture.model.requests().len();
    fixture.run(session, "share the plot").await;
    let requests = fixture.model.requests()[before..].to_vec();
    assert!(requests[1].contains("Shared asset_"), "{}", requests[1]);
    assert!(requests[2].contains("Already shared"), "{}", requests[2]);
    let shares = fixture
        .engine
        .list_shares(cookie_agent_protocol::SharesListParams::default())
        .await
        .unwrap()
        .shares;
    assert_eq!(shares.len(), 1, "{shares:?}");
    assert_eq!(shares[0].asset, plot.id);
    assert_eq!(shares[0].created.session, Some(session));
    assert!(
        requests[1].contains(shares[0].id.as_str()),
        "{}",
        requests[1]
    );
    let expires = shares[0].expires_at.expect("a day");
    let left = expires.as_second() - jiff::Timestamp::now().as_second();
    assert!((23 * 3600..=24 * 3600).contains(&left), "{left}");
    // The link goes with its asset.
    fixture
        .engine
        .delete_asset(cookie_agent_protocol::AssetDeleteParams {
            store: session_store.clone(),
            asset: plot.id,
        })
        .await
        .unwrap();
    assert!(
        fixture
            .engine
            .list_shares(cookie_agent_protocol::SharesListParams::default())
            .await
            .unwrap()
            .shares
            .is_empty()
    );
    // A read the rules ask about waits for the user, who allows it: in the
    // mode that asks, not yolo.
    fs::write(fixture.web.join("secret.txt"), "only when allowed").unwrap();
    fixture
        .engine
        .set_permission_mode(
            session,
            PermissionMode::Ask,
            EventOrigin::new("client:test").unwrap(),
        )
        .await
        .unwrap();
    fixture
        .engine
        .set_session_permission(
            session,
            &cookie_agent_protocol::PermissionAction::READ,
            None,
            cookie_agent_protocol::WildcardPattern::new("secret.txt").unwrap(),
            cookie_agent_protocol::PermissionEffect::Ask,
            EventOrigin::new("client:test").unwrap(),
        )
        .await
        .unwrap();
    fixture
        .model
        .enqueue(final_answer("Here: <attach src=\"secret.txt\"/>"));
    fixture.run(session, "attach the secret").await;
    let latest = |want: fn(&cookie_agent_protocol::AttachmentOutcome) -> bool| {
        let engine = fixture.engine.clone();
        async move {
            for _ in 0..100 {
                let events = engine.subscribe(session, None).await.unwrap().0.events;
                let found = events.iter().rev().find_map(|event| match &event.payload {
                    EventPayload::AssistantAttachment {
                        model_turn_seq,
                        tag,
                        outcome,
                        ..
                    } if tag.label() == "secret.txt" && want(outcome) => {
                        Some((*model_turn_seq, outcome.clone()))
                    }
                    _ => None,
                });
                if let Some(found) = found {
                    return found;
                }
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
            let events = engine.subscribe(session, None).await.unwrap().0.events;
            let seen = events
                .iter()
                .filter_map(|event| match &event.payload {
                    EventPayload::AssistantAttachment { tag, outcome, .. } => {
                        Some(format!("{}: {outcome:?}", tag.label()))
                    }
                    _ => None,
                })
                .collect::<Vec<_>>();
            panic!("the secret's attachment never resolved so: {seen:#?}");
        }
    };
    let (secret_turn, _) = latest(|outcome| {
        matches!(
            outcome,
            cookie_agent_protocol::AttachmentOutcome::PendingApproval
        )
    })
    .await;
    fixture
        .engine
        .decide_attachment(cookie_agent_protocol::AttachmentDecideParams {
            session,
            model_turn_seq: secret_turn,
            content_index: 0,
            ordinal: 0,
            allow: true,
        })
        .await
        .unwrap();
    latest(|outcome| {
        matches!(
            outcome,
            cookie_agent_protocol::AttachmentOutcome::Attached { .. }
        )
    })
    .await;
    // Answered, it waits no more.
    assert!(
        fixture
            .engine
            .decide_attachment(cookie_agent_protocol::AttachmentDecideParams {
                session,
                model_turn_seq: secret_turn,
                content_index: 0,
                ordinal: 0,
                allow: false,
            })
            .await
            .is_err()
    );

    // Deleting the tree deletes its own assets.
    let last = fixture.engine.get_session(session).unwrap().last_event_seq;
    fixture.engine.delete_session(session, last).await.unwrap();
    assert!(
        !fixture
            .root
            .path()
            .join("data/session-assets")
            .join(session.to_string())
            .exists()
    );
    assert!(search(None, None).await.unwrap().assets.is_empty());
    fixture.engine.shutdown().await;
    drop(fixture.root);
}

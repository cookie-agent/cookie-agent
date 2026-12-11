use std::{collections::BTreeMap, fs, sync::Arc};

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt as _;

use cookie_agent_config::{
    AgentDocument, AgentDocumentSource, AgentFrontmatter, AgentMode, ApprovalConfig,
    ContextCompactionConfig, EngineConfig, LoadedConfiguration, ServerConfig, SessionTitleConfig,
    ToolOutputConfig,
};
use cookie_agent_engine::{Engine, EngineOptions};
use cookie_agent_models::{ModelManager, ProviderDefinition};
use cookie_agent_models::{
    catalog::{
        CatalogAgeState, CatalogAvailability, CatalogRuntimeState, CatalogSnapshot, CatalogSource,
    },
    provider_store::ProviderStore,
};
use cookie_agent_protocol::{
    AgentId, ApprovalBoundary, ApprovalCapability, ApprovalConstraints, ApprovalEvaluation,
    ApprovalId, ApprovalRequest, ApprovalResourceSource, ApprovalTrigger, DecisionTrace,
    EventPayload, EventSubscriptionMessage, MatchedPermissionRule, ModelKey, ModelSelection,
    PermissionAction, PermissionEffect, PreparedApprovalResource, PreparedBindingLifetime,
    PreparedCapabilityOperation, PreparedOperationIdentity, PreparedResourceDigest,
    PreparedResourceIdentity, ProviderId, RunSelection, SafeCode, SessionCreateParams, SessionId,
    Sha256Digest, StoredEvent,
};
use cookie_agent_server::Server;
use jiff::Timestamp;
use ratatui::{Terminal, backend::TestBackend};

use crate::{state::StateStore, ui::App};

pub(crate) fn test_run_selection() -> RunSelection {
    RunSelection {
        agent: AgentId::new("primary").expect("agent id"),
        model: ModelSelection {
            model: "custom.gateway/arbitrary-model"
                .parse::<ModelKey>()
                .expect("model key"),
            variant: None,
        },
        preset: None,
        acp_runtime: None,
    }
}

fn test_providers(endpoint: &str, reasoning: bool) -> BTreeMap<ProviderId, ProviderDefinition> {
    let definition: ProviderDefinition = serde_json::from_value(serde_json::json!({
        "source": "custom",
        "endpoint": endpoint,
        "adaptor": "openai-compatible",
        "auth": {"method": "no-auth-v1", "values": {}},
        "models": {
            "arbitrary-model": {
                "display_name": "Arbitrary Model",
                "capabilities": {
                    "input": ["text"],
                    "output": ["text"],
                    "context_tokens": 8192,
                    "output_tokens": 2048,
                    "tool_calling": true,
                    "parallel_tool_calls": false,
                    "structured_output": false,
                    "reasoning": reasoning,
                    "temperature": false,
                    "top_p": false,
                    "seed": false,
                    "native_replay": "unsupported",
                    "media": {}
                }
            }
        }
    }))
    .expect("test provider");
    BTreeMap::from([(
        ProviderId::new("custom.gateway").expect("provider id"),
        definition,
    )])
}

fn test_digest(value: &str) -> cookie_agent_models::Sha256Digest {
    // A deterministic 64-hex stand-in; config fingerprints are opaque to
    // the TUI and only carried through to the engine.
    let base = value.to_owned();
    let mut hex = String::with_capacity(64);
    while hex.len() < 64 {
        hex.push_str(
            &base
                .bytes()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>(),
        );
    }
    hex.truncate(64);
    let hex = hex
        .chars()
        .map(|character| {
            if character.is_ascii_hexdigit() {
                character
            } else {
                'a'
            }
        })
        .collect::<String>()
        .to_lowercase();
    cookie_agent_models::Sha256Digest::new(hex).expect("test digest")
}

fn test_agent_document(id: &AgentId) -> AgentDocument {
    let body = "You are the primary test agent.
";
    AgentDocument {
        official: false,
        official_version: None,
        id: id.clone(),
        frontmatter: AgentFrontmatter {
            exposure: Default::default(),
            description: "Test primary agent".into(),
            mode: AgentMode::Primary,
            enabled: true,
            models: vec![cookie_agent_config::AgentModelFallback {
                model: cookie_agent_config::AgentModelRef::Model(
                    "custom.gateway/arbitrary-model"
                        .parse::<ModelKey>()
                        .expect("model key"),
                ),
                variant: None,
                cache: None,
            }],
            limits: cookie_agent_config::AgentLimits::default(),
            permissions: Default::default(),
            agent_md: None,
            acp: None,
        },
        body: body.to_owned(),
        source: AgentDocumentSource::User,
        document_fingerprint: test_digest("primary document"),
        prompt_fingerprint: test_digest(body),
    }
}

pub(crate) fn in_process_server() -> (tempfile::TempDir, Arc<Server>) {
    in_process_server_with_skills(false)
}

fn in_process_server_with_skills(with_skills: bool) -> (tempfile::TempDir, Arc<Server>) {
    build_in_process_server(with_skills, None, false)
}

/// An in-process server whose configuration lives in `.cookie-agent/` of
/// the returned directory, so `config.read` and `config.apply` work.
pub(crate) fn in_process_server_with_configuration() -> (tempfile::TempDir, Arc<Server>) {
    build_in_process_server(false, None, true)
}

/// The `event.subscribe` requests one connection sent, in order, as
/// (session, cursor). Each replay page is its own request.
#[derive(Clone, Default)]
pub(crate) struct SubscribeLog(
    Arc<std::sync::Mutex<Vec<SubscribeRequest>>>,
    /// The sessions `session.resume` asked for, in order.
    Arc<std::sync::Mutex<Vec<SessionId>>>,
);

/// One `event.subscribe` request: its session and cursor.
type SubscribeRequest = (SessionId, Option<u64>);

impl SubscribeLog {
    /// Requests sent for `session`.
    pub(crate) fn count(&self, session: SessionId) -> usize {
        self.0
            .lock()
            .expect("subscribe log")
            .iter()
            .filter(|(subscribed, _)| *subscribed == session)
            .count()
    }

    pub(crate) fn total(&self) -> usize {
        self.0.lock().expect("subscribe log").len()
    }

    /// Whether `session.resume` was asked for `session`.
    pub(crate) fn resumed(&self, session: SessionId) -> bool {
        self.1.lock().expect("resume log").contains(&session)
    }
}

/// Ends a [`connect_counting`] connection as if the transport failed.
pub(crate) struct Sever(tokio::sync::watch::Sender<bool>);

impl Sever {
    pub(crate) fn sever(&self) {
        let _ = self.0.send(true);
    }
}

struct CountingStream {
    inner: cookie_agent_protocol::InProcessStream,
    log: SubscribeLog,
    severed: tokio::sync::watch::Receiver<bool>,
}

#[async_trait::async_trait]
impl cookie_agent_protocol::Transport for CountingStream {
    async fn send(
        &mut self,
        frame: cookie_agent_protocol::MessageFrame,
    ) -> Result<(), cookie_agent_protocol::TransportError> {
        let value = match &frame {
            cookie_agent_protocol::MessageFrame::Value(value) => value.clone(),
            cookie_agent_protocol::MessageFrame::Text(text) => {
                serde_json::from_str(text).unwrap_or_default()
            }
            cookie_agent_protocol::MessageFrame::Bytes(bytes) => {
                serde_json::from_slice(bytes).unwrap_or_default()
            }
        };
        if value["method"] == "event.subscribe" {
            let params = &value["params"];
            let session =
                serde_json::from_value(params["session"].clone()).expect("subscribed session ID");
            self.log
                .0
                .lock()
                .expect("subscribe log")
                .push((session, params["cursor"].as_u64()));
        }
        if value["method"] == "session.resume"
            && let Ok(session) = serde_json::from_value(value["params"]["session"].clone())
        {
            self.log.1.lock().expect("resume log").push(session);
        }
        self.inner.send(frame).await
    }

    async fn recv(
        &mut self,
    ) -> Result<Option<cookie_agent_protocol::MessageFrame>, cookie_agent_protocol::TransportError>
    {
        tokio::select! {
            frame = self.inner.recv() => frame,
            // A dropped [`Sever`] never severs.
            Ok(_) = self.severed.wait_for(|severed| *severed) => Err(
                cookie_agent_protocol::TransportError::Other("connection severed".into()),
            ),
        }
    }
}

/// An in-process connection to `server` that logs every `event.subscribe`
/// it sends and can be severed.
pub(crate) fn connect_counting(server: &Arc<Server>) -> (crate::Client, SubscribeLog, Sever) {
    let (client, service) = cookie_agent_protocol::in_process_pair(128);
    tokio::spawn(Arc::clone(server).serve_stream(
        service,
        cookie_agent_protocol_transport::Authentication::Authenticated,
    ));
    let log = SubscribeLog::default();
    let (sever, severed) = tokio::sync::watch::channel(false);
    let client = crate::Client::connect_stream(CountingStream {
        inner: client,
        log: log.clone(),
        severed,
    });
    (client, log, Sever(sever))
}

/// An OpenAI-compatible endpoint whose first streamed reply calls `tool`
/// with `arguments`, and whose later replies say `done`.
pub(crate) async fn tool_call_model(tool: &'static str, arguments: &'static str) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("model listener");
    let address = listener.local_addr().expect("model address");
    tokio::spawn(async move {
        let mut first = true;
        while let Ok((mut socket, _)) = listener.accept().await {
            // Read the request: headers, then the body its length names.
            let mut request = Vec::new();
            let mut buffer = [0_u8; 8192];
            loop {
                let read = socket.read(&mut buffer).await.unwrap_or(0);
                if read == 0 {
                    break;
                }
                request.extend_from_slice(&buffer[..read]);
                let text = String::from_utf8_lossy(&request);
                if let Some((head, body)) = text.split_once("\r\n\r\n") {
                    let length = head
                        .lines()
                        .find_map(|line| {
                            let (name, value) = line.split_once(':')?;
                            name.eq_ignore_ascii_case("content-length")
                                .then(|| value.trim().parse::<usize>().ok())
                                .flatten()
                        })
                        .unwrap_or(0);
                    if body.len() >= length {
                        break;
                    }
                }
            }
            let frames = if std::mem::take(&mut first) {
                let call = serde_json::json!({"choices": [{"index": 0, "delta": {"tool_calls": [{
                    "index": 0, "id": "call_approval", "type": "function",
                    "function": {"name": tool, "arguments": arguments}
                }]}, "finish_reason": null}]});
                let end = serde_json::json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}]});
                format!("data: {call}\n\ndata: {end}\n\ndata: [DONE]\n\n")
            } else {
                let text = serde_json::json!({"choices": [{"index": 0, "delta": {"content": "done"}, "finish_reason": null}]});
                let end = serde_json::json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]});
                format!("data: {text}\n\ndata: {end}\n\ndata: [DONE]\n\n")
            };
            let _ = socket
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n{frames}"
                    )
                    .as_bytes(),
                )
                .await;
            let _ = socket.shutdown().await;
        }
    });
    format!("http://{address}/v1")
}

/// An in-process server whose test model streams reasoning and text from
/// `endpoint`, with first-turn title generation off so the only model call a
/// run makes is its reply.
pub(crate) fn in_process_streaming_server(endpoint: &str) -> (tempfile::TempDir, Arc<Server>) {
    build_in_process_server(false, Some(endpoint), false)
}

fn build_in_process_server(
    with_skills: bool,
    streaming_endpoint: Option<&str>,
    configuration_root: bool,
) -> (tempfile::TempDir, Arc<Server>) {
    let directory = tempfile::tempdir().expect("temporary data directory");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(directory.path(), fs::Permissions::from_mode(0o700))
            .expect("private test root");
    }
    let providers = test_providers(
        streaming_endpoint.unwrap_or("https://example.test/v1"),
        streaming_endpoint.is_some(),
    );
    let provider_store = directory.path().join("provider-store");
    #[cfg(unix)]
    {
        fs::create_dir(&provider_store).expect("provider store directory");
        fs::set_permissions(&provider_store, fs::Permissions::from_mode(0o700))
            .expect("private provider store");
    }
    #[cfg(windows)]
    cookie_agent_models::secure_store::SecureDirectory::open(&provider_store)
        .expect("private provider store");
    let revision =
        cookie_agent_protocol::CatalogRevision::new(format!("sha256:{}", "0".repeat(64)))
            .expect("catalog revision");
    let now = Timestamp::now();
    let catalog = Arc::new(CatalogSnapshot {
        revision,
        source: CatalogSource::Bootstrap,
        state: CatalogRuntimeState {
            availability: CatalogAvailability::Bootstrap,
            age: CatalogAgeState::Current,
            last_error: None,
        },
        validated_at: now,
        last_checked_at: now,
        etag: None,
        providers: Arc::new(BTreeMap::new()),
        canonical_models: Arc::new(BTreeMap::new()),
        quarantine: Arc::new(Vec::new()),
    });
    let model_manager = Arc::new(
        ModelManager::new(
            providers.clone(),
            catalog,
            ProviderStore::open(&provider_store).expect("provider store"),
        )
        .expect("model manager"),
    );
    let agent_id = AgentId::new("primary").expect("agent id");
    if with_skills {
        let base = directory.path().to_owned();
        let root = base.join(".cookie-agent/skills");
        fs::create_dir_all(root.join("fresh-skill")).expect("skill directory");
        fs::write(
                root.join("fresh-skill/SKILL.md"),
                "---\nname: fresh-skill\ndescription: Fresh session skill\nargument-hint: <value>\n---\nFresh $ARGUMENTS.\n",
            )
            .expect("skill document");
    }
    // The local coding runtime discovers the workspace's project skills.
    let skills = cookie_agent_config::SkillRegistry::default();
    let agent = test_agent_document(&agent_id);
    let config = LoadedConfiguration {
        official_agent_diagnostics: Vec::new(),
        templates: Default::default(),
        preset_templates: Default::default(),
        pending_agents: Vec::new(),
        runtime: EngineConfig {
            model_cache_ttls: std::collections::BTreeMap::new(),
            agents: cookie_agent_config::AgentsConfig::default(),
            transfer: cookie_agent_config::TransferConfig::default(),
            usage: Default::default(),
            restart_recovery: cookie_agent_config::RestartRecoveryConfig::default(),
            mcp_idle_stop_after: Default::default(),
            public: cookie_agent_config::PublicConfig::default(),
            share: cookie_agent_config::ShareConfig::default(),
            webhooks: cookie_agent_config::WebhooksConfig::default(),
            speech: None,
            utility_model: None,
            shell_environment: cookie_agent_config::ShellEnvironmentConfig {
                capture: cookie_agent_protocol::runtime_protocol::ShellCapture::Off,
                ..Default::default()
            },
            default_model: None,
            small_model: None,
            cron: Default::default(),
            deferred_tools: Default::default(),
            notifications: Default::default(),
            acp: Default::default(),
            skills: Default::default(),
            server: ServerConfig::default(),
            tool_output: ToolOutputConfig::default(),
            agent_md: cookie_agent_config::AgentMdConfig::default(),
            loop_warning: cookie_agent_config::LoopWarningConfig::default(),
            approval: ApprovalConfig::default(),
            model_retry: cookie_agent_config::ModelRetryConfig::default(),
            model_diagnostics: Default::default(),
            context_compaction: ContextCompactionConfig::default(),
            session_title: SessionTitleConfig {
                generate_on_first_turn: streaming_endpoint.is_none(),
                ..SessionTitleConfig::default()
            },
            delegation: cookie_agent_config::DelegationConfig::default(),
            messaging: cookie_agent_config::MessagingConfig::default(),
            producers: cookie_agent_config::ProducersConfig::default(),
            memory: cookie_agent_config::MemoryConfig::default(),
            pricing: cookie_agent_config::PricingConfig::default(),
            headers: BTreeMap::new(),
            providers,
            subagent_output: Default::default(),
        },
        agents: BTreeMap::from([(agent_id.clone(), agent)]),
        agent_presets: BTreeMap::new(),
        mcp_servers: BTreeMap::new(),
        user_mcp_servers: BTreeMap::new(),
        plugins: Default::default(),
        runtimes: Default::default(),
        config_paths: cookie_agent_config::ConfigLayerPaths {
            user: configuration_root.then(|| {
                let root = directory.path().join(".cookie-agent");
                fs::create_dir_all(&root).expect("configuration root");
                root.join("config.toml")
            }),
        },
        revision: cookie_agent_protocol::ConfigRevision::new(format!("sha256:{}", "0".repeat(64)))
            .unwrap(),
        skills,
    };
    let engine = Engine::open(EngineOptions {
        data_dir: directory.path().join("data"),
        cwd: directory.path().to_owned(),
        config,
        model_manager: Arc::clone(&model_manager),
        runtimes: cookie_agent_runtime_api::RuntimeOptions::new(directory.path()),
    })
    .expect("open engine");
    (directory, Arc::new(Server::new(engine)))
}

fn approval_request() -> ApprovalRequest {
    let resource = PreparedApprovalResource {
        capability: PermissionAction::BASH,
        canonical: PreparedResourceIdentity::new("command:git-status")
            .expect("prepared resource identity"),
        binding_digest: PreparedResourceDigest::from_canonical_binding_bytes(b"git status"),
        binding_lifetime: PreparedBindingLifetime::ProcessLocal,
        boundary: ApprovalBoundary::CommandPrefix {
            prefix: "git status".into(),
        },
        source: ApprovalResourceSource::ModelRequest,
    };
    let resource_digest = resource.binding_digest.clone();
    let operation = PreparedOperationIdentity::new(
        Sha256Digest::of_bytes(b"normalized arguments"),
        vec![ApprovalCapability {
            action: PermissionAction::BASH,
            operation: PreparedCapabilityOperation::new("execute")
                .expect("prepared capability operation"),
        }],
        vec![resource],
        Sha256Digest::of_bytes(b"execution context"),
    )
    .expect("prepared operation");
    ApprovalRequest::new(
        ApprovalId::new_v7(),
        7,
        cookie_agent_protocol::ToolCallId::new_v7(),
        ApprovalTrigger::PermissionPolicy,
        operation,
        vec![ApprovalEvaluation {
            resource_digest,
            effect: PermissionEffect::Ask,
            trace: DecisionTrace {
                action: PermissionAction::BASH,
                normalized_resource: "git status".into(),
                candidates: vec![MatchedPermissionRule {
                    runtime: None,
                    source_layer: SafeCode::new("test").expect("safe code"),
                    action: PermissionAction::BASH,
                    resource: cookie_agent_protocol::WildcardPattern::new("git status")
                        .expect("wildcard"),
                    effect: PermissionEffect::Ask,
                }],
                effect: PermissionEffect::Ask,
                precedence_reason: "test".into(),
            },
        }],
        ApprovalConstraints {
            suggested_session_rules: Vec::new(),
            allow_once: true,
            allow_tree_grant: false,
            cancellable: true,
            expires_at: None,
        },
    )
    .expect("approval request")
}

fn input_event(session_id: SessionId, seq: u64, input: &str) -> StoredEvent {
    StoredEvent {
        engine_version: None,
        origin: None,
        session_id,
        run_id: None,
        seq,
        timestamp: Timestamp::now(),
        payload: EventPayload::UserInputAdmitted {
            content: input.into(),
        },
    }
}

#[test]
fn terminal_run_expires_pending_approvals() {
    let session = SessionId::new_v7();
    let run_id = cookie_agent_protocol::RunId::new_v7();
    let mut store = StateStore::default();
    store.apply_event(StoredEvent {
        engine_version: None,
        origin: None,
        session_id: session,
        run_id: Some(run_id),
        seq: 1,
        timestamp: Timestamp::now(),
        payload: EventPayload::ApprovalRequested {
            request: approval_request(),
        },
    });
    store.apply_event(StoredEvent {
        engine_version: None,
        origin: None,
        session_id: session,
        run_id: Some(run_id),
        seq: 2,
        timestamp: Timestamp::now(),
        payload: EventPayload::run_finished(cookie_agent_protocol::RunOutcome::completed(None)),
    });
    assert!(store.sessions[&session].approvals.is_empty());
}

#[tokio::test]
async fn app_draws_conversation_approval_tree_and_input() {
    let (_directory, server) = in_process_server();
    let client = server.connect_in_process();
    client.handshake().await.expect("handshake");
    let models = client.runtime_snapshot().await.expect("runtime snapshot");
    assert_eq!(
        models.snapshot.models[0].key.as_str(),
        "custom.gateway/arbitrary-model"
    );
    let session = client
        .create_session(SessionCreateParams::new(test_run_selection()))
        .await
        .expect("session")
        .session;
    let mut app = App::new(client).await.expect("TUI config");
    let request = approval_request();
    let approval_id = request.approval_id();
    app.store.apply_event(StoredEvent {
        engine_version: None,
        origin: None,
        session_id: session.session_id,
        run_id: Some(cookie_agent_protocol::RunId::new_v7()),
        seq: 4,
        timestamp: Timestamp::now(),
        payload: EventPayload::ApprovalRequested { request },
    });
    app.store.apply_event(StoredEvent {
        engine_version: None,
        origin: None,
        session_id: session.session_id,
        run_id: Some(cookie_agent_protocol::RunId::new_v7()),
        seq: 5,
        timestamp: Timestamp::now(),
        payload: EventPayload::approval_step(
            approval_id,
            cookie_agent_protocol::ApprovalStep::Escalated {
                reason_code: cookie_agent_protocol::ApprovalReasonCode::Escalated,
                expires_at: None,
            },
        ),
    });
    for (width, height) in [(40, 12), (80, 24), (160, 50)] {
        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).expect("test terminal");
        terminal
            .draw(|frame| app.draw_for_test(frame))
            .expect("app render");
        let buffer = terminal.backend().buffer();
        let rendered = (0..buffer.area.height)
            .flat_map(|y| (0..buffer.area.width).map(move |x| buffer[(x, y)].symbol().to_owned()))
            .collect::<String>();
        assert!(rendered.contains("Permission needed"));
        assert!(!rendered.contains("Agents"));
        if width >= 80 {
            assert!(rendered.contains("events ≥"));
        }
        if (width, height) == (80, 24) {
            // The approval docks over the composer, which has nothing to
            // take while the approval owns the keyboard.
            assert!(rendered.contains("git status"));
            assert!(!rendered.contains("primary • Arbitrary Model[base]"));
        }
    }
}

#[tokio::test]
async fn client_round_trips_handshake_create_and_event_replay_in_process() {
    let (_directory, server) = in_process_server();
    let client = server.connect_in_process();
    client.handshake().await.expect("handshake");
    let session = client
        .create_session(SessionCreateParams::new(test_run_selection()))
        .await
        .expect("create session")
        .session;
    let mut deliveries = client.subscribe_deliveries().expect("delivery receiver");
    client
        .subscribe_events(session.session_id, None)
        .await
        .expect("subscribe events");
    let mut replayed = Vec::new();
    loop {
        match deliveries.recv().await.expect("delivery") {
            crate::ClientDelivery::ReplayEvent { event, .. } => replayed.push(*event),
            crate::ClientDelivery::ReplayEnd { .. } => break,
            _ => {}
        }
    }
    assert!(!replayed.is_empty());
    assert!(
        replayed
            .iter()
            .all(|event| event.session_id == session.session_id)
    );
}

#[tokio::test]
async fn fresh_session_selection_discovers_skill_slash_commands() {
    let (_directory, server) = in_process_server_with_skills(true);
    let setup = server.clone().connect_in_process();
    setup.handshake().await.expect("setup handshake");
    let session = setup
        .create_session(SessionCreateParams::new(test_run_selection()))
        .await
        .expect("session")
        .session;
    setup
        .set_permission_mode(cookie_agent_protocol::SessionSetPermissionModeParams {
            session: session.session_id,
            mode: cookie_agent_protocol::PermissionMode::Yolo,
        })
        .await
        .expect("yolo mode");

    let observer = server.clone().connect_in_process();
    observer.handshake().await.expect("observer handshake");
    let mut deliveries = observer
        .subscribe_deliveries()
        .expect("observer deliveries");
    observer
        .subscribe_events(session.session_id, Some(1))
        .await
        .expect("observe session");

    let client = server.connect_in_process();
    client.handshake().await.expect("handshake");
    let mut app = App::new(client).await.expect("app");
    app.wait_for_skill_refresh_for_test().await;
    assert_eq!(app.skill_names_for_test(), ["fresh-skill"]);
    assert_eq!(app.skill_visible_for_test("fresh-skill"), Some(true));
    // Palette → skills → pick the skill → type its arguments → Enter.
    let key = |code, modifiers| crossterm::event::KeyEvent::new(code, modifiers);
    let none = crossterm::event::KeyModifiers::NONE;
    app.handle_key_for_test(key(
        crossterm::event::KeyCode::Char('p'),
        crossterm::event::KeyModifiers::CONTROL,
    ))
    .await;
    for character in "skills".chars() {
        app.handle_key_for_test(key(crossterm::event::KeyCode::Char(character), none))
            .await;
    }
    app.handle_key_for_test(key(crossterm::event::KeyCode::Enter, none))
        .await;
    assert!(
        app.palette_labels_for_test()
            .iter()
            .any(|label| label.contains("/fresh-skill <value>"))
    );
    app.handle_key_for_test(key(crossterm::event::KeyCode::Enter, none))
        .await;
    for character in "value".chars() {
        app.handle_key_for_test(key(crossterm::event::KeyCode::Char(character), none))
            .await;
    }
    app.handle_key_for_test(key(crossterm::event::KeyCode::Enter, none))
        .await;
    assert!(!app.palette_open_for_test());
    // A hang guard for a whole skill run, not a timing assertion: a loaded
    // Windows runner has taken more than 2 s.
    let loaded = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            let mut run_id = None;
            loop {
                let event = match deliveries.recv().await.expect("delivery") {
                    crate::ClientDelivery::Live { message, .. } => match message.as_ref() {
                        cookie_agent_protocol::EventSubscriptionMessage::Event { event } => {
                            Some(Box::new((**event).clone()))
                        }
                        _ => None,
                    },
                    crate::ClientDelivery::ReplayEvent { event, .. } => Some(event),
                    _ => None,
                };
                let Some(event) = event else { continue };
                if matches!(event.payload, EventPayload::RunStarted { .. }) {
                    run_id = event.run_id;
                }
                if matches!(event.payload, EventPayload::SkillLoaded { ref name, .. } if name == "fresh-skill") {
                    break run_id;
                }
            }
        })
        .await;
    let run_id = loaded
        .expect("fresh skill command timed out")
        .expect("skill run ID");
    // Cleanup only: under load the fast skill run may already be
    // finished, in which case the engine rejects the cancellation.
    let _ = observer
        .cancel_run(cookie_agent_protocol::RunCancelParams { run_id })
        .await;
}

#[tokio::test]
async fn events_carry_the_origin_of_the_connection_that_caused_them() {
    let (_directory, server) = in_process_server_with_skills(true);
    let observer = server.clone().connect_in_process();
    let observer_hello = observer.handshake().await.expect("observer handshake");
    let runner = server.connect_in_process();
    let runner_hello = runner
        .handshake_as(cookie_agent_protocol::ClientIdentity::generate(
            cookie_agent_protocol::ClientKind::new("tui").expect("client kind"),
        ))
        .await
        .expect("runner handshake");
    assert_ne!(observer_hello.origin, runner_hello.origin);
    assert!(runner_hello.origin.as_str().starts_with("client:tui-"));
    assert_eq!(runner.origin(), Some(runner_hello.origin.clone()));

    let session = runner
        .create_session(SessionCreateParams::new(test_run_selection()))
        .await
        .expect("session")
        .session;
    let mut deliveries = observer
        .subscribe_deliveries()
        .expect("observer deliveries");
    observer
        .subscribe_events(session.session_id, Some(1))
        .await
        .expect("subscribe events");
    runner
        .start_run(cookie_agent_protocol::RunStartParams {
            reset_fallback: false,
            session: session.session_id,
            client_run_id: cookie_agent_protocol::ClientRunId::new("origin-run")
                .expect("client run ID"),
            selection: test_run_selection(),
            content: "hello from the runner".into(),
        })
        .await
        .expect("start run");

    let submitted = tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            let event = match deliveries.recv().await.expect("observer delivery") {
                crate::ClientDelivery::Live { message, .. } => match *message {
                    cookie_agent_protocol::EventSubscriptionMessage::Event { event } => {
                        (*event).clone()
                    }
                    _ => continue,
                },
                crate::ClientDelivery::ReplayEvent { event, .. } => *event,
                _ => continue,
            };
            if matches!(event.payload, EventPayload::UserInputSubmitted { .. }) {
                break event;
            }
        }
    })
    .await
    .expect("submitted input timeout");
    assert_eq!(submitted.origin, Some(runner_hello.origin));
}

#[tokio::test]
async fn every_connection_hears_of_another_clients_sessions_and_permission_mode() {
    let (_directory, server) = in_process_server_with_skills(true);
    let observer = server.clone().connect_in_process();
    observer.handshake().await.expect("observer handshake");
    let mut deliveries = observer
        .subscribe_deliveries()
        .expect("observer deliveries");
    let other = server.connect_in_process();
    let other_hello = other.handshake().await.expect("other handshake");

    let session = other
        .create_session(SessionCreateParams::new(test_run_selection()))
        .await
        .expect("session")
        .session;
    other
        .set_permission_mode(cookie_agent_protocol::SessionSetPermissionModeParams {
            session: session.session_id,
            mode: cookie_agent_protocol::PermissionMode::Yolo,
        })
        .await
        .expect("set mode");

    // The observer never subscribed to the session, yet learns of both.
    let (mut created, mut mode_change) = (false, None);
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while !created || mode_change.is_none() {
            let crate::ClientDelivery::SessionsChanged(change) =
                deliveries.recv().await.expect("observer delivery")
            else {
                continue;
            };
            match *change {
                cookie_agent_protocol::SessionsChangedNotification::Upserted { session: meta }
                    if meta.session_id == session.session_id =>
                {
                    created = true;
                }
                cookie_agent_protocol::SessionsChangedNotification::PermissionModeChanged {
                    root_session_id,
                    mode,
                    changed_by,
                } if root_session_id == session.session_id => {
                    mode_change = Some((mode, changed_by));
                }
                _ => {}
            }
        }
    })
    .await
    .expect("session index notifications");
    assert_eq!(
        mode_change,
        Some((
            cookie_agent_protocol::PermissionMode::Yolo,
            other_hello.origin
        ))
    );
}

#[tokio::test]
async fn an_unsubscribed_session_sends_this_connection_nothing_more() {
    let (_directory, server) = in_process_server_with_skills(true);
    let watcher = server.clone().connect_in_process();
    watcher.handshake().await.expect("watcher handshake");
    let mut deliveries = watcher.subscribe_deliveries().expect("deliveries");
    let runner = server.connect_in_process();
    runner.handshake().await.expect("runner handshake");
    let session = runner
        .create_session(SessionCreateParams::new(test_run_selection()))
        .await
        .expect("session")
        .session;
    watcher
        .subscribe_events(session.session_id, Some(1))
        .await
        .expect("subscribe");
    assert!(
        watcher
            .unsubscribe_events(session.session_id)
            .await
            .expect("unsubscribe")
            .unsubscribed
    );
    assert!(
        !watcher
            .unsubscribe_events(session.session_id)
            .await
            .expect("repeated unsubscribe")
            .unsubscribed
    );
    while deliveries.try_recv().is_ok() {}
    runner
        .start_run(cookie_agent_protocol::RunStartParams {
            reset_fallback: false,
            session: session.session_id,
            client_run_id: cookie_agent_protocol::ClientRunId::new("unwatched").unwrap(),
            selection: test_run_selection(),
            content: "nobody is watching".into(),
        })
        .await
        .expect("start run");
    // Only daemon-wide notifications arrive; no session event does.
    let quiet = tokio::time::timeout(std::time::Duration::from_millis(300), async {
        loop {
            match deliveries.recv().await.expect("delivery") {
                crate::ClientDelivery::Live { .. }
                | crate::ClientDelivery::ReplayStart { .. }
                | crate::ClientDelivery::ReplayEvent { .. } => break,
                _ => {}
            }
        }
    })
    .await;
    assert!(
        quiet.is_err(),
        "a session event reached the unsubscribed connection"
    );
}

#[tokio::test]
async fn same_connection_approval_response_and_finalization_run_end_to_end() {
    const STAGE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

    // The model first writes another agent's memory, which no rule
    // allows, so the call waits on the user's approval; then it answers.
    let endpoint = tool_call_model(
        "memory_write",
        r#"{"memory":"agent://reviewer","content":"Approved by the user."}"#,
    )
    .await;
    let (_directory, server) = in_process_streaming_server(&endpoint);
    let setup = server.clone().connect_in_process();
    setup.handshake().await.expect("setup handshake");
    let session = setup
        .create_session(SessionCreateParams::new(test_run_selection()))
        .await
        .expect("session")
        .session;
    setup
        .set_permission_mode(cookie_agent_protocol::SessionSetPermissionModeParams {
            session: session.session_id,
            mode: cookie_agent_protocol::PermissionMode::Ask,
        })
        .await
        .expect("ask mode");

    let observer = server.clone().connect_in_process();
    observer.handshake().await.expect("observer handshake");
    let mut deliveries = observer
        .subscribe_deliveries()
        .expect("observer deliveries");
    observer
        .subscribe_events(session.session_id, Some(1))
        .await
        .expect("subscribe events");
    let runner = server.connect_in_process();
    runner.handshake().await.expect("runner handshake");
    let started = match runner
        .start_run(cookie_agent_protocol::RunStartParams {
            reset_fallback: false,
            session: session.session_id,
            client_run_id: cookie_agent_protocol::ClientRunId::new(format!(
                "approval-e2e-{}",
                uuid::Uuid::now_v7()
            ))
            .expect("client run ID"),
            selection: test_run_selection(),
            content: "run the command".into(),
        })
        .await
    {
        Ok(started) => started,
        Err(error) => panic!(
            "start run failed: {:?} {error} ({:?})",
            error.error_code(),
            error.detail()
        ),
    };

    let request =
        tokio::time::timeout(STAGE_TIMEOUT, async {
            let mut request = None;
            loop {
                let event = match deliveries.recv().await.expect("escalation delivery") {
                    crate::ClientDelivery::Live { message, .. } => match message.as_ref() {
                        cookie_agent_protocol::EventSubscriptionMessage::Event { event } => {
                            Some(Box::new((**event).clone()))
                        }
                        _ => None,
                    },
                    crate::ClientDelivery::ReplayEvent { event, .. } => Some(event),
                    _ => None,
                };
                let Some(event) = event else { continue };
                if let EventPayload::ApprovalRequested { request: approval } = &event.payload {
                    request = Some(approval.clone());
                }
                if let EventPayload::ApprovalStep {
                    approval_id,
                    step:
                        cookie_agent_protocol::Open::Known(
                            cookie_agent_protocol::ApprovalStep::Escalated { .. },
                        ),
                    ..
                } = event.payload
                {
                    let request = request.expect("escalation followed its approval request");
                    assert_eq!(request.approval_id(), approval_id);
                    break request;
                }
            }
        })
        .await
        .expect("approval escalation event timed out");

    let request_revision = serde_json::to_value(&request).expect("approval JSON")["revision"]
        .as_u64()
        .expect("approval revision");
    // Production clones its subscribed client for the response RPC while
    // the UI task keeps draining the original delivery receiver.
    let approver = observer.clone();
    let response_request = request.clone();
    let response = tokio::spawn(async move {
        approver
            .respond_approval(cookie_agent_protocol::ApprovalRespondParams {
                session_rule: None,
                session: session.session_id,
                approval_id: response_request.approval_id(),
                request_revision,
                operation_fingerprint: response_request.operation_fingerprint().clone(),
                client_response_id: cookie_agent_protocol::ClientResponseId::new(
                    uuid::Uuid::now_v7().to_string(),
                )
                .expect("response ID"),
                decision: cookie_agent_protocol::ApprovalUserDecision::ApproveOnce,
                feedback: None,

                agent_option: None,
            })
            .await
    });
    let response_stage = tokio::time::timeout(STAGE_TIMEOUT, response);
    let finalization_stage = tokio::time::timeout(STAGE_TIMEOUT, async {
        loop {
            let event = match deliveries.recv().await.expect("finalization delivery") {
                crate::ClientDelivery::Live { message, .. } => match message.as_ref() {
                    cookie_agent_protocol::EventSubscriptionMessage::Event { event } => {
                        Some(Box::new((**event).clone()))
                    }
                    _ => None,
                },
                crate::ClientDelivery::ReplayEvent { event, .. } => Some(event),
                _ => None,
            };
            let Some(event) = event else { continue };
            if let EventPayload::ApprovalFinalized {
                approval_id,
                outcome:
                    cookie_agent_protocol::Open::Known(
                        cookie_agent_protocol::ApprovalFinalization::Decided { decision, .. },
                    ),
                ..
            } = event.payload
                && approval_id == request.approval_id()
            {
                assert_eq!(
                    decision.outcome,
                    cookie_agent_protocol::ApprovalFinalOutcome::Approved
                );
                break;
            }
        }
    });
    let (response, finalized) = tokio::join!(response_stage, finalization_stage);
    response
        .expect("same-connection approval response RPC timed out")
        .expect("approval response task panicked")
        .expect("approve the memory write");
    finalized.expect("approval finalization event timed out");

    tokio::time::timeout(STAGE_TIMEOUT, async {
        loop {
            let event = match deliveries.recv().await.expect("tool delivery") {
                crate::ClientDelivery::Live { message, .. } => match message.as_ref() {
                    cookie_agent_protocol::EventSubscriptionMessage::Event { event } => {
                        Some(Box::new((**event).clone()))
                    }
                    _ => None,
                },
                crate::ClientDelivery::ReplayEvent { event, .. } => Some(event),
                _ => None,
            };
            let Some(event) = event else { continue };
            if matches!(event.payload, EventPayload::ToolCallTerminated { .. }) {
                break;
            }
        }
    })
    .await
    .expect("the approved call's end timed out");
    runner
        .cancel_run(cookie_agent_protocol::RunCancelParams {
            run_id: started.run_id,
        })
        .await
        .expect("cancel test run");
}

#[tokio::test]
async fn local_startup_creates_a_fresh_root_while_attach_keeps_existing_selection() {
    let (_directory, server) = in_process_server();
    let setup = server.clone().connect_in_process();
    setup.handshake().await.expect("setup handshake");
    let existing = setup
        .create_session(SessionCreateParams::new(test_run_selection()))
        .await
        .expect("existing session")
        .session;

    let attached = server.clone().connect_in_process();
    attached.handshake().await.expect("attach handshake");
    let attached_app = App::new(attached).await.expect("attached TUI config");
    assert_eq!(attached_app.store.sessions.len(), 1);
    assert!(
        attached_app
            .store
            .sessions
            .contains_key(&existing.session_id)
    );

    let local = server.connect_in_process();
    local.handshake().await.expect("local handshake");
    let local_app = App::new_with_new_session(local)
        .await
        .expect("local TUI config");
    assert!(local_app.store.sessions.is_empty());
}

#[test]
fn state_store_reduces_events_and_surfaces_gap_cursor() {
    let session = SessionId::new_v7();
    let mut store = StateStore::default();
    store.apply_event(input_event(session, 1, "hello"));
    // Replayed duplicate is ignored, preserving the projection.
    store.apply_event(input_event(session, 1, "duplicate"));
    assert_eq!(store.sessions[&session].last_seq, 1);
    assert_eq!(
        store.apply_subscription(EventSubscriptionMessage::Gap {
            session_id: session,
            last_delivered_seq: 1,
        }),
        Some(1)
    );
}

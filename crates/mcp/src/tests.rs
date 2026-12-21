use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use cookie_agent_config::{LoadedMcpServer, McpServerConfig, McpServerSource};
use cookie_agent_protocol::{
    AgentId, CancellationCapability, DisplayBlock, DisplayDelta, Modality, ModelCapabilities, Open,
    ReplayCapability, RunId, SessionId, ToolCallId,
};
use rmcp::model::Tool;
use serde_json::{Map, Value, json};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use cookie_agent_runtime_api::{
    ProgressSink, SessionToolContext, ToolArtifacts, ToolCall, ToolExecutionContext,
    ToolPreparationContext, ToolProgress, ToolProvider as _, TurnAgentContext,
};

use crate::eventually::{eventually, eventually_some};

use super::{
    MAX_INSTRUCTIONS_CHARS, McpRegistry, McpRegistryOptions, McpServerFailure, McpServerState,
    TOOL_LIST_DEBOUNCE, bounded_instructions, convert_tool, sanitize_name,
};

#[cfg(unix)]
const PYTHON: &str = "python3";
#[cfg(windows)]
const PYTHON: &str = "python";

/// Bound for polling a fixture towards an expected state. Passing tests stop
/// polling as soon as it is reached; loaded CI runners need the headroom.
const WAIT: Duration = Duration::from_secs(30);

/// Attachment bytes a test call retained, by digest.
#[derive(Debug, Default)]
struct MemoryArtifacts {
    blobs: std::sync::Mutex<Vec<Vec<u8>>>,
}

#[async_trait::async_trait]
impl ToolArtifacts for MemoryArtifacts {
    fn retain(
        &self,
        _session: SessionId,
        content: &[u8],
    ) -> Result<(cookie_agent_protocol::ArtifactReference, String), crate::ToolError> {
        let digest = cookie_agent_protocol::Sha256Digest::of_bytes(content)
            .as_str()
            .to_owned();
        self.blobs.lock().unwrap().push(content.to_vec());
        Ok((
            cookie_agent_runtime_api::protocol::artifact_reference(&digest),
            digest,
        ))
    }

    async fn read_page(
        self: Arc<Self>,
        _session: SessionId,
        _target: cookie_agent_protocol::ArtifactReadTarget,
        _request: cookie_agent_runtime_api::text_tools::LineRequest,
    ) -> Result<cookie_agent_runtime_api::ArtifactReadPage, crate::ToolError> {
        Err(crate::ToolError::execution(
            "no artifact reads in MCP tests",
        ))
    }
}

fn memory_artifacts() -> Arc<MemoryArtifacts> {
    Arc::new(MemoryArtifacts::default())
}

fn fixture_config() -> McpServerConfig {
    McpServerConfig {
        command: Some(PYTHON.into()),
        args: vec![
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests")
                .join("fixtures")
                .join("mcp_server.py")
                .to_string_lossy()
                .into_owned(),
        ],
        env: BTreeMap::new(),
        cwd: None,
        url: None,
        headers: BTreeMap::new(),
        oauth: Default::default(),
        enabled: true,
        // Generous: under a loaded parallel test run (Windows CI especially)
        // starting Python and completing the handshake can take seconds. No
        // test relies on this timeout firing; slow-list tests cancel instead.
        timeout_ms: Some(30_000),
        scope: None,
        include_tools: None,
        exclude_tools: Vec::new(),
        always_load: false,
        always_load_tools: Vec::new(),
        instructions: true,
    }
}

fn registry(source: McpServerSource) -> McpRegistry {
    McpRegistry::new(
        BTreeMap::from([(
            "fixture".into(),
            LoadedMcpServer {
                source,
                config: fixture_config(),
            },
        )]),
        McpRegistryOptions::default(),
    )
    .expect("MCP registry")
}

fn notification_fixture_config(
    directory: &tempfile::TempDir,
    notifications: usize,
    relist_name: &str,
) -> McpServerConfig {
    let mut config = fixture_config();
    config.args = vec![
            "-c".into(),
            r#"import json
import os
import sys

count = 0
for line in sys.stdin:
    message = json.loads(line)
    method = message.get("method")
    request_id = message.get("id")
    if method == "server/discover":
        print(json.dumps({"jsonrpc":"2.0","id":request_id,"error":{"code":-32601,"message":"legacy"}}), flush=True)
    elif method == "initialize":
        print(json.dumps({"jsonrpc":"2.0","id":request_id,"result":{"protocolVersion":"2025-11-25","capabilities":{"tools":{"listChanged":True}},"serverInfo":{"name":"debounce-fixture","version":"1.0"}}}), flush=True)
    elif method == "tools/list":
        count += 1
        with open(os.environ["MCP_LIST_COUNT_FILE"], "w", encoding="utf-8") as count_file:
            count_file.write(str(count))
        name = "old" if count == 1 else os.environ["MCP_RELIST_NAME"]
        tools = [{"name":name,"description":"stable","inputSchema":{"type":"object","properties":{}}}]
        print(json.dumps({"jsonrpc":"2.0","id":request_id,"result":{"tools":tools}}), flush=True)
        if count == 1:
            for _ in range(int(os.environ["MCP_NOTIFICATION_COUNT"])):
                print(json.dumps({"jsonrpc":"2.0","method":"notifications/tools/list_changed"}), flush=True)
"#
            .into(),
        ];
    config.env.insert(
        "MCP_LIST_COUNT_FILE".into(),
        directory
            .path()
            .join("list-count")
            .to_string_lossy()
            .into_owned(),
    );
    config
        .env
        .insert("MCP_NOTIFICATION_COUNT".into(), notifications.to_string());
    config
        .env
        .insert("MCP_RELIST_NAME".into(), relist_name.into());
    config
}

fn list_count(directory: &tempfile::TempDir) -> usize {
    std::fs::read_to_string(directory.path().join("list-count"))
        .ok()
        .and_then(|count| count.parse().ok())
        .unwrap_or(0)
}

async fn wait_for_list_count(directory: &tempfile::TempDir, expected: usize) {
    eventually(WAIT, format!("tools/list count {expected}"), || {
        list_count(directory) >= expected
    })
    .await;
}

async fn wait_until_debounce_armed(armed: &AtomicU64, expected: u64) {
    const MAX_YIELDS: usize = 10_000;

    for _ in 0..MAX_YIELDS {
        if armed.load(Ordering::Acquire) >= expected {
            return;
        }
        tokio::task::yield_now().await;
    }
    let observed = armed.load(Ordering::Acquire);
    panic!(
        "debounce worker did not arm: expected counter >= {expected}, observed {observed} after {MAX_YIELDS} yields"
    );
}

fn turn_context() -> Arc<TurnAgentContext> {
    Arc::new(make_turn_context(
        cookie_agent_protocol::AdaptorId::OPENAI_CHAT,
        false,
    ))
}

fn make_turn_context(
    adapter: cookie_agent_protocol::AdaptorId,
    with_image: bool,
) -> TurnAgentContext {
    let image = with_image.then_some((
        cookie_agent_protocol::MediaKind::Image,
        Modality::Image,
        "image/png",
        20 * 1024 * 1024,
    ));
    make_turn_context_with(adapter, image.into_iter().collect())
}

/// A turn whose model accepts `media`: each a kind, its modality, one media
/// type, and its byte limit.
fn make_turn_context_with(
    adapter: cookie_agent_protocol::AdaptorId,
    media: Vec<(cookie_agent_protocol::MediaKind, Modality, &str, u64)>,
) -> TurnAgentContext {
    let mut capabilities = ModelCapabilities {
        input: [Modality::Text].into_iter().collect(),
        output: [Modality::Text].into_iter().collect(),
        context_tokens: 8_192,
        output_tokens: 2_048,
        tool_calling: true,
        parallel_tool_calls: true,
        structured_output: false,
        reasoning: false,
        temperature: true,
        top_p: true,
        seed: false,
        native_replay: ReplayCapability::Optional,
        cancellation: CancellationCapability::LocalOnly,
        media: BTreeMap::new(),
    };
    for (kind, modality, mime_type, max_bytes) in media {
        capabilities.input.insert(modality);
        capabilities.media.insert(
            kind,
            cookie_agent_protocol::MediaCapability {
                mime_types: [cookie_agent_protocol::MimeType::new(mime_type).expect("mime")]
                    .into_iter()
                    .collect(),
                max_bytes,
                max_count: 1,
            },
        );
    }
    TurnAgentContext {
        agent: AgentId::new("test").expect("agent"),
        model: "test/model".parse().expect("model key"),
        input_media: cookie_agent_runtime_api::media::tool_input_media(
            match adapter.as_str() {
                "anthropic" => cookie_agent_runtime_api::AdapterFamily::AnthropicCompatible,
                "openai-compatible" => cookie_agent_runtime_api::AdapterFamily::OpenaiCompatible,
                "google-gemini" => cookie_agent_runtime_api::AdapterFamily::GoogleGemini,
                _ => cookie_agent_runtime_api::AdapterFamily::OpenaiChat,
            },
            &capabilities,
        ),
        adapter,
    }
}

async fn execute(
    registry: &McpRegistry,
    name: &str,
    arguments: Value,
) -> cookie_agent_protocol::PersistedToolResult {
    try_execute(registry, name, arguments)
        .await
        .expect("execute MCP call")
}

async fn try_execute(
    registry: &McpRegistry,
    name: &str,
    arguments: Value,
) -> Result<cookie_agent_protocol::PersistedToolResult, crate::ToolError> {
    let (progress_tx, _progress_rx) = mpsc::channel(8);
    try_execute_with_progress(
        registry,
        name,
        arguments,
        ToolCallId::new_v7(),
        progress_tx,
        CancellationToken::new(),
    )
    .await
}

async fn try_execute_with_progress(
    registry: &McpRegistry,
    name: &str,
    arguments: Value,
    call_id: ToolCallId,
    progress_tx: mpsc::Sender<ToolProgress>,
    cancellation: CancellationToken,
) -> Result<cookie_agent_protocol::PersistedToolResult, crate::ToolError> {
    let prepared = registry
        .prepare(
            ToolPreparationContext {
                session: SessionId::new_v7(),
                run: RunId::new_v7(),
                origin: cookie_agent_runtime_api::ToolOrigin::Runtime(std::sync::Arc::new(
                    cookie_agent_runtime_api::RuntimeInfo::global(),
                )),
                turn_context: turn_context(),
            },
            ToolCall {
                id: call_id,
                name: name.into(),
                arguments,
            },
        )
        .await
        .expect("prepare MCP call");
    let executor = prepared
        .executor()
        .lock()
        .await
        .take()
        .expect("prepared executor");
    executor.revalidate().await.expect("revalidate MCP call");
    executor
        .execute(ToolExecutionContext {
            background: false,
            session: SessionId::new_v7(),
            run: RunId::new_v7(),
            progress: ProgressSink::new(progress_tx),
            cancellation,
            turn_context: turn_context(),
            artifacts: memory_artifacts(),
            detach: cookie_agent_runtime_api::DetachPoint::channel().0,
            producers: None,
        })
        .await
        .map(|completion| {
            completion
                .into_result_for_test()
                .expect("terminal MCP output")
        })
}

#[test]
fn names_are_sanitized_without_prefix() {
    assert_eq!(sanitize_name("git hub"), "git_hub");
    assert_eq!(sanitize_name("search/repos"), "search_repos");
}

#[test]
fn tool_result_retains_only_distinct_structured_content() {
    let (progress_tx, _progress_rx) = tokio::sync::mpsc::channel(1);
    let context = ToolExecutionContext {
        background: false,
        session: SessionId::new_v7(),
        run: RunId::new_v7(),
        progress: ProgressSink::new(progress_tx),
        cancellation: CancellationToken::new(),
        turn_context: Arc::new(make_turn_context(
            cookie_agent_protocol::AdaptorId::ANTHROPIC,
            false,
        )),
        artifacts: memory_artifacts(),
        detach: cookie_agent_runtime_api::DetachPoint::channel().0,
        producers: None,
    };
    let structured = json!({"a": 1, "b": [2]});
    for (texts, data, retain) in [
        (vec!["plain text"], None, false),
        (vec![r#"{"a":1,"b":[2]}"#], Some(structured.clone()), false),
        (
            vec!["{\n  \"b\": [2], \"a\": 1\n}"],
            Some(structured.clone()),
            false,
        ),
        (
            vec!["summary", r#"{"a":1,"b":[2]}"#],
            Some(structured.clone()),
            false,
        ),
        (
            vec!["{\"a\":1,", "\"b\":[2]}"],
            Some(structured.clone()),
            false,
        ),
        (vec![r#"{"a":3,"b":[2]}"#], Some(structured.clone()), true),
        (vec!["plain text"], Some(structured.clone()), true),
        (vec![], Some(structured), true),
    ] {
        let mut result = rmcp::model::CallToolResult::success(
            texts
                .iter()
                .map(|text| rmcp::model::ContentBlock::text(*text))
                .collect(),
        );
        result.structured_content = data.clone();
        let mapped = super::map_tool_result(&context, "structured", result).unwrap();
        assert_eq!(mapped.output, texts.join("\n"));
        let expected = if retain {
            json!({"mcp": {"is_error": false, "structured_content": data}})
        } else {
            json!({"mcp": {"is_error": false}})
        };
        assert_eq!(mapped.metadata, expected);
        assert!(mapped.attachments.is_empty());
        // Clients see the text as one block and distinct structured content
        // as JSON.
        let mut display = Vec::new();
        if !texts.is_empty() {
            display.push(Open::Known(DisplayBlock::text(texts.join("\n"))));
        }
        if retain {
            display.push(Open::Known(DisplayBlock::Json {
                value: data.clone().unwrap(),
            }));
        }
        assert_eq!(mapped.display, display);
    }
}

#[test]
fn base64_attachments_follow_the_media_gate() {
    use base64::Engine as _;
    use cookie_agent_protocol::AdaptorId;

    const PNG: &[u8] = &[
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x04, 0x00, 0x00, 0x00, 0xb5,
        0x1c, 0x0c, 0x02, 0x00, 0x00, 0x00, 0x0b, 0x49, 0x44, 0x41, 0x54, 0x78, 0xda, 0x63, 0x64,
        0xf8, 0x0f, 0x00, 0x01, 0x05, 0x01, 0x01, 0x27, 0x18, 0xe3, 0x66, 0x00, 0x00, 0x00, 0x00,
        0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
    ];
    let data = base64::engine::general_purpose::STANDARD.encode(PNG);
    let (progress_tx, _progress_rx) = tokio::sync::mpsc::channel(1);
    let context = |turn: TurnAgentContext| ToolExecutionContext {
        background: false,
        session: SessionId::new_v7(),
        run: RunId::new_v7(),
        progress: ProgressSink::new(progress_tx.clone()),
        cancellation: CancellationToken::new(),
        turn_context: Arc::new(turn),
        artifacts: memory_artifacts(),
        detach: cookie_agent_runtime_api::DetachPoint::channel().0,
        producers: None,
    };

    let rejected = super::retain_base64_attachment(
        &context(make_turn_context(AdaptorId::ANTHROPIC, false)),
        "image/png".into(),
        &data,
    )
    .expect_err("incapable model must reject");
    assert!(
        matches!(&rejected, super::McpAttachmentError::Gated(message) if message.contains("does not accept image inputs")),
        "unexpected error: {rejected:?}"
    );

    super::retain_base64_attachment(
        &context(make_turn_context(AdaptorId::ANTHROPIC, true)),
        "image/png".into(),
        &data,
    )
    .expect("capable model must retain");

    let retained = super::retain_base64_attachment(
        &context(make_turn_context(AdaptorId::OPENAI_CHAT, true)),
        "image/png".into(),
        &data,
    )
    .expect("user-turn image must retain");
    assert_eq!(
        retained.delivery,
        cookie_agent_runtime_api::media::AttachmentGate::DeliverViaUserTurn
    );

    let video_turn = |adapter| {
        make_turn_context_with(
            adapter,
            vec![(
                cookie_agent_protocol::MediaKind::Video,
                Modality::Video,
                "video/mp4",
                1024,
            )],
        )
    };
    let mut video = 16_u32.to_be_bytes().to_vec();
    video.extend_from_slice(b"ftypisom");
    video.extend_from_slice(&[0; 4]);
    let encoded_video = base64::engine::general_purpose::STANDARD.encode(video);

    let rejected = super::retain_base64_attachment(
        &context(video_turn(AdaptorId::OPENAI_CHAT)),
        "video/mp4".into(),
        &encoded_video,
    )
    .expect_err("undeliverable family must reject");
    assert!(
        matches!(&rejected, super::McpAttachmentError::Gated(message) if message.contains("does not accept video inputs")),
        "unexpected error: {rejected:?}"
    );

    let video_context = context(video_turn(AdaptorId::OPENAI_COMPATIBLE));
    let retained =
        super::retain_base64_attachment(&video_context, "video/mp4".into(), &encoded_video)
            .expect("user-turn video must retain");
    assert_eq!(
        retained.delivery,
        cookie_agent_runtime_api::media::AttachmentGate::DeliverViaUserTurn
    );

    let result: rmcp::model::CallToolResult = serde_json::from_value(serde_json::json!({
        "content": [{
            "type": "resource",
            "resource": {
                "uri": "file:///clip.mp4",
                "mimeType": "video/mp4",
                "blob": encoded_video
            }
        }]
    }))
    .expect("MCP blob result");
    let mapped =
        super::map_tool_result(&video_context, "video", result).expect("map MCP video result");
    assert_eq!(mapped.metadata, json!({"mcp": {"is_error": false}}));
    assert!(mapped.attachments.is_empty());
    assert!(matches!(
        mapped.additional_messages[0].content.as_slice(),
        [cookie_agent_protocol::ToolEmittedContent::File(attachment)]
            if attachment.mime_type.as_str() == "video/mp4"
    ));

    let ordinary = super::map_tool_result(
        &video_context,
        "text",
        rmcp::model::CallToolResult::success(vec![rmcp::model::ContentBlock::text("plain")]),
    )
    .expect("map ordinary MCP result");
    assert!(ordinary.additional_messages.is_empty());

    let audio_turn = make_turn_context_with(
        AdaptorId::GOOGLE_GEMINI,
        vec![(
            cookie_agent_protocol::MediaKind::Audio,
            Modality::Audio,
            "audio/mpeg",
            1024,
        )],
    );
    let audio_context = context(audio_turn);
    let encoded_audio = base64::engine::general_purpose::STANDARD.encode(b"ID3payload");
    let audio =
        super::retain_base64_attachment(&audio_context, "audio/mpeg".into(), &encoded_audio)
            .expect("MCP audio must retain");
    assert_eq!(audio.attachment.mime_type.as_str(), "audio/mpeg");
    assert_eq!(
        audio.delivery,
        cookie_agent_runtime_api::media::AttachmentGate::DeliverViaUserTurn
    );

    let octet_stream: rmcp::model::CallToolResult = serde_json::from_value(serde_json::json!({
        "content": [{
            "type": "resource",
            "resource": {
                "uri": "file:///pixel.bin",
                "mimeType": "application/octet-stream",
                "blob": data
            }
        }]
    }))
    .expect("MCP octet-stream blob result");
    let mapped = super::map_tool_result(
        &context(make_turn_context(AdaptorId::ANTHROPIC, true)),
        "blob",
        octet_stream,
    )
    .expect("sniffed octet-stream blob must map");
    assert_eq!(mapped.attachments[0].mime_type.as_str(), "image/png");
    assert_eq!(mapped.metadata, json!({"mcp": {"is_error": false}}));
    assert!(!mapped.output.contains(&data));
    // Clients see the retained attachment in place of its placeholder.
    assert_eq!(
        mapped.display,
        [Open::Known(DisplayBlock::Media {
            artifact: mapped.attachments[0].artifact_ref(),
            alt: None,
        })]
    );
}

#[test]
fn tool_result_caps_combined_attachments_and_degrades_overflow_inline() {
    use base64::Engine as _;
    use cookie_agent_protocol::AdaptorId;

    const PNG: &[u8] = &[
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x04, 0x00, 0x00, 0x00, 0xb5,
        0x1c, 0x0c, 0x02, 0x00, 0x00, 0x00, 0x0b, 0x49, 0x44, 0x41, 0x54, 0x78, 0xda, 0x63, 0x64,
        0xf8, 0x0f, 0x00, 0x01, 0x05, 0x01, 0x01, 0x27, 0x18, 0xe3, 0x66, 0x00, 0x00, 0x00, 0x00,
        0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
    ];
    let data = base64::engine::general_purpose::STANDARD.encode(PNG);
    let content = (0..=cookie_agent_protocol::PersistedToolResult::MAX_ATTACHMENTS)
        .map(|_| {
            serde_json::json!({
                "type": "image",
                "mimeType": "image/png",
                "data": data
            })
        })
        .collect::<Vec<_>>();
    let result = serde_json::from_value(serde_json::json!({ "content": content }))
        .expect("oversized MCP attachment result");
    let (progress_tx, _progress_rx) = tokio::sync::mpsc::channel(1);
    let context = ToolExecutionContext {
        background: false,
        session: SessionId::new_v7(),
        run: RunId::new_v7(),
        progress: ProgressSink::new(progress_tx),
        cancellation: CancellationToken::new(),
        turn_context: Arc::new(make_turn_context(AdaptorId::ANTHROPIC, true)),
        artifacts: memory_artifacts(),
        detach: cookie_agent_runtime_api::DetachPoint::channel().0,
        producers: None,
    };

    let mapped = super::map_tool_result(&context, "images", result).expect("bounded result");
    assert_eq!(
        mapped.attachments.len(),
        cookie_agent_protocol::PersistedToolResult::MAX_ATTACHMENTS
    );
    assert!(mapped.additional_messages.is_empty());
    assert_eq!(
        mapped
            .output
            .lines()
            .filter(|line| line.contains("combined attachment limit reached"))
            .count(),
        1
    );
    mapped.validate().expect("bounded MCP result validates");
}

#[test]
fn tool_specs_force_closed_object_schema_and_keep_defs() {
    let tool = Tool::new(
        "search/repos",
        "Search repositories.",
        Arc::new(Map::from_iter([
            ("$defs".into(), json!({"Query":{"type":"string"}})),
            (
                "properties".into(),
                json!({"query":{"$ref":"#/$defs/Query"}}),
            ),
        ])),
    );
    let converted = convert_tool("git hub", "git_hub", tool).expect("tool conversion");
    assert_eq!(converted.spec.name, "git_hub_search_repos");
    assert_eq!(converted.spec.permission_name.as_deref(), Some("mcp"));
    assert_eq!(converted.spec.parameters["type"], "object");
    assert_eq!(converted.spec.parameters["additionalProperties"], false);
    assert!(converted.spec.parameters.get("$defs").is_some());
    assert_eq!(converted.spec.description, "[git hub] Search repositories.");
}

#[tokio::test]
async fn stdio_lists_calls_and_refreshes_tools() {
    let registry = registry(McpServerSource::UserFile);
    let server = registry.server("fixture").expect("fixture server");
    server.connect().await.expect("connect fixture");
    let specs = registry
        .tools_for_session(&SessionToolContext::new(SessionId::new_v7()))
        .expect("MCP tools");
    assert_eq!(specs.len(), 2);
    assert!(specs.iter().any(|tool| tool.name == "fixture_echo_text"));

    let result = execute(&registry, "fixture_echo_text", json!({"text":"refresh"})).await;
    assert_eq!(result.output, "refresh");
    assert_eq!(result.metadata, json!({"mcp": {"is_error": false}}));

    eventually(WAIT, "tools/list_changed refresh", || {
        tool_names(&registry).contains(&"fixture_new_tool".to_owned())
    })
    .await;

    let error = execute(&registry, "fixture_fail", json!({})).await;
    assert_eq!(error.output, "fixture failure");
    assert_eq!(error.metadata, json!({"mcp": {"is_error": true}}));
    registry.shutdown().await;
}

/// A call that times out tells the server with `notifications/cancelled`,
/// and the connection keeps serving calls.
#[tokio::test]
async fn a_call_that_times_out_tells_the_server() {
    let directory = tempfile::tempdir().expect("temp directory");
    let cancel_file = directory.path().join("cancelled.jsonl");
    let mut config = fixture_config();
    config.timeout_ms = Some(300);
    config.env.insert(
        "MCP_FIXTURE_CANCEL_FILE".into(),
        cancel_file.to_string_lossy().into_owned(),
    );
    let registry = McpRegistry::new(
        BTreeMap::from([(
            "fixture".into(),
            LoadedMcpServer {
                source: McpServerSource::UserFile,
                config,
            },
        )]),
        McpRegistryOptions::default(),
    )
    .expect("MCP registry");
    registry
        .server("fixture")
        .expect("fixture server")
        .connect()
        .await
        .expect("connect fixture");
    let error = try_execute(&registry, "fixture_echo_text", json!({"text":"hang"}))
        .await
        .expect_err("the call times out");
    // A timeout, naming the server and the tool it did not answer.
    assert!(matches!(error, crate::ToolError::Timeout(_)), "{error:?}");
    assert!(error.to_string().contains("`fixture`"), "{error}");
    assert!(error.to_string().contains("`echo/text`"), "{error}");
    let cancelled = eventually_some(WAIT, "the server hears the cancellation", || {
        std::fs::read_to_string(&cancel_file)
            .ok()
            .filter(|text| !text.is_empty())
    })
    .await;
    let params: Value = serde_json::from_str(cancelled.lines().next().unwrap()).unwrap();
    assert_eq!(params["reason"], "tool call timed out");
    let result = execute(&registry, "fixture_echo_text", json!({"text":"still here"})).await;
    assert_eq!(result.output, "still here");
    registry.shutdown().await;
}

async fn progress_registry() -> McpRegistry {
    let mut config = fixture_config();
    config.timeout_ms = Some(300_000);
    config.env.insert("MCP_FIXTURE_PROGRESS".into(), "1".into());
    let registry = McpRegistry::new(
        BTreeMap::from([(
            "fixture".into(),
            LoadedMcpServer {
                source: McpServerSource::UserFile,
                config,
            },
        )]),
        McpRegistryOptions::default(),
    )
    .expect("MCP registry");
    registry
        .server("fixture")
        .expect("fixture server")
        .connect()
        .await
        .expect("connect fixture");
    registry
}

pub(super) fn assert_progress(item: ToolProgress, call_id: ToolCallId, text: &str) {
    assert_eq!(item.tool_call_id, call_id);
    assert_eq!(item.message, text);
    assert!(matches!(
        item.display,
        Some(DisplayDelta::Append { index: 0, text: append, stream: None }) if append == text
    ));
}

async fn assert_immediate_peer_progress(registry: &McpRegistry) {
    let call_id = ToolCallId::new_v7();
    let (tx, mut rx) = mpsc::channel(8);
    let result = tokio::time::timeout(
        WAIT,
        try_execute_with_progress(
            registry,
            "fixture_echo_text",
            json!({"text":"progress-peer"}),
            call_id,
            tx,
            CancellationToken::new(),
        ),
    )
    .await
    .expect("peer call completes without waiting for another call's progress")
    .expect("peer call succeeds");
    assert_eq!(result.output, "progress-peer");
    for step in 0..3 {
        assert_progress(
            rx.try_recv().expect("progress precedes the result"),
            call_id,
            &format!("progress-peer-{step}"),
        );
    }
    assert_eq!(
        rx.try_recv().unwrap_err(),
        mpsc::error::TryRecvError::Disconnected
    );
}

#[tokio::test]
async fn progress_routes_immediately_and_in_order_with_an_unrelated_stalled_sink() {
    let registry = progress_registry().await;
    for abort in [false, true] {
        let call_id = ToolCallId::new_v7();
        let cancellation = CancellationToken::new();
        let (tx, mut rx) = mpsc::channel(1);
        let held = tokio::spawn({
            let registry = registry.clone();
            let cancellation = cancellation.clone();
            async move {
                try_execute_with_progress(
                    &registry,
                    "fixture_echo_text",
                    json!({"text": "progress-hold"}),
                    call_id,
                    tx,
                    cancellation,
                )
                .await
            }
        });
        eventually(WAIT, "the held call fills its sink", || !rx.is_empty()).await;
        assert_immediate_peer_progress(&registry).await;
        assert!(!held.is_finished());
        if abort {
            held.abort();
            assert!(
                held.await
                    .expect_err("held call was dropped")
                    .is_cancelled()
            );
        } else {
            cancellation.cancel();
            let error = tokio::time::timeout(WAIT, held)
                .await
                .expect("cancellation does not wait for the full progress sink")
                .expect("held task joined")
                .expect_err("held call cancelled");
            assert!(error.to_string().contains("cancelled"), "{error}");
        }
        assert_progress(rx.try_recv().unwrap(), call_id, "held-0");
        assert_eq!(
            rx.try_recv().unwrap_err(),
            mpsc::error::TryRecvError::Disconnected
        );
        // The fixture still sends to the previous held token during this call.
        assert_immediate_peer_progress(&registry).await;
    }
    registry.shutdown().await;
}

#[tokio::test]
async fn a_successful_tool_reply_is_not_lost_to_an_overflowed_progress_sink() {
    let registry = progress_registry().await;
    let call_id = ToolCallId::new_v7();
    let (tx, mut rx) = mpsc::channel(1);
    let result = tokio::time::timeout(
        WAIT,
        try_execute_with_progress(
            &registry,
            "fixture_echo_text",
            json!({"text":"progress-flood"}),
            call_id,
            tx,
            CancellationToken::new(),
        ),
    )
    .await
    .expect("a stalled sink must not hold up a reply")
    .expect("progress overflow must not fail a completed call");
    assert_eq!(result.output, "progress-flood");
    assert_progress(rx.try_recv().unwrap(), call_id, "progress-flood-0");
    assert_eq!(
        rx.try_recv().unwrap_err(),
        mpsc::error::TryRecvError::Disconnected
    );
    registry.shutdown().await;
}

/// Calls of one server share its connection: a call that hangs holds up
/// no other.
#[tokio::test]
async fn a_hanging_call_holds_up_no_other_call() {
    let directory = tempfile::tempdir().expect("temp directory");
    let call_file = directory.path().join("call.json");
    let mut config = fixture_config();
    // Far longer than the test waits for the second call.
    config.timeout_ms = Some(300_000);
    config.env.insert(
        "MCP_FIXTURE_CALL_FILE".into(),
        call_file.to_string_lossy().into_owned(),
    );
    let registry = McpRegistry::new(
        BTreeMap::from([(
            "fixture".into(),
            LoadedMcpServer {
                source: McpServerSource::UserFile,
                config,
            },
        )]),
        McpRegistryOptions::default(),
    )
    .expect("MCP registry");
    registry
        .server("fixture")
        .expect("fixture server")
        .connect()
        .await
        .expect("connect fixture");
    let hanging = try_execute(&registry, "fixture_echo_text", json!({"text":"hang"}));
    let meanwhile = async {
        // The server has the hanging call before the second one starts.
        tokio::time::timeout(WAIT, async {
            while !std::fs::read_to_string(&call_file).is_ok_and(|text| text.contains("hang")) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the server receives the hanging call");
        tokio::time::timeout(
            Duration::from_secs(20),
            execute(&registry, "fixture_echo_text", json!({"text":"meanwhile"})),
        )
        .await
        .expect("the second call is answered while the first hangs")
    };
    let result = tokio::select! {
        biased;
        ended = hanging => panic!("the hanging call ended: {ended:?}"),
        result = meanwhile => result,
    };
    assert_eq!(result.output, "meanwhile");
    registry.shutdown().await;
}

#[test]
fn an_mcp_call_shows_its_arguments_as_json() {
    let registry = registry(McpServerSource::UserFile);
    let call = |arguments: Value| ToolCall {
        id: ToolCallId::new_v7(),
        name: "fixture_echo".into(),
        arguments,
    };
    let presentation = registry.presentation(&call(json!({"text": "hi"})));
    assert_eq!(presentation.title.as_str(), "fixture_echo");
    assert_eq!(
        presentation.hint.as_ref().map(|hint| hint.as_str()),
        Some("generic")
    );
    assert_eq!(
        presentation.arguments,
        [Open::Known(DisplayBlock::Json {
            value: json!({"text": "hi"})
        })]
    );
    assert!(registry.presentation(&call(json!({}))).arguments.is_empty());
}

#[test]
fn mcp_registry_has_no_system_prompt_contribution() {
    let registry = registry(McpServerSource::UserFile);
    assert!(
        registry
            .prompt_sections(&SessionToolContext::new(SessionId::new_v7()))
            .expect("default MCP prompt sections")
            .is_empty()
    );
}

#[tokio::test]
async fn tool_list_notification_burst_makes_one_refresh_round_trip() {
    let directory = tempfile::tempdir().expect("tempdir");
    let config = notification_fixture_config(&directory, 10, "new");
    let registry = McpRegistry::new(
        BTreeMap::from([(
            "fixture".into(),
            LoadedMcpServer {
                source: McpServerSource::UserFile,
                config,
            },
        )]),
        McpRegistryOptions::default(),
    )
    .expect("registry");
    let server = registry.server("fixture").expect("server");
    server.connect().await.expect("connect fixture");

    wait_for_list_count(&directory, 2).await;
    tokio::time::sleep(TOOL_LIST_DEBOUNCE + Duration::from_millis(250)).await;

    assert_eq!(list_count(&directory), 2);
    assert_eq!(server.tools.lock().expect("tools")[0].raw_name, "new");
    registry.shutdown().await;
}

#[tokio::test]
async fn tool_list_debounce_resets_from_each_notification() {
    let directory = tempfile::tempdir().expect("tempdir");
    let config = notification_fixture_config(&directory, 0, "new");
    let registry = McpRegistry::new(
        BTreeMap::from([(
            "fixture".into(),
            LoadedMcpServer {
                source: McpServerSource::UserFile,
                config,
            },
        )]),
        McpRegistryOptions::default(),
    )
    .expect("registry");
    let server = registry.server("fixture").expect("server");
    server.connect().await.expect("connect fixture");
    let peer = server
        .service
        .lock()
        .await
        .as_ref()
        .expect("service")
        .peer()
        .clone();
    let armed = Arc::clone(&server.tool_refresh.lock().expect("tool refresh").armed);
    tokio::time::pause();

    server.schedule_tool_refresh(peer.clone());
    wait_until_debounce_armed(&armed, 1).await;
    tokio::time::advance(Duration::from_millis(500)).await;
    server.schedule_tool_refresh(peer);
    wait_until_debounce_armed(&armed, 2).await;
    tokio::time::advance(TOOL_LIST_DEBOUNCE - Duration::from_millis(1)).await;
    tokio::task::yield_now().await;
    assert_eq!(list_count(&directory), 1);

    tokio::time::advance(Duration::from_millis(1)).await;
    tokio::time::resume();
    wait_for_list_count(&directory, 2).await;
    assert_eq!(list_count(&directory), 2);
    registry.shutdown().await;
}

#[tokio::test]
async fn reset_pending_tool_refresh_starts_an_isolated_worker() {
    let directory = tempfile::tempdir().expect("tempdir");
    let config = notification_fixture_config(&directory, 0, "new");
    let registry = McpRegistry::new(
        BTreeMap::from([(
            "fixture".into(),
            LoadedMcpServer {
                source: McpServerSource::UserFile,
                config,
            },
        )]),
        McpRegistryOptions::default(),
    )
    .expect("registry");
    let server = registry.server("fixture").expect("server");
    server.connect().await.expect("connect fixture");
    let peer = server
        .service
        .lock()
        .await
        .as_ref()
        .expect("service")
        .peer()
        .clone();
    tokio::time::pause();

    server.schedule_tool_refresh(peer.clone());
    let (old_notify, old_worker, old_armed) = {
        let refresh = server.tool_refresh.lock().expect("tool refresh");
        (
            Arc::clone(&refresh.notify),
            refresh.worker.as_ref().expect("worker").abort_handle(),
            Arc::clone(&refresh.armed),
        )
    };
    wait_until_debounce_armed(&old_armed, 1).await;
    server.reset_tool_refresh();
    assert!(!Arc::ptr_eq(
        &old_notify,
        &server.tool_refresh.lock().expect("tool refresh").notify
    ));
    let new_armed = Arc::clone(&server.tool_refresh.lock().expect("tool refresh").armed);

    server.schedule_tool_refresh(peer);
    wait_until_debounce_armed(&new_armed, 1).await;
    tokio::time::advance(TOOL_LIST_DEBOUNCE).await;
    tokio::time::resume();
    wait_for_list_count(&directory, 2).await;

    assert!(old_worker.is_finished());
    assert_eq!(list_count(&directory), 2);
    registry.shutdown().await;
}

#[tokio::test]
async fn dropping_registry_aborts_idle_tool_refresh_worker() {
    let directory = tempfile::tempdir().expect("tempdir");
    let config = notification_fixture_config(&directory, 0, "new");
    let registry = McpRegistry::new(
        BTreeMap::from([(
            "fixture".into(),
            LoadedMcpServer {
                source: McpServerSource::UserFile,
                config,
            },
        )]),
        McpRegistryOptions::default(),
    )
    .expect("registry");
    let server = registry.server("fixture").expect("server");
    server.connect().await.expect("connect fixture");
    let peer = server
        .service
        .lock()
        .await
        .as_ref()
        .expect("service")
        .peer()
        .clone();
    server.schedule_tool_refresh(peer);
    wait_for_list_count(&directory, 2).await;
    let worker = server
        .tool_refresh
        .lock()
        .expect("tool refresh")
        .worker
        .as_ref()
        .expect("worker")
        .abort_handle();

    drop(server);
    drop(registry);
    tokio::time::timeout(WAIT, async {
        while !worker.is_finished() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("tool refresh worker stopped");
}

#[test]
fn stale_generation_created_during_publish_cannot_overwrite_newer_tools() {
    let registry = registry(McpServerSource::UserFile);
    let server = registry.server("fixture").expect("server");
    server.list_generation.store(1, Ordering::Release);
    server.publish_tools_before_commit(
        1,
        vec![Tool::new("old", "old", Arc::new(Map::new()))],
        || assert_eq!(server.next_list_generation(), 2),
    );
    assert!(server.tools.lock().expect("tools").is_empty());
    server.publish_tools(2, vec![Tool::new("new", "new", Arc::new(Map::new()))]);
    assert_eq!(
        server.tools.lock().expect("tools")[0].spec.name,
        "fixture_new"
    );
}

#[test]
fn identical_relist_keeps_tools_and_claims_untouched() {
    let registry = registry(McpServerSource::UserFile);
    let server = registry.server("fixture").expect("server");
    let tool = || Tool::new("same", "same", Arc::new(Map::new()));
    server.list_generation.store(1, Ordering::Release);
    server.publish_tools(1, vec![tool()]);
    let tools_pointer = server.tools.lock().expect("tools").as_ptr();
    registry
        .inner
        .claimed_names
        .lock()
        .expect("claimed names")
        .insert("fixture_same".into(), "sentinel".into());

    server.list_generation.store(2, Ordering::Release);
    server.publish_tools(2, vec![tool()]);

    assert_eq!(server.tools.lock().expect("tools").as_ptr(), tools_pointer);
    assert_eq!(
        registry
            .inner
            .claimed_names
            .lock()
            .expect("claimed names")
            .get("fixture_same")
            .map(String::as_str),
        Some("sentinel")
    );
}

#[tokio::test]
async fn removing_server_cancels_pending_tool_list_refresh() {
    let directory = tempfile::tempdir().expect("tempdir");
    let config = notification_fixture_config(&directory, 1, "new");
    let registry = McpRegistry::new(
        BTreeMap::from([(
            "fixture".into(),
            LoadedMcpServer {
                source: McpServerSource::UserFile,
                config,
            },
        )]),
        McpRegistryOptions::default(),
    )
    .expect("registry");
    let server = registry.server("fixture").expect("server");
    server.connect().await.expect("connect fixture");
    tokio::time::timeout(WAIT, async {
        loop {
            if server
                .tool_refresh
                .lock()
                .expect("tool refresh")
                .worker
                .is_some()
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("pending tool refresh");

    registry
        .remove_server("fixture")
        .await
        .expect("remove fixture");
    tokio::time::sleep(TOOL_LIST_DEBOUNCE + Duration::from_millis(250)).await;

    assert_eq!(list_count(&directory), 1);
    assert_eq!(server.tools.lock().expect("tools")[0].raw_name, "old");
    registry.shutdown().await;
}

#[test]
fn a_relist_cannot_publish_tools_after_a_refresh_failure() {
    let registry = registry(McpServerSource::UserFile);
    let server = registry.server("fixture").expect("server");
    server.set_status(McpServerState::Connected, None);
    server.publish_refresh_failure(server.next_list_generation(), "list failed".into());
    server.publish_tools(
        server.next_list_generation(),
        vec![Tool::new("new", "new", Arc::new(Map::new()))],
    );
    assert_eq!(registry.statuses()[0].state, McpServerState::Failed);
    assert!(tool_names(&registry).is_empty());
}

#[test]
fn stale_refresh_failure_cannot_invalidate_newer_publication() {
    let registry = registry(McpServerSource::UserFile);
    let server = registry.server("fixture").expect("server");
    server.set_status(McpServerState::Connected, None);
    server.list_generation.store(1, Ordering::Release);
    server.publish_refresh_failure_before_commit(1, "old refresh failed".into(), || {
        let newer = server.next_list_generation();
        assert_eq!(newer, 2);
        server.publish_tools(newer, vec![Tool::new("new", "new", Arc::new(Map::new()))]);
    });
    assert_eq!(
        server.tools.lock().expect("tools")[0].spec.name,
        "fixture_new"
    );
    let status = registry.statuses().remove(0);
    assert_eq!(status.state, McpServerState::Connected);
    assert_eq!(status.message, None);
    assert_eq!(status.tools, ["fixture_new"]);
}

#[test]
fn collisions_fail_the_named_server() {
    let registry = registry(McpServerSource::UserFile);
    let server = registry.server("fixture").expect("server");
    registry
        .inner
        .reserved_names
        .lock()
        .expect("reserved names")
        .insert("fixture_read".into());
    server.list_generation.store(1, Ordering::Release);
    server.publish_tools(1, vec![Tool::new("read", "read", Arc::new(Map::new()))]);
    let status = registry.statuses().remove(0);
    assert_eq!(status.state, McpServerState::Failed);
    assert!(
        status
            .message
            .expect("collision message")
            .contains("fixture")
    );
}

#[tokio::test]
async fn eager_readiness_waits_for_initial_tool_listing() {
    let mut config = fixture_config();
    config
        .env
        .insert("MCP_FIXTURE_LIST_DELAY_MS".into(), "100".into());
    let registry = McpRegistry::new(
        BTreeMap::from([(
            "fixture".into(),
            LoadedMcpServer {
                source: McpServerSource::UserFile,
                config,
            },
        )]),
        McpRegistryOptions::default(),
    )
    .expect("registry");
    registry.start_eager(&tokio::runtime::Handle::current());
    assert!(
        registry
            .tools_for_session(&SessionToolContext::new(SessionId::new_v7()))
            .expect("tools before readiness")
            .is_empty()
    );
    registry.await_eager_ready().await;
    let tools = registry
        .tools_for_session(&SessionToolContext::new(SessionId::new_v7()))
        .expect("tools after readiness");
    assert_eq!(tools.len(), 2);
    registry.shutdown().await;
}

#[tokio::test]
async fn shutdown_aborts_inflight_connect_and_blocks_late_installation() {
    let directory = tempfile::tempdir().expect("tempdir");
    let mut config = fixture_config();
    config
        .env
        .insert("MCP_FIXTURE_LIST_DELAY_MS".into(), "10000".into());
    let pid_file = directory.path().join("fixture.pid");
    config.env.insert(
        "MCP_FIXTURE_PID_FILE".into(),
        pid_file.to_string_lossy().into_owned(),
    );
    let registry = McpRegistry::new(
        BTreeMap::from([(
            "fixture".into(),
            LoadedMcpServer {
                source: McpServerSource::UserFile,
                config,
            },
        )]),
        McpRegistryOptions::default(),
    )
    .expect("registry");
    let server = registry.server("fixture").expect("server");
    registry.start_eager(&tokio::runtime::Handle::current());
    tokio::time::timeout(WAIT, async {
        while server.current_state() != McpServerState::Connecting {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("connection started");
    tokio::time::timeout(WAIT, async {
        while std::fs::read_to_string(&pid_file)
            .map(|pid| pid.trim().is_empty())
            .unwrap_or(true)
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("fixture process started");
    let fixture_pid = std::fs::read_to_string(&pid_file)
        .expect("fixture PID")
        .trim()
        .to_owned();
    registry.shutdown().await;
    assert!(server.service.lock().await.is_none());
    assert_ne!(server.current_state(), McpServerState::Connected);
    assert_eq!(registry.inner.active_connects.load(Ordering::Acquire), 0);
    #[cfg(target_os = "linux")]
    let reaped = tokio::time::timeout(WAIT, async {
        let process = format!("/proc/{fixture_pid}");
        while std::path::Path::new(&process).exists() {
            tokio::task::yield_now().await;
        }
    })
    .await;
    #[cfg(target_os = "linux")]
    assert!(
        reaped.is_ok(),
        "fixture process was not reaped: {}",
        std::fs::read_to_string(format!("/proc/{fixture_pid}/stat"))
            .unwrap_or_else(|error| error.to_string())
    );
    #[cfg(not(target_os = "linux"))]
    let _ = fixture_pid;
}

#[tokio::test]
async fn replacing_an_inflight_connect_cannot_publish_stale_tools() {
    let mut delayed = fixture_config();
    delayed
        .env
        .insert("MCP_FIXTURE_LIST_DELAY_MS".into(), "10000".into());
    let registry = McpRegistry::new(
        BTreeMap::from([(
            "fixture".into(),
            LoadedMcpServer {
                source: McpServerSource::UserFile,
                config: delayed,
            },
        )]),
        McpRegistryOptions::default(),
    )
    .expect("registry");
    let old = registry.server("fixture").expect("old server");
    registry.start_eager(&tokio::runtime::Handle::current());
    tokio::time::timeout(WAIT, async {
        while old.current_state() != McpServerState::Connecting {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("old connection started");

    registry
        .upsert_server(
            "fixture".into(),
            LoadedMcpServer {
                source: McpServerSource::Runtime,
                config: fixture_config(),
            },
        )
        .await
        .expect("replace server");
    let replacement = registry.server("fixture").expect("replacement server");
    replacement.connect().await.expect("connect replacement");
    tokio::time::timeout(WAIT, async {
        while registry.inner.active_connects.load(Ordering::Acquire) != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("old connection cancelled");

    assert!(old.tools.lock().expect("old tools").is_empty());
    assert_eq!(replacement.current_state(), McpServerState::Connected);
    assert_eq!(registry.statuses()[0].tools.len(), 2);
    registry.shutdown().await;
}

#[tokio::test]
async fn reconnect_failure_transitions_server_to_failed() {
    let directory = tempfile::tempdir().expect("tempdir");
    let mut config = fixture_config();
    config.command = Some(
        directory
            .path()
            .join("missing-server")
            .display()
            .to_string(),
    );
    config.args.clear();
    let registry = McpRegistry::new(
        BTreeMap::from([(
            "fixture".into(),
            LoadedMcpServer {
                source: McpServerSource::UserFile,
                config,
            },
        )]),
        McpRegistryOptions::default(),
    )
    .expect("registry");

    registry
        .reconnect_server("fixture")
        .await
        .expect_err("reconnect must fail");

    let status = registry.statuses().remove(0);
    assert_eq!(status.state, McpServerState::Failed);
    let message = status.message.as_ref().expect("MCP startup diagnostic");
    assert!(message.contains("fixture"));
    assert!(message.contains("missing-server"));
    assert!(
        status
            .message
            .is_some_and(|message| message.contains("failed"))
    );
    registry.shutdown().await;
}

#[test]
fn sanitized_server_name_collisions_are_rejected_at_startup() {
    let servers = BTreeMap::from([
        (
            "git hub".into(),
            LoadedMcpServer {
                source: McpServerSource::UserFile,
                config: fixture_config(),
            },
        ),
        (
            "git/hub".into(),
            LoadedMcpServer {
                source: McpServerSource::UserFile,
                config: fixture_config(),
            },
        ),
    ]);
    let error = McpRegistry::new(servers, McpRegistryOptions::default())
        .expect_err("sanitized server collision");
    assert!(error.to_string().contains("git/hub"));
    assert!(error.to_string().contains("git hub"));
}

fn tool_names(registry: &McpRegistry) -> Vec<String> {
    registry
        .tools_for_session(&SessionToolContext::new(SessionId::new_v7()))
        .expect("MCP tools")
        .into_iter()
        .map(|tool| tool.name)
        .collect()
}

async fn wait_for_state(registry: &McpRegistry, expected: McpServerState) {
    eventually(WAIT, format!("the server {expected:?}"), || {
        registry.statuses()[0].state == expected
    })
    .await;
}

/// A connected fixture whose restarts fail while `refuse` exists.
async fn droppable_registry(
    refuse: &std::path::Path,
    policy: cookie_agent_runtime_api::reconnect::ReconnectPolicy,
) -> McpRegistry {
    let mut config = fixture_config();
    config.env.insert("MCP_FIXTURE_PROGRESS".into(), "1".into());
    config.env.insert(
        "MCP_FIXTURE_REFUSE_FILE".into(),
        refuse.to_string_lossy().into_owned(),
    );
    let registry = McpRegistry::new(
        BTreeMap::from([(
            "fixture".into(),
            LoadedMcpServer {
                source: McpServerSource::UserFile,
                config,
            },
        )]),
        McpRegistryOptions::default(),
    )
    .expect("registry");
    registry.set_reconnect_policy(policy);
    registry
        .server("fixture")
        .expect("fixture")
        .connect()
        .await
        .expect("connect fixture");
    registry
}

#[tokio::test]
async fn a_dropped_server_keeps_its_tools_while_reconnecting_and_restores_them() {
    let directory = tempfile::tempdir().expect("tempdir");
    let refuse = directory.path().join("refuse");
    let registry = droppable_registry(
        &refuse,
        cookie_agent_runtime_api::reconnect::ReconnectPolicy::with_delays(
            vec![Duration::from_millis(5); 10_000],
        ),
    )
    .await;
    let published = tool_names(&registry);
    assert_eq!(published.len(), 2);

    std::fs::write(&refuse, "").expect("refuse restarts");
    let error = try_execute(&registry, "fixture_echo_text", json!({"text":"exit"}))
        .await
        .expect_err("the server exits during the call");
    assert!(
        matches!(error, crate::ToolError::RuntimeUnavailable(_)),
        "{error:?}"
    );
    wait_for_state(&registry, McpServerState::Reconnecting).await;
    assert_eq!(tool_names(&registry), published);
    let error = try_execute(
        &registry,
        "fixture_echo_text",
        json!({"text":"while reconnecting"}),
    )
    .await
    .expect_err("calls fail fast while reconnecting");
    assert!(
        matches!(error, crate::ToolError::RuntimeUnavailable(_)),
        "{error:?}"
    );

    std::fs::remove_file(&refuse).expect("allow restarts");
    wait_for_state(&registry, McpServerState::Connected).await;
    assert_eq!(tool_names(&registry), published);
    assert_immediate_peer_progress(&registry).await;
    registry.shutdown().await;
}

#[tokio::test]
async fn a_server_that_cannot_reconnect_drops_its_tools_and_reports_why() {
    let directory = tempfile::tempdir().expect("tempdir");
    let refuse = directory.path().join("refuse");
    let registry = droppable_registry(
        &refuse,
        cookie_agent_runtime_api::reconnect::ReconnectPolicy::with_delays(
            vec![Duration::from_millis(1); 2],
        ),
    )
    .await;
    let mut failures = registry.subscribe_failures();
    std::fs::write(&refuse, "").expect("refuse restarts");
    try_execute(&registry, "fixture_echo_text", json!({"text":"exit"}))
        .await
        .expect_err("the server exits during the call");

    let McpServerFailure { server, reason } = tokio::time::timeout(WAIT, failures.recv())
        .await
        .expect("failure reported")
        .expect("failure channel open");
    assert_eq!(server, "fixture");
    assert!(
        reason.contains("did not reconnect after 2 attempts"),
        "{reason}"
    );
    let status = registry.statuses().remove(0);
    assert_eq!(status.state, McpServerState::Failed);
    assert_eq!(status.message.as_deref(), Some(reason.as_str()));
    assert!(tool_names(&registry).is_empty());
    registry.shutdown().await;
}

#[tokio::test]
async fn a_failed_server_is_retried_when_asked_and_reports_the_failure() {
    let directory = tempfile::tempdir().expect("tempdir");
    let refuse = directory.path().join("refuse");
    std::fs::write(&refuse, "").expect("refuse starts");
    let mut config = fixture_config();
    config.env.insert(
        "MCP_FIXTURE_REFUSE_FILE".into(),
        refuse.to_string_lossy().into_owned(),
    );
    let registry = McpRegistry::new(
        BTreeMap::from([(
            "fixture".into(),
            LoadedMcpServer {
                source: McpServerSource::UserFile,
                config,
            },
        )]),
        McpRegistryOptions::default(),
    )
    .expect("registry");
    let mut failures = registry.subscribe_failures();
    registry.start_eager(&tokio::runtime::Handle::current());
    registry.await_eager_ready().await;
    assert_eq!(registry.statuses()[0].state, McpServerState::Failed);
    let failure = failures.try_recv().expect("startup failure reported");
    assert_eq!(failure.server, "fixture");
    assert!(tool_names(&registry).is_empty());

    std::fs::remove_file(&refuse).expect("allow starts");
    registry.retry_failed(&tokio::runtime::Handle::current());
    assert_eq!(registry.statuses()[0].state, McpServerState::Connecting);
    registry.await_eager_ready().await;
    assert_eq!(registry.statuses()[0].state, McpServerState::Connected);
    assert_eq!(tool_names(&registry).len(), 2);
    registry.shutdown().await;
}

#[test]
fn a_working_directory_is_the_configured_cwd_resolved_against_the_base() {
    use std::path::{Path, PathBuf};
    let base = std::env::temp_dir().join("workspace");
    let absolute = std::env::temp_dir().join("elsewhere");
    assert_eq!(
        super::resolve_working_dir(None, Some(&base)),
        Some(base.clone())
    );
    assert_eq!(
        super::resolve_working_dir(Some("tools/bin"), Some(&base)),
        Some(base.join("tools").join("bin"))
    );
    assert_eq!(
        super::resolve_working_dir(Some(absolute.to_str().unwrap()), Some(&base)),
        Some(absolute.clone())
    );
    // Without a base, a relative `cwd` is the process's business, and no
    // `cwd` inherits its directory.
    assert_eq!(
        super::resolve_working_dir(Some("tools"), None),
        Some(PathBuf::from("tools"))
    );
    assert_eq!(super::resolve_working_dir(None, None::<&Path>), None);
}

/// Starts the fixture with `cwd` in a registry whose working directory is
/// `base` and returns the directory it reports it started in.
async fn started_in(base: &std::path::Path, cwd: Option<&str>) -> std::path::PathBuf {
    let report = tempfile::tempdir().expect("report directory");
    let cwd_file = report.path().join("cwd");
    let mut config = fixture_config();
    config.cwd = cwd.map(str::to_owned);
    config.env.insert(
        "MCP_FIXTURE_CWD_FILE".into(),
        cwd_file.to_string_lossy().into_owned(),
    );
    let registry = McpRegistry::new(
        BTreeMap::from([(
            "fixture".into(),
            LoadedMcpServer {
                source: McpServerSource::UserFile,
                config,
            },
        )]),
        McpRegistryOptions {
            working_dir: Some(base.to_owned()),
            ..McpRegistryOptions::default()
        },
    )
    .expect("registry");
    registry.start_eager(&tokio::runtime::Handle::current());
    registry.await_eager_ready().await;
    registry.shutdown().await;
    let reported = std::fs::read_to_string(&cwd_file).expect("the fixture reports its cwd");
    std::path::PathBuf::from(reported)
        .canonicalize()
        .expect("canonical cwd")
}

#[tokio::test]
async fn a_stdio_server_starts_in_the_working_directory_or_its_cwd_under_it() {
    let base = tempfile::tempdir().expect("base");
    let base_path = base.path().canonicalize().unwrap();
    std::fs::create_dir(base_path.join("sub")).unwrap();
    assert_eq!(started_in(&base_path, None).await, base_path);
    assert_eq!(
        started_in(&base_path, Some("sub")).await,
        base_path.join("sub")
    );
    let elsewhere = tempfile::tempdir().expect("elsewhere");
    let elsewhere_path = elsewhere.path().canonicalize().unwrap();
    assert_eq!(
        started_in(&base_path, Some(elsewhere_path.to_str().unwrap())).await,
        elsewhere_path
    );
}

/// A registry with one fixture server named `name` whose tool filters are
/// `include` and `exclude`.
fn filtered_registry(name: &str, include: Option<&[&str]>, exclude: &[&str]) -> McpRegistry {
    let mut config = fixture_config();
    config.include_tools =
        include.map(|patterns| patterns.iter().map(|&pattern| pattern.to_owned()).collect());
    config.exclude_tools = exclude.iter().map(|&pattern| pattern.to_owned()).collect();
    McpRegistry::new(
        BTreeMap::from([(
            name.to_owned(),
            LoadedMcpServer {
                source: McpServerSource::UserFile,
                config,
            },
        )]),
        McpRegistryOptions::default(),
    )
    .expect("MCP registry")
}

/// What `registry`'s only server publishes for the listing `tools`, and how
/// many of them its filters left out.
fn publish_listing(registry: &McpRegistry, server: &str, tools: &[&str]) -> (Vec<String>, usize) {
    let server = registry.server(server).expect("server");
    let generation = server.next_list_generation();
    server.publish_tools(
        generation,
        tools
            .iter()
            .map(|&tool| Tool::new(tool.to_owned(), tool.to_owned(), Arc::new(Map::new())))
            .collect(),
    );
    (
        tool_names(registry),
        server.filtered_tools.load(Ordering::Acquire),
    )
}

const BROWSER_TOOLS: [&str; 5] = [
    "browser_click",
    "browser_install",
    "browser_tab1",
    "browser_tab12",
    "screenshot",
];

#[test]
fn include_tools_publishes_only_matching_tools() {
    let registry = filtered_registry("my_chrome", Some(&["browser_*"]), &[]);
    assert_eq!(
        publish_listing(&registry, "my_chrome", &BROWSER_TOOLS),
        (
            vec![
                "my_chrome_browser_click".to_owned(),
                "my_chrome_browser_install".to_owned(),
                "my_chrome_browser_tab1".to_owned(),
                "my_chrome_browser_tab12".to_owned(),
            ],
            1
        )
    );
}

#[test]
fn exclude_tools_drops_matching_tools() {
    let registry = filtered_registry("my_chrome", None, &["browser_install", "screen*"]);
    assert_eq!(
        publish_listing(&registry, "my_chrome", &BROWSER_TOOLS),
        (
            vec![
                "my_chrome_browser_click".to_owned(),
                "my_chrome_browser_tab1".to_owned(),
                "my_chrome_browser_tab12".to_owned(),
            ],
            2
        )
    );
}

#[test]
fn exclude_tools_wins_over_include_tools() {
    let registry = filtered_registry("my_chrome", Some(&["browser_*"]), &["browser_install"]);
    let (published, filtered) = publish_listing(&registry, "my_chrome", &BROWSER_TOOLS);
    assert!(!published.contains(&"my_chrome_browser_install".to_owned()));
    assert_eq!(published.len(), 3);
    assert_eq!(filtered, 2);
}

#[test]
fn a_pattern_without_wildcards_is_an_exact_name_and_question_mark_is_one_character() {
    let registry = filtered_registry("my_chrome", Some(&["browser_tab?", "screenshot"]), &[]);
    assert_eq!(
        publish_listing(&registry, "my_chrome", &BROWSER_TOOLS),
        (
            vec![
                "my_chrome_browser_tab1".to_owned(),
                "my_chrome_screenshot".to_owned(),
            ],
            3
        )
    );
    // An exact name matches neither a prefix nor a longer name.
    let registry = filtered_registry("my_chrome", Some(&["browser"]), &[]);
    assert_eq!(
        publish_listing(&registry, "my_chrome", &BROWSER_TOOLS),
        (Vec::new(), 5)
    );
}

#[test]
fn filters_match_the_listed_name_so_a_renamed_server_keeps_them() {
    let registry = filtered_registry("work_browser", Some(&["browser_*"]), &["browser_tab*"]);
    assert_eq!(
        publish_listing(&registry, "work_browser", &BROWSER_TOOLS),
        (
            vec![
                "work_browser_browser_click".to_owned(),
                "work_browser_browser_install".to_owned(),
            ],
            3
        )
    );
}

#[test]
fn a_refreshed_listing_is_filtered_and_its_count_reported() {
    let registry = filtered_registry("my_chrome", None, &["browser_install"]);
    let server = registry.server("my_chrome").expect("server");
    server.set_status(McpServerState::Connected, None);
    assert_eq!(
        publish_listing(&registry, "my_chrome", &["browser_click"]),
        (vec!["my_chrome_browser_click".to_owned()], 0)
    );
    assert_eq!(registry.statuses()[0].filtered_tools, 0);
    // The relist adds only a filtered tool: the published tools stay, the
    // count follows.
    assert_eq!(
        publish_listing(
            &registry,
            "my_chrome",
            &["browser_click", "browser_install"]
        ),
        (vec!["my_chrome_browser_click".to_owned()], 1)
    );
    let status = &registry.statuses()[0];
    assert_eq!(status.tools, ["my_chrome_browser_click"]);
    assert_eq!(status.filtered_tools, 1);
    // The listing keeps the server's own names, in its order, the filtered
    // one marked.
    assert_eq!(
        status.server_tools,
        [
            cookie_agent_protocol::McpServerTool {
                name: "browser_click".into(),
                filtered: false,
                always_load: false,
            },
            cookie_agent_protocol::McpServerTool {
                name: "browser_install".into(),
                filtered: true,
                always_load: false,
            },
        ]
    );
    // A failure drops the tools and the count with them.
    server.fail("gone".into());
    let status = &registry.statuses()[0];
    assert_eq!(status.filtered_tools, 0);
    assert!(status.server_tools.is_empty());
}

/// Over the stdio fixture: the first listing and the refresh after
/// `notifications/tools/list_changed` both go through the filters.
#[tokio::test]
async fn stdio_listing_and_list_changed_refresh_are_filtered() {
    let registry = filtered_registry("fixture", None, &["fail", "new tool"]);
    let server = registry.server("fixture").expect("fixture server");
    server.connect().await.expect("connect fixture");
    assert_eq!(tool_names(&registry), ["fixture_echo_text"]);
    assert_eq!(registry.statuses()[0].filtered_tools, 1);

    // A call makes the fixture announce a new tool; the refresh lists it
    // and the filter keeps it out.
    let result = execute(&registry, "fixture_echo_text", json!({"text":"refresh"})).await;
    assert_eq!(result.output, "refresh");
    eventually(WAIT, "filtered list_changed refresh", || {
        registry.statuses()[0].filtered_tools == 2
    })
    .await;
    assert_eq!(tool_names(&registry), ["fixture_echo_text"]);
    registry.shutdown().await;
}

#[test]
fn always_loaded_tools_are_marked_and_the_registry_names_their_server() {
    let mut config = fixture_config();
    config.always_load_tools = vec!["tab_*".into()];
    let registry = McpRegistry::new(
        BTreeMap::from([(
            "my_chrome".to_owned(),
            LoadedMcpServer {
                source: McpServerSource::UserFile,
                config,
            },
        )]),
        McpRegistryOptions::default(),
    )
    .expect("MCP registry");
    let server = registry.server("my_chrome").expect("server");
    server.set_status(McpServerState::Connected, None);
    publish_listing(&registry, "my_chrome", &["browser_click", "tab_new"]);
    *server.instructions.lock().unwrap() = Some("Snapshot first.".into());
    server.set_status(McpServerState::Connected, None);
    let status = &registry.statuses()[0];
    assert_eq!(
        status
            .server_tools
            .iter()
            .map(|tool| (tool.name.as_str(), tool.always_load))
            .collect::<Vec<_>>(),
        [("browser_click", false), ("tab_new", true)]
    );
    assert_eq!(status.instructions.as_deref(), Some("Snapshot first."));
    assert_eq!(
        registry.tool_source("my_chrome_tab_new"),
        Some(cookie_agent_runtime_api::ProvidedToolSource::Mcp {
            server: "my_chrome".into()
        })
    );
    assert!(registry.always_load("my_chrome_tab_new"));
    assert!(!registry.always_load("my_chrome_browser_click"));
    assert_eq!(
        registry
            .source_summary("my_chrome_browser_click")
            .as_deref(),
        Some("Snapshot first.")
    );
    assert_eq!(registry.tool_source("unknown"), None);
}

#[test]
fn long_instructions_are_cut_and_marked() {
    let long = "é".repeat(MAX_INSTRUCTIONS_CHARS + 10);
    let cut = bounded_instructions(&long);
    assert_eq!(cut.chars().count(), MAX_INSTRUCTIONS_CHARS);
    assert!(cut.ends_with(" [truncated]"));
    assert_eq!(bounded_instructions("short"), "short");
}

#[tokio::test]
async fn a_wanted_server_connects_and_an_unwanted_one_stops_keeping_its_listing() {
    let registry = McpRegistry::new(
        BTreeMap::from([(
            "fixture".into(),
            LoadedMcpServer {
                source: McpServerSource::UserFile,
                config: fixture_config(),
            },
        )]),
        McpRegistryOptions::default(),
    )
    .expect("registry");
    let handle = tokio::runtime::Handle::current();
    let context = SessionToolContext::new(SessionId::new_v7());
    // Nothing connects until it is wanted.
    assert_eq!(registry.statuses()[0].state, McpServerState::Disconnected);
    let wanted = std::collections::BTreeSet::from(["fixture".to_owned()]);
    registry.set_wanted(&wanted, &handle);
    registry.await_eager_ready().await;
    assert_eq!(registry.statuses()[0].state, McpServerState::Connected);
    assert_eq!(registry.tools_for_session(&context).unwrap().len(), 2);

    // Unwanted, it stops: no tools, its last listing kept for the panels.
    registry.set_wanted(&std::collections::BTreeSet::new(), &handle);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while registry.statuses()[0].state != McpServerState::Stopped {
        assert!(tokio::time::Instant::now() < deadline, "the server stops");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let status = registry.statuses().remove(0);
    assert_eq!(status.tools.len(), 2);
    assert_eq!(status.message.as_deref(), Some("no session uses it"));
    assert!(registry.tools_for_session(&context).unwrap().is_empty());

    // Wanted again, it connects again.
    registry.set_wanted(&wanted, &handle);
    registry.await_eager_ready().await;
    assert_eq!(registry.statuses()[0].state, McpServerState::Connected);
    assert_eq!(registry.tools_for_session(&context).unwrap().len(), 2);
    registry.shutdown().await;
}

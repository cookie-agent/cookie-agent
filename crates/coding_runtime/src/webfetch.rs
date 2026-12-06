use std::{sync::OnceLock, time::Duration};

use async_trait::async_trait;
use cookie_agent_protocol::{
    DisplayBlock, Open, PersistedToolResult, PreparedPresentation, ToolHint,
};
use cookie_agent_runtime_api::{
    PreparedExecutor, PreparedTool, SessionToolContext, ToolCall, ToolCollision, ToolError,
    ToolExecutionContext, ToolPreparationContext, ToolProvider, ToolSpec,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{parse_args, safe_title, schema, tool_error};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const DOWNLOAD_CAP: usize = 16 * 1024 * 1024;
/// Most HTML converted to text; a longer page is cut and marked truncated.
const HTML_CONVERSION_CAP: usize = 4 * 1024 * 1024;

/// One client for every fetch, so connections and TLS state are reused.
fn client() -> Result<&'static reqwest::Client, ToolError> {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    if let Some(client) = CLIENT.get() {
        return Ok(client);
    }
    let client = reqwest::Client::builder()
        .timeout(REQUEST_TIMEOUT)
        .build()
        .map_err(|error| ToolError::TransportError(error.to_string()))?;
    Ok(CLIENT.get_or_init(|| client))
}

/// The `web_fetch` tool. A coding runtime offers it as a regular tool; the
/// global runtime offers it as a fallback that is hidden whenever a coding
/// runtime's `web_fetch` is published. Both declare the same parameters, so
/// which one the model sees makes no difference to it.
#[derive(Debug)]
pub struct WebfetchTool {
    collision: ToolCollision,
}

impl WebfetchTool {
    /// The coding runtime's `web_fetch`.
    #[must_use]
    pub const fn coding() -> Self {
        Self {
            collision: ToolCollision::Prefix,
        }
    }

    /// The global runtime's fallback `web_fetch`.
    #[must_use]
    pub const fn global_fallback() -> Self {
        Self {
            collision: ToolCollision::Fallback,
        }
    }
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct WebfetchArgs {
    /// The `http://` or `https://` URL to fetch.
    url: String,
    /// Return HTML as it is instead of as plain text.
    #[serde(default)]
    raw: bool,
}

impl WebfetchArgs {
    fn validate(&self) -> Result<(), ToolError> {
        if !self.url.starts_with("http://") && !self.url.starts_with("https://") {
            return Err(ToolError::InvalidUrl(
                "URL must start with http:// or https://".into(),
            ));
        }
        Ok(())
    }
}

impl WebfetchTool {
    /// The group of `web_fetch`, apart from `coding` so a session can keep
    /// one without the other.
    pub const GROUP: cookie_agent_runtime_api::ToolGroup =
        cookie_agent_runtime_api::ToolGroup::new("web", "Fetching web pages.");
}

#[async_trait]
impl ToolProvider for WebfetchTool {
    fn provider_id(&self) -> &'static str {
        match self.collision {
            ToolCollision::Fallback => "global.webfetch",
            ToolCollision::Prefix | ToolCollision::Override => "builtin.webfetch",
        }
    }

    fn tool_group(&self, _tool: &str) -> Option<cookie_agent_runtime_api::ToolGroup> {
        Some(Self::GROUP)
    }

    fn tools_for_session(&self, _ctx: &SessionToolContext) -> Result<Vec<ToolSpec>, ToolError> {
        Ok(vec![ToolSpec {
            background: false,
            background_default: false,
            collision: self.collision,
            output: Default::default(),
            name: "web_fetch".into(),
            permission_name: Some("web_fetch".into()),
            description: "Fetch an HTTP or HTTPS URL. Output has final_url, status_code, content_type, and truncated header lines, a blank line, then the text body. Returns HTML as plaintext unless raw is true; other text passes through. Use `read_artifact` with the artifact a truncation hint names to page retained output, including the body.".into(),
            parameters: schema::<WebfetchArgs>(),
            concurrency: cookie_agent_runtime_api::ToolConcurrency::Parallel,
            result_truncation: Default::default(),
        }])
    }

    fn get_permission_name(name: &str) -> Result<Option<&'static str>, ToolError> {
        if name != "web_fetch" {
            return Err(tool_error("web_fetch provider received another tool"));
        }
        Ok(Some("web_fetch"))
    }

    fn get_permission_resource(
        &self,
        name: &str,
        arguments: &serde_json::Value,
    ) -> Result<(Option<&'static str>, Option<String>), ToolError> {
        let permission = Self::get_permission_name(name)?;
        let args: WebfetchArgs = parse_args(name, arguments.clone())?;
        args.validate()?;
        Ok((permission, Some(args.url)))
    }

    fn get_display_argument(
        &self,
        name: &str,
        arguments: &serde_json::Value,
    ) -> Result<String, ToolError> {
        let (_, resource) = self.get_permission_resource(name, arguments)?;
        Ok(resource.expect("web_fetch has a URL resource"))
    }

    fn presentation(&self, call: &ToolCall) -> PreparedPresentation {
        let Ok(args) = parse_args::<WebfetchArgs>(&call.name, call.arguments.clone()) else {
            return cookie_agent_runtime_api::tool_title_only(&call.name);
        };
        if args.validate().is_err() {
            return cookie_agent_runtime_api::tool_title_only(&call.name);
        }
        let mut arguments = vec![DisplayBlock::Link {
            url: args.url.clone(),
            label: None,
        }];
        if args.raw {
            arguments.push(DisplayBlock::key_value([("raw", "yes")]));
        }
        cookie_agent_runtime_api::tool_presentation(&format!("Fetch {}", args.url), &args.url)
            .with_hint(ToolHint::FETCH)
            .with_arguments(arguments)
    }

    async fn prepare(
        &self,
        _ctx: ToolPreparationContext,
        call: ToolCall,
    ) -> Result<PreparedTool, ToolError> {
        Self::get_permission_name(&call.name)?;
        let args: WebfetchArgs = parse_args(&call.name, call.arguments)?;
        args.validate()?;
        let normalized = serde_json::to_value(&args).map_err(tool_error)?;
        PreparedTool::declared(normalized, None, Box::new(args))
    }
}

fn request_error(error: reqwest::Error) -> ToolError {
    if error.is_timeout() {
        ToolError::Timeout(error.to_string())
    } else if error.is_redirect() {
        ToolError::RedirectError(error.to_string())
    } else if error.is_builder() {
        ToolError::InvalidUrl(error.to_string())
    } else {
        ToolError::TransportError(error.to_string())
    }
}

impl WebfetchArgs {
    async fn fetch(&self) -> Result<PersistedToolResult, ToolError> {
        let mut response = client()?
            .get(&self.url)
            .send()
            .await
            .map_err(request_error)?;
        let final_url = response.url().to_string();
        let status_code = response.status().as_u16();
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("application/octet-stream")
            .to_owned();
        let mime = content_type
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        let html = matches!(mime.as_str(), "text/html" | "application/xhtml+xml");
        if !(mime.starts_with("text/")
            || matches!(
                mime.as_str(),
                "application/json"
                    | "application/xml"
                    | "application/javascript"
                    | "application/x-www-form-urlencoded"
            )
            || mime.ends_with("+json")
            || mime.ends_with("+xml"))
        {
            return Err(ToolError::UnsupportedContentType(content_type));
        }
        let convert = html && !self.raw;
        let cap = if convert {
            HTML_CONVERSION_CAP
        } else {
            DOWNLOAD_CAP
        };
        let mut body = Vec::new();
        let mut truncated = false;
        while let Some(chunk) = response.chunk().await.map_err(request_error)? {
            let remaining = cap - body.len();
            body.extend_from_slice(&chunk[..chunk.len().min(remaining)]);
            if chunk.len() > remaining {
                truncated = true;
                break;
            }
        }
        let text = if convert {
            tokio::task::spawn_blocking(move || html2text::from_read(body.as_slice(), 80))
                .await
                .map_err(tool_error)?
                .map_err(tool_error)?
        } else {
            String::from_utf8_lossy(&body).into_owned()
        };
        let metadata = serde_json::json!({
            "url": self.url,
            "final_url": final_url,
            "status_code": status_code,
            "content_type": content_type,
            "truncated": truncated,
        });
        let mut response = vec![
            ("status", status_code.to_string()),
            ("content type", content_type.clone()),
            ("final URL", final_url.clone()),
        ];
        if truncated {
            response.push(("truncated", "yes".to_owned()));
        }
        let mut display = vec![Open::Known(DisplayBlock::key_value(response))];
        if !text.is_empty() {
            let (excerpt, omitted_lines) =
                cookie_agent_runtime_api::text_head(&text, MAX_EXCERPT_BYTES);
            let markdown = matches!(mime.as_str(), "text/markdown" | "text/x-markdown");
            display.push(Open::Known(if markdown {
                DisplayBlock::Markdown {
                    text: excerpt.to_owned(),
                    omitted_lines,
                }
            } else {
                DisplayBlock::Text {
                    text: excerpt.to_owned(),
                    omitted_lines,
                }
            }));
        }
        Ok(PersistedToolResult {
            display: cookie_agent_protocol::fit_result_display(display),
            background: None,
            retained_output: None,
            title: safe_title(&self.url),
            output: format!(
                "final_url: {final_url}\nstatus_code: {status_code}\ncontent_type: {content_type}\ntruncated: {truncated}\n\n{text}"
            ),
            metadata,
            attachments: Vec::new(),
            additional_messages: Vec::new(),
            loaded_tools: Vec::new(),
        })
    }
}

/// The longest body excerpt a result shows; escaped as JSON, even a body of
/// quotes leaves room for the response block in the display budget.
const MAX_EXCERPT_BYTES: usize = 24 * 1024;

#[async_trait]
impl PreparedExecutor for WebfetchArgs {
    async fn execute(
        self: Box<Self>,
        context: ToolExecutionContext,
    ) -> Result<cookie_agent_runtime_api::ToolCompletion, ToolError> {
        // Cancelling the call drops the request, closing its connection.
        let result = tokio::select! {
            result = self.fetch() => result,
            () = context.cancellation.cancelled() => {
                Err(ToolError::execution("web_fetch cancelled"))
            }
        };
        result.map(cookie_agent_runtime_api::ToolCompletion::single)
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io::{self, BufRead, BufReader, Read, Write},
        net::{SocketAddr, TcpListener, TcpStream},
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
        thread::{self, JoinHandle},
    };

    use cookie_agent_protocol::{PermissionEffect, RunId, SessionId, ToolCallId};

    use super::*;

    struct HttpFixture {
        address: SocketAddr,
        stop: Arc<AtomicBool>,
        task: Option<JoinHandle<io::Result<()>>>,
    }

    impl HttpFixture {
        fn start() -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let address = listener.local_addr().unwrap();
            let stop = Arc::new(AtomicBool::new(false));
            let task_stop = Arc::clone(&stop);
            let task = thread::spawn(move || {
                while !task_stop.load(Ordering::Acquire) {
                    let (stream, _) = match listener.accept() {
                        Ok(connection) => connection,
                        Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                        Err(error) => return Err(error),
                    };
                    if task_stop.load(Ordering::Acquire) {
                        break;
                    }
                    // Early disconnects are normal when webfetch rejects or caps a body.
                    let _ = serve_connection(stream);
                }
                Ok(())
            });
            Self {
                address,
                stop,
                task: Some(task),
            }
        }

        fn url(&self) -> String {
            format!("http://{}", self.address)
        }
    }

    impl Drop for HttpFixture {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Release);
            // Wake accept even if shutdown races with the loop's stop check.
            let _ = TcpStream::connect(self.address);
            if let Some(task) = self.task.take() {
                task.join()
                    .expect("join HTTP fixture")
                    .expect("HTTP fixture accept");
            }
        }
    }

    fn serve_connection(mut stream: TcpStream) -> io::Result<()> {
        stream.set_read_timeout(Some(Duration::from_secs(10)))?;
        stream.set_write_timeout(Some(Duration::from_secs(10)))?;
        let mut reader = BufReader::new((&mut stream).take(16 * 1024));
        let mut request = String::new();
        reader.read_line(&mut request)?;
        loop {
            let mut header = String::new();
            if reader.read_line(&mut header)? == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            if header == "\r\n" {
                break;
            }
        }
        let Some(path) = request.split_whitespace().nth(1) else {
            return Ok(());
        };
        let (status, headers, body) = match path {
            "/first" => ("302 Found", "Location: /second\r\n", Vec::new()),
            "/second" => ("301 Moved Permanently", "Location: /html\r\n", Vec::new()),
            "/loop" => ("302 Found", "Location: /loop\r\n", Vec::new()),
            "/html" => (
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                b"<h1>Hello</h1><p>World <b>wide</b> web.</p>".to_vec(),
            ),
            "/cap" => (
                "200 OK",
                "Content-Type: text/plain\r\n",
                vec![b'x'; DOWNLOAD_CAP + 1],
            ),
            "/exact" => (
                "200 OK",
                "Content-Type: text/plain\r\n",
                vec![b'x'; DOWNLOAD_CAP],
            ),
            "/binary" => ("200 OK", "Content-Type: image/png\r\n", vec![0, 255]),
            "/big-html" => (
                "200 OK",
                "Content-Type: text/html\r\n",
                [
                    b"<p>start</p><!--".as_slice(),
                    &vec![b'x'; HTML_CONVERSION_CAP],
                ]
                .concat(),
            ),
            "/lines" => (
                "200 OK",
                "Content-Type: text/plain\r\n",
                b"first\nsecond\r\nlast".to_vec(),
            ),
            _ => (
                "404 Not Found",
                "Content-Type: application/json\r\n",
                b"{\"error\":\"missing\"}".to_vec(),
            ),
        };
        write!(
            stream,
            "HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )?;
        stream.write_all(&body)
    }

    async fn fetch(url: String, raw: bool) -> Result<PersistedToolResult, ToolError> {
        let result = WebfetchArgs {
            url: url.clone(),
            raw,
        }
        .fetch()
        .await?;
        assert_eq!(result.metadata["url"], url);
        let header = format!(
            "final_url: {}\nstatus_code: {}\ncontent_type: {}\ntruncated: {}\n\n",
            result.metadata["final_url"].as_str().unwrap(),
            result.metadata["status_code"].as_u64().unwrap(),
            result.metadata["content_type"].as_str().unwrap(),
            result.metadata["truncated"].as_bool().unwrap(),
        );
        assert!(result.output.starts_with(&header));
        assert_eq!(result.metadata.as_object().unwrap().len(), 5);
        Ok(result)
    }

    fn body(result: &PersistedToolResult) -> &str {
        result.output.split_once("\n\n").unwrap().1
    }

    #[test]
    fn fixture_shutdown_wakes_blocking_accept() {
        drop(HttpFixture::start());
    }

    #[tokio::test]
    async fn fixture_keeps_serving_after_dropped_connections() {
        let server = HttpFixture::start();
        for request in ["", "GET /html HTTP/1.1\r\nHost: incomplete"] {
            let mut stream = TcpStream::connect(server.address).unwrap();
            stream.write_all(request.as_bytes()).unwrap();
        }
        let result = fetch(format!("{}/lines", server.url()), false)
            .await
            .unwrap();
        assert_eq!(body(&result), "first\nsecond\r\nlast");
    }

    #[test]
    fn webfetch_keeps_standard_bounded_retention() {
        let spec = WebfetchTool::coding()
            .tools_for_session(&SessionToolContext::new(SessionId::new_v7()))
            .unwrap()
            .remove(0);
        assert_eq!(
            spec.result_truncation,
            cookie_agent_runtime_api::ToolResultTruncationPolicy::Bounded
        );
    }

    #[tokio::test]
    async fn redirects_preserve_initial_url_and_record_final_url() {
        let server = HttpFixture::start();
        let base = server.url();
        let result = fetch(format!("{base}/first"), false).await.unwrap();
        assert_eq!(result.metadata["url"], format!("{base}/first"));
        assert_eq!(result.metadata["final_url"], format!("{base}/html"));
        assert_eq!(result.metadata["status_code"], 200);
        assert_eq!(result.metadata["content_type"], "text/html; charset=utf-8");
        assert_eq!(result.metadata["truncated"], false);
        let error = fetch(format!("{base}/loop"), false).await.unwrap_err();
        assert!(matches!(error, ToolError::RedirectError(_)), "{error}");
        let result = fetch(format!("{base}/html"), true).await.unwrap();
        assert_eq!(result.metadata["status_code"], 200);
    }

    #[tokio::test]
    async fn html_raw_and_plaintext_and_http_errors() {
        let server = HttpFixture::start();
        let base = server.url();
        let rendered = fetch(format!("{base}/html"), false).await.unwrap();
        let text = body(&rendered);
        assert!(text.contains("Hello") && text.contains("World"));
        assert!(!text.contains("<h1>") && !text.contains("<b>"));
        let raw = fetch(format!("{base}/html"), true).await.unwrap();
        assert_eq!(body(&raw), "<h1>Hello</h1><p>World <b>wide</b> web.</p>");
        for raw in [false, true] {
            let json = fetch(format!("{base}/missing?q=1"), raw).await.unwrap();
            assert_eq!(json.metadata["status_code"], 404);
            assert_eq!(body(&json), "{\"error\":\"missing\"}");
            let lines = fetch(format!("{base}/lines"), raw).await.unwrap();
            assert_eq!(body(&lines), "first\nsecond\r\nlast");
            assert_eq!(lines.output.lines().count(), 8);
            assert!(
                matches!(fetch(format!("{base}/binary"), raw).await, Err(ToolError::UnsupportedContentType(content_type)) if content_type == "image/png")
            );
        }
    }

    #[tokio::test]
    async fn results_show_the_response_and_a_body_excerpt() {
        let server = HttpFixture::start();
        let base = server.url();
        let lines = fetch(format!("{base}/lines"), false).await.unwrap();
        assert_eq!(
            lines.display,
            [
                Open::Known(DisplayBlock::key_value([
                    ("status", "200"),
                    ("content type", "text/plain"),
                    ("final URL", format!("{base}/lines").as_str()),
                ])),
                // Carriage returns are not display text.
                Open::Known(DisplayBlock::text("first\nsecond\nlast")),
            ]
        );
        let capped = fetch(format!("{base}/cap"), false).await.unwrap();
        let [
            Open::Known(DisplayBlock::KeyValue { entries, .. }),
            Open::Known(DisplayBlock::Text {
                text,
                omitted_lines: Some(1),
            }),
        ] = capped.display.as_slice()
        else {
            panic!("a key-value block and a cut body: {:?}", capped.display);
        };
        assert_eq!(entries[3].key, "truncated");
        assert_eq!(*text, "x".repeat(MAX_EXCERPT_BYTES));
        cookie_agent_protocol::validate_display(&capped.display).expect("within the budget");
    }

    #[test]
    fn the_call_shows_its_link() {
        let presentation = WebfetchTool::coding().presentation(&ToolCall {
            id: ToolCallId::new_v7(),
            name: "web_fetch".into(),
            arguments: serde_json::json!({"url": "https://example.com/a", "raw": true}),
        });
        assert_eq!(presentation.title.as_str(), "Fetch https://example.com/a");
        assert_eq!(
            presentation.hint.as_ref().map(|hint| hint.as_str()),
            Some("fetch")
        );
        assert_eq!(
            presentation.arguments,
            [
                Open::Known(DisplayBlock::Link {
                    url: "https://example.com/a".into(),
                    label: None
                }),
                Open::Known(DisplayBlock::key_value([("raw", "yes")])),
            ]
        );
    }

    #[tokio::test]
    async fn download_cap_returns_prefix_and_only_truncates_over_cap() {
        let server = HttpFixture::start();
        let base = server.url();
        for (path, truncated) in [("cap", true), ("exact", false)] {
            let result = fetch(format!("{base}/{path}"), false).await.unwrap();
            assert_eq!(result.metadata["truncated"], truncated);
            assert_eq!(body(&result), "x".repeat(DOWNLOAD_CAP));
        }
        let html = fetch(format!("{base}/big-html"), false).await.unwrap();
        assert_eq!(html.metadata["truncated"], true);
        assert_eq!(body(&html).trim(), "start");
        let raw = fetch(format!("{base}/big-html"), true).await.unwrap();
        assert_eq!(raw.metadata["truncated"], false);
    }

    async fn prepare(arguments: serde_json::Value) -> Result<PreparedTool, ToolError> {
        WebfetchTool::coding()
            .prepare(
                ToolPreparationContext {
                    session: SessionId::new_v7(),
                    run: RunId::new_v7(),
                    origin: cookie_agent_runtime_api::ToolOrigin::Base,
                    turn_context: crate::test_turn_context(),
                },
                ToolCall {
                    id: ToolCallId::new_v7(),
                    name: "web_fetch".into(),
                    arguments,
                },
            )
            .await
    }

    #[tokio::test]
    async fn validates_scheme_and_strict_arguments_without_network() {
        for url in [
            "file:///tmp/a",
            "ftp://example.org",
            "HTTPS://example.org",
            " example.org",
        ] {
            assert!(matches!(
                prepare(serde_json::json!({"url": url})).await,
                Err(ToolError::InvalidUrl(_))
            ));
        }
        for args in [
            serde_json::json!({}),
            serde_json::json!({"url":"https://example.org", "raw":"true"}),
            serde_json::json!({"url":"https://example.org", "limit":1}),
        ] {
            assert!(prepare(args).await.is_err());
        }
        let prepared = prepare(serde_json::json!({"url":"http://"})).await.unwrap();
        assert_eq!(prepared.normalized_arguments()["raw"], false);
        assert!(matches!(
            fetch("http://".into(), false).await,
            Err(ToolError::InvalidUrl(_))
        ));
    }

    #[tokio::test]
    async fn one_initial_url_resource_includes_query_and_defaults_to_ask() {
        use cookie_agent_protocol::{
            AgentDocumentSource, AgentId, AgentMode, AgentSnapshot, PermissionAction,
            PermissionRule, Sha256Digest, WildcardPattern,
        };
        let server = HttpFixture::start();
        let url = format!("{}/html?token=given", server.url());
        let prepared = prepare(serde_json::json!({"url":url})).await.unwrap();
        let prepared = crate::identified(
            &WebfetchTool::coding(),
            "web_fetch",
            &std::env::temp_dir(),
            prepared,
        );
        assert_eq!(prepared.operation().resources().len(), 1);
        assert_eq!(prepared.policy_labels(), [Some(url.clone())]);
        assert_eq!(
            WebfetchTool::coding()
                .get_display_argument("web_fetch", prepared.normalized_arguments())
                .unwrap(),
            url
        );
        let mut policy = AgentSnapshot {
            agent: AgentId::new("test").unwrap(),
            mode: AgentMode::Primary,
            description: "Test".into(),
            document_source: AgentDocumentSource::User,
            document_fingerprint: Sha256Digest::of_bytes(b"test"),
            composed_prompt: "test".into(),
            prompt_fingerprint: Sha256Digest::of_bytes(b"test"),
            max_output_tokens: 0,
            permissions: Vec::new(),
            delegation: None,
            fallback_chain: Vec::new(),
            selected_suffix_start: 0,
            exposure: Default::default(),
        };
        let pipeline = cookie_agent_engine::permissions::PermissionPipeline::default();
        let decide = |policy: &AgentSnapshot| {
            pipeline.decide_operation(
                policy,
                prepared.operation(),
                prepared.policy_labels(),
                Some(std::env::temp_dir().as_path()),
            )
        };
        assert_eq!(decide(&policy).effect, PermissionEffect::Ask);
        policy.permissions.push(PermissionRule {
            runtime: None,
            action: PermissionAction::WEB_FETCH,
            resource: WildcardPattern::new(url.split('?').next().unwrap()).unwrap(),
            effect: PermissionEffect::Allow,
        });
        // The allow without the query does not match, so it still asks.
        assert_eq!(decide(&policy).effect, PermissionEffect::Ask);
        policy.permissions[0].resource = WildcardPattern::new(&url).unwrap();
        for effect in [
            PermissionEffect::Allow,
            PermissionEffect::Ask,
            PermissionEffect::Deny,
        ] {
            policy.permissions[0].effect = effect;
            let decision = decide(&policy);
            assert_eq!(decision.effect, effect);
            assert_eq!(decision.evaluations.len(), 1);
            assert_eq!(decision.evaluations[0].trace.normalized_resource, url);
        }
    }
}

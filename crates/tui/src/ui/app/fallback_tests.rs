use super::*;
use cookie_agent_protocol::{
    EventSubscriptionMessage, MessageFrame, PersistedModelBinding, Transport, TransportError,
};
use serde_json::{Value, json};
use tokio::sync::mpsc;

struct TestStream {
    incoming: mpsc::UnboundedReceiver<MessageFrame>,
    sent: mpsc::UnboundedSender<MessageFrame>,
}

#[async_trait::async_trait]
impl Transport for TestStream {
    async fn send(&mut self, frame: MessageFrame) -> Result<(), TransportError> {
        self.sent.send(frame).map_err(|_| TransportError::Closed)
    }
    async fn recv(&mut self) -> Result<Option<MessageFrame>, TransportError> {
        Ok(self.incoming.recv().await)
    }
}

struct Harness {
    app: App,
    requests: mpsc::UnboundedReceiver<Value>,
    responses: mpsc::UnboundedSender<MessageFrame>,
    template: StoredEvent,
    history: Vec<StoredEvent>,
    a: PersistedModelBinding,
    b: PersistedModelBinding,
}

impl Harness {
    async fn new() -> Self {
        // Reuse a real frozen run fixture instead of inventing a second binding schema.
        let template: StoredEvent = serde_json::from_str(
            include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../engine_store/tests/fixtures/events-current-delegation.jsonl"
            ))
            .lines()
            .nth(1)
            .unwrap(),
        )
        .unwrap();
        let EventPayload::RunStarted {
            agent, selection, ..
        } = &template.payload
        else {
            unreachable!()
        };
        let selected_suffix = agent
            .as_deref()
            .expect("a format-8 snapshot")
            .selected_suffix();
        let a = selected_suffix[0].clone();
        let b = selected_suffix[1].clone();
        let mut models = selected_suffix.iter().map(|binding| {
            serde_json::from_value::<AvailableModelDescriptor>(json!({
                "key":binding.selection.model, "display_name":binding.selection.model.to_string(),
                "capabilities":{"input":["text"],"output":["text"],"context_tokens":8192,"output_tokens":2048,"tool_calling":true,"parallel_tool_calls":true,"structured_output":false,"reasoning":false,"temperature":true,"top_p":true,"seed":false,"native_replay":"unsupported","cancellation":"local_only","media":{}},
                "input_media":[],
                "variants":[],"variant_order":[],"default_variant":null,
            })).unwrap()
        }).collect::<Vec<_>>();
        models.sort_by(|left, right| left.key.cmp(&right.key));
        let runtime = serde_json::from_value(json!({
            "revision":"view-fallback",
            "catalog":{"source":"network","stale":false,"age":"current","provider_quarantine_count":0,"model_quarantine_count":0,"last_error":null},
            "providers":[],"models":models,"agents":[{"id":selection.agent,"preset":null,"description":"Fixture agent","mode":"primary","enabled":true,"runnable_as_root":true,"resolved_fallback":selected_suffix.iter().map(|binding| binding.selection.clone()).collect::<Vec<_>>(),"delegation_targets":[]}],
        })).unwrap();
        let (responses, incoming) = mpsc::unbounded_channel();
        let (sent, mut outgoing) = mpsc::unbounded_channel();
        let (runs, requests) = mpsc::unbounded_channel();
        let replies = responses.clone();
        tokio::spawn(async move {
            while let Some(frame) = outgoing.recv().await {
                let request = match frame {
                    MessageFrame::Value(value) => value,
                    MessageFrame::Text(text) => serde_json::from_str(&text).unwrap(),
                    MessageFrame::Bytes(bytes) => serde_json::from_slice(&bytes).unwrap(),
                };
                if request["method"] == cookie_agent_protocol::SESSION_SUBMIT_INPUT_METHOD {
                    let _ = runs.send(request);
                } else {
                    let _ = replies.send(MessageFrame::Value(json!({"jsonrpc":"2.0","id":request["id"],"error":{"code":-32601,"message":"fixture method unavailable"}})));
                }
            }
        });
        let client = Client::connect_stream(TestStream { incoming, sent });
        let mut app = App::new_with_config(
            client,
            false,
            crate::SessionPlacement::default(),
            TuiConfig::default(),
            Theme::default(),
        )
        .await
        .unwrap();
        app.install_initial_runtime(runtime);
        app.selected = Some(template.session_id);
        app.draft = Some(selection.clone());
        let mut harness = Self {
            app,
            requests,
            responses,
            template,
            history: vec![],
            a,
            b,
        };
        let run = cookie_agent_protocol::RunId::new_v7();
        let start = harness.started(1, run, ClientRunId::new("previous-run").unwrap());
        let committed = harness.committed(2, run);
        let completed = harness.completed(3, run);
        harness.history = vec![start, committed, completed];
        for event in harness.history.clone() {
            harness.live(event).await;
        }
        harness.listed(false).await;
        harness.listed(true).await;
        assert_eq!(
            harness.app.draft.as_ref().unwrap().model,
            harness.b.selection
        );
        harness
    }

    fn started(&self, seq: u64, run: cookie_agent_protocol::RunId, id: ClientRunId) -> StoredEvent {
        let mut event = self.template.clone();
        event.seq = seq;
        event.run_id = Some(run);
        if let EventPayload::RunStarted {
            client_run_id,
            input_through_seq,
            ..
        } = &mut event.payload
        {
            *client_run_id = id;
            *input_through_seq = seq;
        }
        event
    }

    fn committed(&self, seq: u64, run: cookie_agent_protocol::RunId) -> StoredEvent {
        let mut event = self.template.clone();
        event.seq = seq;
        event.run_id = Some(run);
        event.payload = EventPayload::ModelTurnCommitted {
            attempt_id: cookie_agent_protocol::AttemptId::new_v7(),
            model_turn_seq: seq,
            input_through_seq: seq,
            resolved_model: cookie_agent_protocol::ResolvedModelRef {
                selection: self.b.selection.clone(),
                provider_id: self.b.selection.model.provider_id(),
                model_id: self.b.selection.model.model_id(),
                adapter_id: cookie_agent_protocol::AdaptorId::OPENAI_RESPONSES,
                selection_fingerprint: self.b.selection_fingerprint.clone(),
            },
            turn: cookie_agent_protocol::PersistedModelTurn {
                content: vec![],
                provider_options: Default::default(),
                finish_reason: cookie_agent_protocol::ModelFinishReason::Stop,
                usage: Default::default(),
                response_metadata: Default::default(),
                provider_metadata: Default::default(),
                native_replay: None,
            },
            warnings: vec![],
            prefix_fingerprint: None,
        };
        event
    }

    fn completed(&self, seq: u64, run: cookie_agent_protocol::RunId) -> StoredEvent {
        let mut event = self.template.clone();
        event.seq = seq;
        event.run_id = Some(run);
        event.payload =
            EventPayload::run_finished(cookie_agent_protocol::RunOutcome::completed(None));
        event
    }

    /// The session's listing reaches the view: its settings hold the
    /// fallback `b` the run settled on when `settled`, as the daemon writes
    /// them once a turn commits there (`docs/site/specs/session-setup.md`
    /// section 4.2).
    async fn listed(&mut self, settled: bool) {
        let EventPayload::RunStarted { selection, .. } = &self.template.payload else {
            unreachable!()
        };
        let model = settled.then(|| {
            json!({
                "selection": RunSelection { model: self.b.selection.clone(), ..selection.clone() },
                "settled_fallback": true,
            })
        });
        let session = serde_json::from_value(json!({
            "session_id": self.template.session_id,
            "origin": {"type": "root"},
            "short_id": null,
            "cwd_identity": "/workspace",
            "title": null,
            "last_agent_activity": null,
            "creation_selection": selection,
            "settings": {"model": model},
            "runtime_revision": format!("sha256:{}", "1".repeat(64)),
            "catalog_revision": format!("sha256:{}", "2".repeat(64)),
            "provider_state_revision": format!("sha256:{}", "3".repeat(64)),
            "model_revision": format!("sha256:{}", "4".repeat(64)),
            "agent_revision": format!("sha256:{}", "5".repeat(64)),
            "recipe_registry_revision": format!("sha256:{}", "6".repeat(64)),
            "manifest_revision": format!("sha256:{}", "7".repeat(64)),
            "title_updated_seq": 0,
            "last_event_seq": 3,
            "last_activity": "2026-12-22T00:00:00Z",
            "status": "idle",
            "skipped_events": [],
        }))
        .expect("session meta");
        self.app
            .apply_sessions_change(
                cookie_agent_protocol::SessionsChangedNotification::Upserted { session },
            )
            .await;
    }

    async fn live(&mut self, event: StoredEvent) {
        self.app
            .handle_delivery(ClientDelivery::Live {
                message: Box::new(EventSubscriptionMessage::Event {
                    event: std::sync::Arc::new(event),
                }),
                generation: 0,
            })
            .await;
    }

    async fn submit(&mut self) -> (Value, cookie_agent_protocol::SessionSubmitInputParams) {
        self.app.submit_prompt("continue".into());
        let request = tokio::time::timeout(Duration::from_secs(3), self.requests.recv())
            .await
            .unwrap()
            .unwrap();
        let params = serde_json::from_value(request["params"].clone()).unwrap();
        (request, params)
    }

    async fn reply(&mut self, request: &Value, accepted: bool) {
        let frame = if accepted {
            json!({"jsonrpc":"2.0","id":request["id"],"result":{"outcome":"started","run_id":cookie_agent_protocol::RunId::new_v7()}})
        } else {
            json!({"jsonrpc":"2.0","id":request["id"],"error":{"code":-32000,"message":"run rejected"}})
        };
        self.responses.send(MessageFrame::Value(frame)).unwrap();
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                let update = self.app.rpc_updates_rx.recv().await.unwrap();
                let finished = matches!(update, RpcUpdate::SendFinished { .. });
                self.app.handle_rpc_update(update);
                if finished {
                    break;
                }
            }
        })
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn replay_only_admission_consumes_reset_and_next_submission_uses_successful_fallback() {
    let mut h = Harness::new().await;
    h.app.set_draft_model(h.a.selection.model.clone());
    let (request, params) = h.submit().await;
    assert!(params.reset_fallback);
    let session_id = h.template.session_id;
    let run = cookie_agent_protocol::RunId::new_v7();
    let mut history = h.history.clone();
    history.extend([
        h.started(4, run, params.client_run_id),
        h.committed(5, run),
        h.completed(6, run),
    ]);
    h.app
        .handle_delivery(ClientDelivery::ReplayStart {
            session_id,
            generation: 1,
            final_seq: 6,
            rebuild: true,
            history: None,
        })
        .await;
    for event in history {
        let seq = event.seq;
        h.app
            .handle_delivery(ClientDelivery::ReplayEvent {
                session_id,
                generation: 1,
                final_seq: 6,
                event: Box::new(event),
            })
            .await;
        if seq < 4 {
            assert!(
                h.app.draft_reset_fallback,
                "historical matching selection is not this admission"
            );
        } else {
            assert!(!h.app.draft_reset_fallback);
        }
        assert_eq!(
            h.app.draft.as_ref().unwrap().model,
            h.a.selection,
            "wait for the replay projection swap"
        );
    }
    h.app
        .handle_delivery(ClientDelivery::ReplayEnd {
            session_id,
            generation: 1,
            final_seq: 6,
        })
        .await;
    // The run settled on `b` again, which the settings already said.
    h.listed(true).await;
    h.app.sync_session_model_draft();
    assert_eq!(h.app.draft.as_ref().unwrap().model, h.b.selection);
    h.reply(&request, true).await; // The late RPC acknowledgement is idempotent.
    let (_, next) = h.submit().await;
    assert_eq!(
        next.selection.expect("draft selection").model,
        h.b.selection
    );
    assert!(!next.reset_fallback);
}

#[tokio::test]
async fn rpc_admission_consumes_reset_without_syncing_the_previous_run() {
    let mut h = Harness::new().await;
    h.app.set_draft_model(h.a.selection.model.clone());
    let (request, params) = h.submit().await;
    h.reply(&request, true).await;
    assert!(!h.app.draft_reset_fallback);
    h.app.sync_session_model_draft();
    assert_eq!(h.app.draft.as_ref().unwrap().model, h.a.selection);
    let run = cookie_agent_protocol::RunId::new_v7();
    h.live(h.started(4, run, params.client_run_id)).await;
    h.live(h.committed(5, run)).await;
    h.live(h.completed(6, run)).await;
    h.listed(true).await;
    let (_, next) = h.submit().await;
    assert_eq!(
        next.selection.expect("draft selection").model,
        h.b.selection
    );
    assert!(!next.reset_fallback);
}

#[tokio::test]
async fn old_acknowledgements_cannot_consume_newer_choices_or_another_sessions_intent() {
    let mut h = Harness::new().await;
    h.app.set_draft_model(h.a.selection.model.clone());
    let (request, params) = h.submit().await;
    // A later choice can even return to the identical selection: identity alone
    // cannot determine which explicit intent an acknowledgement consumed.
    h.app.set_draft_model(h.b.selection.model.clone());
    h.app.set_draft_model(h.a.selection.model.clone());
    h.reply(&request, true).await;
    assert!(h.app.draft_reset_fallback);
    h.live(h.started(
        4,
        cookie_agent_protocol::RunId::new_v7(),
        params.client_run_id,
    ))
    .await;
    assert!(h.app.draft_reset_fallback);
    h.app.set_selected_session(SessionId::new_v7());
    h.app.set_draft_model(h.a.selection.model.clone());
    let (other_request, other_params) = h.submit().await;
    let generation = h.app.draft_generation;
    h.app.handle_rpc_update(RpcUpdate::SendFinished {
        session_id: h.template.session_id,
        key: other_params.client_run_id.clone(),
        draft_generation: generation,
        result: Ok(cookie_agent_protocol::SessionSubmitInputResult::Started {
            run_id: cookie_agent_protocol::RunId::new_v7(),
        }),
    });
    assert!(
        h.app.draft_reset_fallback,
        "wrong-session ACK cannot consume an intent even with matching ID/generation"
    );
    h.reply(&other_request, false).await;
    assert!(
        h.app.draft_reset_fallback,
        "rejection keeps the intent armed"
    );
    let (_, retry) = h.submit().await;
    assert!(retry.reset_fallback);
    assert_eq!(
        retry.selection.expect("draft selection").model,
        h.a.selection
    );
}

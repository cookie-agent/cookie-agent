//! Request-only reconstruction of historical Responses turns for a different wire model.

use cookie_agent_models::adapters::{OvenAdapterFamily, wire_adapter_for_protocol};
use cookie_agent_protocol::{AdaptorId, EventPayload, PersistedAssistantPart, RunId};
use oven_sdk::{AssistantPart, CompletedTurn};

use super::{
    AssistantRecord, FrozenModelBinding, HashMap, HashSet, HistoryError, ModelFinishReason,
    SessionArtifacts, StoredEvent, restore_turn_with_store, wire_model, wire_safe_call_id,
};

pub(super) const SOURCE_WIRE_MODEL: &str = "cookie_agent.replay_source_wire_model_id";
const OPENAI_REASONING: &str = "openai.responses.reasoning_continuation";
const OPENAI_MESSAGE: &str = "openai.responses.message_continuation";
const AZURE_REASONING: &str = oven_sdk::replay::AZURE_RESPONSES_CONTINUATION;
const AZURE_FINGERPRINT: &str = oven_sdk::replay::AZURE_RESPONSES_FINGERPRINT_KIND;

pub(super) struct Projection<'a> {
    binding: &'a FrozenModelBinding,
    target_wire: &'a str,
    azure_target: bool,
    latest_start: Option<(RunId, u64)>,
    finished: HashMap<RunId, u64>,
}

impl<'a> Projection<'a> {
    pub(super) fn new(binding: &'a FrozenModelBinding) -> Option<Self> {
        let family = wire_adapter_for_protocol(binding.descriptor.adapter_id.as_str())?;
        if !matches!(
            family,
            OvenAdapterFamily::OpenaiResponses | OvenAdapterFamily::AzureOpenaiResponses
        ) {
            return None;
        }
        Some(Self {
            binding,
            target_wire: binding
                .descriptor
                .provider_metadata
                .get("cookie_agent.wire_model_id")
                .and_then(serde_json::Value::as_str)
                .unwrap_or(binding.descriptor.identity.model_id.as_str()),
            azure_target: family == OvenAdapterFamily::AzureOpenaiResponses,
            latest_start: None,
            finished: HashMap::new(),
        })
    }

    pub(super) fn record(&mut self, event: &StoredEvent) {
        let Some(run) = event.run_id else { return };
        match event.payload {
            EventPayload::RunStarted { .. } => self.latest_start = Some((run, event.seq)),
            EventPayload::RunFinished { .. } => {
                self.finished.insert(run, event.seq);
            }
            _ => {}
        }
    }

    /// A later run admission proves the originating run is over even if the
    /// compacted event view retained a call by back-reference but not its run
    /// finish. Tool replies must have arrived before that admission.
    fn historical_boundary(&self, assistant: &AssistantRecord<'_>) -> Option<u64> {
        let run = assistant.run_id?;
        let commit = assistant.prefix.seq;
        if let Some((later_run, start)) = self.latest_start
            && run != later_run
            && commit < start
        {
            return Some(start);
        }
        self.finished.get(&run).copied().filter(|end| *end > commit)
    }

    pub(super) fn restore(
        &self,
        assistant: &AssistantRecord<'_>,
        store: SessionArtifacts<'_>,
    ) -> Result<Option<CompletedTurn>, HistoryError> {
        let origin = assistant.resolved_model;
        if origin.adapter_id != AdaptorId::OPENAI_RESPONSES
            && origin.adapter_id != AdaptorId::AZURE_OPENAI_RESPONSES
        {
            return Ok(None);
        }
        let turn = &assistant.turn;
        let none = |reason| HistoryError::UnsafeResponsesModelSwitch {
            turn_seq: assistant.prefix.seq,
            reason,
        };
        let source_wire = turn
            .provider_metadata
            .get(SOURCE_WIRE_MODEL)
            .and_then(serde_json::Value::as_str)
            .filter(|value| !value.is_empty());
        // Local model names, variants, and provider aliases are not wire
        // identity. In particular, leave SDK-compatible same-wire replay
        // alone (including across the OpenAI and Azure adapters).
        if source_wire == Some(self.target_wire) {
            return Ok(None);
        }
        let opaque_reasoning = || {
            turn.content.iter().any(|part| {
                matches!(part, PersistedAssistantPart::Custom { kind, .. }
                    if matches!(kind.as_str(), OPENAI_REASONING | AZURE_REASONING))
            }) || turn.native_replay.as_ref().is_some_and(|artifact| {
                artifact
                    .payload()
                    .get("items")
                    .and_then(serde_json::Value::as_array)
                    .is_some_and(|items| {
                        items.iter().any(|item| {
                            item["type"] == "reasoning"
                                && item["encrypted_content"]
                                    .as_str()
                                    .is_some_and(|s| !s.is_empty())
                        })
                    })
            })
        };
        if source_wire.is_none() {
            if opaque_reasoning() && origin != &wire_model(self.binding) {
                return Err(none("the originating wire model is unknown"));
            }
            return Ok(None);
        }
        if turn.native_replay.is_none() && !opaque_reasoning() {
            return Ok(None);
        }
        let Some(cutoff) = self.historical_boundary(assistant) else {
            // Only substitute historical turns. Leave ongoing plain replay
            // to the SDK; an opaque continuation is not safe to switch here.
            return if opaque_reasoning() {
                Err(none("the originating turn is still in flight"))
            } else {
                Ok(None)
            };
        };
        if !matches!(
            turn.finish_reason,
            ModelFinishReason::Stop | ModelFinishReason::ToolCalls
        ) {
            return Err(none("the originating model turn did not complete"));
        }
        let mut ids = HashSet::new();
        for call in &assistant.calls {
            let id = call.model_call_id.as_str();
            if id.is_empty() || wire_safe_call_id(id) != id || !ids.insert(id) {
                return Err(none(
                    "the turn's tool call IDs cannot be replayed unchanged",
                ));
            }
            if !call.exact_owner
                || !call
                    .result_seq
                    .is_some_and(|seq| assistant.prefix.seq < seq && seq < cutoff)
            {
                return Err(none(
                    "a tool call has no matching completed recorded result",
                ));
            }
        }

        // Validate the entire source envelope with Oven's codec against the
        // original normalized turn. Do not interpret provider-native items or
        // use them as a second source of text, call IDs, or arguments.
        let (mut restored, _) = restore_turn_with_store(turn, origin, store, self.binding)?;
        let valid = restored
            .finish
            .native_replay
            .as_ref()
            .is_some_and(|artifact| {
                oven_sdk::replay::responses_items(artifact, &restored.message.content).is_some()
            });
        if !valid {
            return Err(none(
                "the native Responses history does not match its recorded turn",
            ));
        }

        let mut content = Vec::with_capacity(restored.message.content.len());
        for part in restored.message.content {
            match part {
                AssistantPart::Text(mut text) => {
                    text.metadata = None;
                    content.push(AssistantPart::Text(text));
                }
                AssistantPart::ToolCall(mut call) => {
                    // The normalized encoder otherwise sends the originating
                    // function item ID as well as the portable call ID.
                    call.provider_item_id = None;
                    call.metadata = None;
                    content.push(AssistantPart::ToolCall(call));
                }
                AssistantPart::Reasoning(_) => {}
                AssistantPart::Custom(part)
                    if matches!(
                        part.kind.as_str(),
                        OPENAI_REASONING | OPENAI_MESSAGE | AZURE_REASONING | AZURE_FINGERPRINT
                    ) => {}
                AssistantPart::Custom(part)
                    if self.azure_target && part.kind == "azure.openai.refusal" =>
                {
                    content.push(AssistantPart::Custom(part));
                }
                _ => {
                    return Err(none(
                        "a part has no faithful normalized Responses representation",
                    ));
                }
            }
        }
        restored.message.content = content;
        restored.message.provider_options.clear();
        restored.finish.native_replay = None;
        restored.finish.response_metadata.clear();
        restored.finish.provider_metadata.clear();
        Ok(Some(restored))
    }
}

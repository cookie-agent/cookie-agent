//! How a subagent's run ended when it did not complete, and the last thing
//! it said: what its `<subagent_report>` and `read_subagent_result` tell the
//! parent about a failed, cancelled, or interrupted run.

use cookie_agent_protocol::{
    EventOrigin, ModelErrorKind, Open, PersistedAssistantPart, RunId, RunOutcome, SessionStatus,
    StoredEvent,
};

use crate::runtime::{EngineError, Event};

/// A run that ended without completing: its status and, when one was
/// recorded, why, in plain words.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(in crate::runtime) struct RunEnding {
    pub(in crate::runtime) status: SessionStatus,
    pub(in crate::runtime) reason: Option<String>,
}

impl RunEnding {
    /// The ending of a run whose outcome was not read: only its status.
    pub(super) fn bare(status: SessionStatus) -> Option<Self> {
        matches!(
            status,
            SessionStatus::Failed | SessionStatus::Cancelled | SessionStatus::Interrupted
        )
        .then_some(Self {
            status,
            reason: None,
        })
    }

    /// The report's first line: how the run ended, and why.
    pub(in crate::runtime) fn sentence(&self) -> String {
        // A cancelled run reads as stopped, as its status does.
        let what = match self.status {
            SessionStatus::Failed => "The run failed",
            SessionStatus::Cancelled => "The run was stopped",
            _ => "The run was interrupted",
        };
        match self
            .reason
            .as_deref()
            .map(|reason| reason.trim_end_matches('.'))
        {
            // "stopped by the user" says it whole: "The run was stopped by the user."
            Some(reason)
                if self.status == SessionStatus::Cancelled && reason.starts_with("stopped ") =>
            {
                format!("The run was {reason}.")
            }
            Some(reason) if !reason.is_empty() => format!("{what}: {reason}."),
            _ => format!("{what}."),
        }
    }

    /// The label over the run's last message, which is not its result.
    pub(super) fn last_message_label(&self) -> &'static str {
        match self.status {
            SessionStatus::Failed => "Last message before it failed (not its result):",
            _ => "Last message before it stopped (not its result):",
        }
    }
}

/// What a session's run left behind: its last assistant message and, when it
/// did not complete, how it ended.
#[derive(Debug, Default, Eq, PartialEq)]
pub(in crate::runtime) struct RunEnd {
    pub(in crate::runtime) text: String,
    pub(in crate::runtime) ending: Option<RunEnding>,
}

/// What `run` of `log` left behind, or, with no `run`, the log's latest run.
/// The text is that run's completed answer, else its last model turn's
/// text; never an earlier run's.
pub(in crate::runtime) fn run_end(
    log: &crate::events::EventLog,
    run: Option<RunId>,
) -> Result<RunEnd, EngineError> {
    let mut scan = RunScan::new(run);
    for event in log.history_for_run(run) {
        let event = event?;
        scan.observe(&event);
    }
    Ok(scan.finish())
}

/// Folds a log's events into a [`RunEnd`].
struct RunScan {
    run: Option<RunId>,
    final_text: Option<String>,
    turn_text: Option<String>,
    ending: Option<RunEnding>,
}

impl RunScan {
    fn new(run: Option<RunId>) -> Self {
        Self {
            run,
            final_text: None,
            turn_text: None,
            ending: None,
        }
    }

    fn observe(&mut self, event: &StoredEvent) {
        if self.run.is_some() && event.run_id != self.run {
            return;
        }
        match &event.payload {
            // Following the latest run, a new one starts afresh.
            Event::RunStarted { .. } if self.run.is_none() => {
                self.final_text = None;
                self.turn_text = None;
                self.ending = None;
            }
            Event::ModelTurnCommitted { turn, .. } => {
                let text = turn
                    .content
                    .iter()
                    .filter_map(|part| match part {
                        PersistedAssistantPart::Text { text, .. } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect::<String>();
                if !text.is_empty() {
                    self.turn_text = Some(text);
                }
            }
            Event::RunFinished { outcome } => {
                if let Open::Known(RunOutcome::Completed {
                    final_text: Some(text),
                    ..
                }) = outcome
                {
                    self.final_text = Some(text.clone());
                }
                self.ending = ending(event.origin.as_ref(), outcome);
            }
            _ => {}
        }
    }

    fn finish(self) -> RunEnd {
        RunEnd {
            text: self.final_text.or(self.turn_text).unwrap_or_default(),
            ending: self.ending,
        }
    }
}

/// How a run that finished with `outcome` ended, or `None` when it completed.
fn ending(origin: Option<&EventOrigin>, outcome: &Open<RunOutcome>) -> Option<RunEnding> {
    let status = outcome.status();
    if cookie_agent_protocol::restart_end(origin, outcome).is_some() {
        return Some(RunEnding {
            status,
            reason: Some("the daemon restarted during the run".into()),
        });
    }
    let reason = match outcome {
        Open::Known(RunOutcome::Completed { .. }) => return None,
        Open::Known(RunOutcome::Failed {
            error, model_error, ..
        }) => Some(match model_error {
            Some(model) => {
                let mut text = match kind_words(model.kind) {
                    Some(kind) => format!("model error ({kind}): {}", model.message.as_str()),
                    None => format!("model error: {}", model.message.as_str()),
                };
                if let Some(said) = provider_message(model)
                    && !text.contains(&said)
                {
                    text.push_str(": ");
                    text.push_str(&said);
                }
                text
            }
            None => error.as_str().to_owned(),
        }),
        Open::Known(RunOutcome::Cancelled { reason } | RunOutcome::Interrupted { reason }) => {
            reason.as_ref().map(|reason| reason.as_str().to_owned())
        }
        Open::Unknown { .. } => None,
    };
    Some(RunEnding { status, reason })
}

/// The most of a provider's own error message a reason carries.
const PROVIDER_MESSAGE_MAX_CHARS: usize = 300;

/// What the provider itself said, when its error body is JSON with a message
/// (`{"error": {"message": …}}` or `{"message": …}`), on one line.
fn provider_message(model: &cookie_agent_protocol::ModelErrorSummary) -> Option<String> {
    let body =
        serde_json::from_str::<serde_json::Value>(model.response_body.as_ref()?.as_str()).ok()?;
    let said = ["/error/message", "/message", "/error"]
        .iter()
        .find_map(|pointer| body.pointer(pointer)?.as_str())?;
    let said = said.split_whitespace().collect::<Vec<_>>().join(" ");
    if said.is_empty() {
        return None;
    }
    Some(match said.char_indices().nth(PROVIDER_MESSAGE_MAX_CHARS) {
        Some((cut, _)) => format!("{}…", &said[..cut]),
        None => said,
    })
}

/// A model error's kind in plain words; `None` when it says nothing.
const fn kind_words(kind: ModelErrorKind) -> Option<&'static str> {
    Some(match kind {
        ModelErrorKind::Transport => "connection failed",
        ModelErrorKind::Timeout => "timed out",
        ModelErrorKind::RateLimited => "rate limited",
        ModelErrorKind::Auth => "authentication failed",
        ModelErrorKind::PermissionDenied => "permission denied",
        ModelErrorKind::InvalidRequest => "invalid request",
        ModelErrorKind::ModelNotFound => "model not found",
        ModelErrorKind::ContextLength => "context too long",
        ModelErrorKind::Quota => "quota exhausted",
        ModelErrorKind::Overload => "provider overloaded",
        ModelErrorKind::Unsupported => "unsupported request",
        ModelErrorKind::UnexpectedEof => "response cut off",
        ModelErrorKind::InvalidResponse => "invalid response",
        ModelErrorKind::InvalidToolInput => "invalid tool input",
        ModelErrorKind::ContentFilter => "blocked by the content filter",
        ModelErrorKind::Replay => "history replay failed",
        ModelErrorKind::NativeContext => "native context failed",
        ModelErrorKind::Provider => "provider error",
        ModelErrorKind::Abort => "aborted",
        ModelErrorKind::Unknown => return None,
    })
}

#[cfg(test)]
mod tests {
    use cookie_agent_protocol::{
        EventOrigin, ModelErrorKind, ModelErrorStage, ModelErrorSummary, Open, RunOutcome,
        SafeErrorMessage, SessionStatus,
    };

    use super::{RunEnding, ending, kind_words};

    #[test]
    fn latest_run_end_matches_a_scan_from_creation() {
        let fixtures =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/history/8");
        for scenario in ["delegation", "acp"] {
            for entry in std::fs::read_dir(fixtures.join(scenario)).unwrap() {
                let root = entry.unwrap();
                let Ok(id) = root.file_name().to_string_lossy().parse() else {
                    continue;
                };
                let log =
                    crate::events::EventLog::open_read_only(root.path().join("events.jsonl"), id)
                        .unwrap();
                let events = log.event_snapshot();
                let started = log.state().latest_run_started().unwrap().seq;
                assert_eq!(
                    log.history_for_run(None).next().unwrap().unwrap().seq,
                    started
                );
                let runs = events
                    .iter()
                    .filter(|e| matches!(e.payload, super::Event::RunStarted { .. }))
                    .map(|e| e.run_id);
                for run in runs.chain([None]) {
                    let mut whole = super::RunScan::new(run);
                    for event in events.iter() {
                        whole.observe(event);
                    }
                    assert_eq!(super::run_end(&log, run).unwrap(), whole.finish());
                }
            }
        }
    }

    fn message(text: &str) -> SafeErrorMessage {
        SafeErrorMessage::new(text).unwrap()
    }

    #[test]
    fn a_failed_run_gives_its_error_and_the_model_errors_kind() {
        let plain = ending(
            None,
            &Open::Known(RunOutcome::Failed {
                error: message("tool host went away"),
                model_error: None,
                resolved_model: None,
            }),
        )
        .expect("a failed run ends");
        assert_eq!(plain.status, SessionStatus::Failed);
        assert_eq!(plain.reason.as_deref(), Some("tool host went away"));

        let summary = ModelErrorSummary {
            response_body: None,
            kind: ModelErrorKind::RateLimited,
            message: message("provider returned 429 after 3 retries"),
            retryable: true,
            stage: ModelErrorStage::Unknown,
            http_status: Some(429),
            bytes_received: 0,
            vendor_code: None,
            request_id: None,
            retry_after_ms: None,
        };
        let model = ending(
            None,
            &Open::Known(RunOutcome::Failed {
                error: message("model failure: provider returned 429 after 3 retries"),
                model_error: Some(summary.clone()),
                resolved_model: None,
            }),
        )
        .expect("a failed run ends")
        .reason
        .expect("a failed run says why");
        assert!(
            model.contains("provider returned 429 after 3 retries"),
            "{model}"
        );
        assert!(
            model.contains(kind_words(ModelErrorKind::RateLimited).unwrap()),
            "{model}"
        );
        // What the provider itself said joins it, on one line.
        let said = ending(
            None,
            &Open::Known(RunOutcome::Failed {
                error: message("model failure: request failed"),
                model_error: Some(ModelErrorSummary {
                    response_body: Some(
                        cookie_agent_protocol::DiagnosticText::new(
                            r#"{"error":{"message":"prompt is too long:\n 210000 tokens"}}"#,
                        )
                        .unwrap(),
                    ),
                    kind: ModelErrorKind::ContextLength,
                    message: message("request failed"),
                    ..summary.clone()
                }),
                resolved_model: None,
            }),
        )
        .unwrap()
        .reason
        .unwrap();
        assert!(said.contains("request failed"), "{said}");
        assert!(said.contains("prompt is too long: 210000 tokens"), "{said}");
        // An unknown kind adds nothing.
        let unknown = ending(
            None,
            &Open::Known(RunOutcome::Failed {
                error: message("model failure: odd"),
                model_error: Some(ModelErrorSummary {
                    kind: ModelErrorKind::Unknown,
                    message: message("odd"),
                    ..summary
                }),
                resolved_model: None,
            }),
        )
        .unwrap()
        .reason
        .unwrap();
        assert!(
            unknown.ends_with("odd") && !unknown.contains('('),
            "{unknown}"
        );
    }

    #[test]
    fn a_stopped_run_gives_its_reason_or_only_its_status() {
        let stopped = ending(
            None,
            &Open::Known(RunOutcome::Cancelled {
                reason: Some(message("stopped by the user")),
            }),
        )
        .unwrap();
        assert_eq!(stopped.status, SessionStatus::Cancelled);
        assert_eq!(stopped.reason.as_deref(), Some("stopped by the user"));
        let bare = ending(None, &Open::Known(RunOutcome::Interrupted { reason: None })).unwrap();
        assert_eq!(bare.status, SessionStatus::Interrupted);
        assert_eq!(bare.reason, None);
        assert_eq!(bare.sentence().matches(':').count(), 0);
        assert!(ending(None, &Open::Known(RunOutcome::completed(None))).is_none());
    }

    #[test]
    fn a_restart_reads_as_one_whatever_reason_it_recorded() {
        let crash = Open::Known(RunOutcome::Interrupted {
            reason: Some(message(cookie_agent_protocol::RESTART_INTERRUPT_REASON)),
        });
        let shutdown = Open::Known(RunOutcome::Cancelled { reason: None });
        let origin = EventOrigin::new(cookie_agent_protocol::SHUTDOWN_CANCEL_ORIGIN).unwrap();
        let crashed = ending(None, &crash).unwrap();
        let shut = ending(Some(&origin), &shutdown).unwrap();
        assert_eq!(crashed.status, SessionStatus::Interrupted);
        assert_eq!(shut.status, SessionStatus::Cancelled);
        // Both say the same thing, which is not the raw recorded reason.
        assert_eq!(crashed.reason, shut.reason);
        assert_ne!(
            crashed.reason.as_deref(),
            Some(cookie_agent_protocol::RESTART_INTERRUPT_REASON)
        );
    }

    #[test]
    fn the_sentence_carries_the_reason_once() {
        let ending = RunEnding {
            status: SessionStatus::Failed,
            reason: Some("boom.".into()),
        };
        let sentence = ending.sentence();
        assert!(sentence.contains("boom"));
        assert!(!sentence.contains(".."), "{sentence}");
        assert!(RunEnding::bare(SessionStatus::Completed).is_none());
        assert!(RunEnding::bare(SessionStatus::Running).is_none());
        assert!(RunEnding::bare(SessionStatus::Cancelled).is_some());
    }
}

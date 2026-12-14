//! Test-only observation hooks installed on the engine's shared `Inner`.
//!
//! The whole module is `#![cfg(test)]`; it exists so the production `Inner`
//! carries a single `test_hooks` field instead of two dozen `#[cfg(test)]`
//! ones. Its submodules hold the `Engine` methods tests drive those hooks
//! and inspect state with, one per production module they reach into, so
//! the production files keep only the seams their code paths pass through.
#![cfg(test)]

mod admission;
mod cron_fire;
mod delegation;
mod engine;
mod messaging_mailbox;
mod messaging_producers;
mod model_loop;
mod sessions;
mod sessions_residency;

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU64, Ordering},
};

use std::sync::mpsc as std_mpsc;

use cookie_agent_protocol::RunId;
use tokio::sync::{mpsc, oneshot};

/// Consumes one injected failure from `remaining`, reporting whether one was
/// left. A compare-exchange loop rather than `fetch_update`, which Rust 1.99
/// deprecates in favour of a `try_update` the 1.88 MSRV lacks.
pub(crate) fn take_injected_failure(remaining: &AtomicU64) -> bool {
    let mut current = remaining.load(Ordering::Acquire);
    while current > 0 {
        match remaining.compare_exchange_weak(
            current,
            current - 1,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => return true,
            Err(actual) => current = actual,
        }
    }
    false
}

pub(crate) struct PromptSnapshotHook {
    pub(crate) reached: Mutex<Option<oneshot::Sender<()>>>,
    pub(crate) release: Arc<tokio::sync::Notify>,
}

pub(crate) struct PagingRaceHook {
    pub(crate) reached: Mutex<Option<oneshot::Sender<()>>>,
    pub(crate) release: Arc<tokio::sync::Notify>,
}

pub(crate) struct ReadOnlyReopenHook {
    pub(crate) reached: Mutex<Option<oneshot::Sender<()>>>,
    pub(crate) release: Mutex<std_mpsc::Receiver<()>>,
}

pub(crate) struct ApprovalEvaluationHook {
    pub(crate) reached: Mutex<Option<oneshot::Sender<()>>>,
    pub(crate) release: tokio::sync::Notify,
}

#[derive(Clone, Copy, Default, Eq, PartialEq)]
pub(crate) enum ModelRetrySleepMode {
    #[default]
    Real,
    Immediate,
    Blocked,
}

#[derive(Default)]
pub(crate) struct ModelRetrySleepHook {
    pub(crate) mode: Mutex<ModelRetrySleepMode>,
    pub(crate) delays: Mutex<Vec<std::time::Duration>>,
    pub(crate) reached: tokio::sync::Notify,
}

impl ModelRetrySleepHook {
    pub(crate) fn set_mode(&self, mode: ModelRetrySleepMode) {
        *self
            .mode
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = mode;
    }

    pub(crate) fn delays(&self) -> Vec<std::time::Duration> {
        self.delays
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub(crate) async fn wait_until_reached(&self, count: usize) {
        loop {
            let reached = self.reached.notified();
            if self.delays().len() >= count {
                return;
            }
            reached.await;
        }
    }

    pub(crate) async fn sleep(&self, delay: std::time::Duration) -> bool {
        let mode = *self
            .mode
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if mode == ModelRetrySleepMode::Real {
            return false;
        }
        self.delays
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(delay);
        self.reached.notify_waiters();
        match mode {
            ModelRetrySleepMode::Real => false,
            ModelRetrySleepMode::Immediate => true,
            ModelRetrySleepMode::Blocked => std::future::pending().await,
        }
    }
}

pub(crate) struct AdmissionConfirmationHook {
    pub(crate) reached: mpsc::UnboundedSender<()>,
    pub(crate) release: Arc<tokio::sync::Barrier>,
}

pub(crate) struct ResumeAdmissionHook {
    pub(crate) reached: Mutex<Option<oneshot::Sender<()>>>,
    pub(crate) release: Arc<tokio::sync::Notify>,
}

pub(crate) struct AdmissionBlockingHook {
    pub(crate) reached: std_mpsc::Sender<()>,
    pub(crate) release: std_mpsc::Receiver<()>,
}

#[derive(Clone)]
pub(crate) struct AbandonedSweepHook {
    pub(crate) reached: mpsc::UnboundedSender<()>,
    pub(crate) captured: mpsc::UnboundedSender<Vec<RunId>>,
    pub(crate) release: Arc<tokio::sync::Notify>,
}

#[derive(Default)]
pub(crate) struct TestHooks {
    pub(crate) prompt_snapshot_hook: Mutex<Option<Arc<PromptSnapshotHook>>>,
    pub(crate) prompt_before_claim_hook: Mutex<Option<Arc<PromptSnapshotHook>>>,
    pub(crate) submit_before_steer_hook: Mutex<Option<Arc<PromptSnapshotHook>>>,
    /// Holds a run's setup right after its input is recorded.
    pub(crate) run_admitted_hook: Mutex<Option<Arc<PromptSnapshotHook>>>,
    /// Holds a delegation between its child's run going live and the
    /// delegation recording the run's id.
    pub(crate) delegate_run_unrecorded_hook: Mutex<Option<Arc<PromptSnapshotHook>>>,
    /// Holds a delegated child's run start right after its `RunStarted`
    /// is appended, before the rest of its setup.
    pub(crate) delegate_child_run_started_hook: Mutex<Option<Arc<PromptSnapshotHook>>>,
    pub(crate) janitor_before_barrier_hook: Mutex<Option<Arc<PagingRaceHook>>>,
    pub(crate) compaction_execution_hook: Mutex<Option<Arc<PagingRaceHook>>>,
    pub(crate) read_only_reopen_hook: Mutex<Option<ReadOnlyReopenHook>>,
    pub(crate) approval_evaluation_hook: Mutex<Option<Arc<ApprovalEvaluationHook>>>,
    pub(crate) model_retry_sleep_hook: ModelRetrySleepHook,
    pub(crate) pending_approval_ready: tokio::sync::Notify,
    pub(crate) admission_confirmation_hook: Mutex<Option<Arc<AdmissionConfirmationHook>>>,
    pub(crate) resume_admission_hook: Mutex<Option<Arc<ResumeAdmissionHook>>>,
    pub(crate) resume_attachment_hook: Mutex<Option<Arc<ResumeAdmissionHook>>>,
    pub(crate) skill_fork_reservation_hook: Mutex<Option<Arc<PagingRaceHook>>>,
    pub(crate) producer_wake_hook: Mutex<Option<Arc<PagingRaceHook>>>,
    pub(crate) delegation_reservation_hook: Mutex<Option<Arc<PagingRaceHook>>>,
    /// Holds a cron fire between its delivery and the write that records it
    /// delivered.
    pub(crate) cron_settle_hook: Mutex<Option<Arc<PagingRaceHook>>>,
    /// Holds the next ACP compaction after its checks, before it starts the
    /// agent's `compact` run.
    pub(crate) acp_compaction_start_hook: Mutex<Option<Arc<PagingRaceHook>>>,
    /// Holds the next attempt to deliver a subagent report of a run other
    /// than those listed, before it reads the child.
    pub(crate) subagent_report_hook: Mutex<Option<(Vec<RunId>, Arc<PagingRaceHook>)>>,
    /// Holds an eviction between paging its sessions out and closing their
    /// ACP sessions.
    pub(crate) acp_eviction_close_hook: Mutex<Option<Arc<PagingRaceHook>>>,
    /// Signalled when opening an ACP session waits for one to close.
    pub(crate) acp_close_waits: tokio::sync::Notify,
    pub(crate) resume_rollback_hook: Mutex<Option<Arc<ResumeAdmissionHook>>>,
    pub(crate) admission_blocking_hook: Mutex<Option<AdmissionBlockingHook>>,
    pub(crate) abandoned_sweep_hook: Mutex<Option<AbandonedSweepHook>>,
    pub(crate) plugin_diagnostic_append_block: Mutex<Option<Arc<tokio::sync::Notify>>>,
    pub(crate) publication_failure: AtomicBool,
    pub(crate) delegate_start_failures: AtomicU64,
    pub(crate) delegate_start_failure_observed: tokio::sync::Notify,
    /// Counts retries of background delegate completions.
    pub(crate) background_completion_retries: AtomicU64,
    pub(crate) delegate_terminal_append_failures: AtomicU64,
    pub(crate) run_setup_append_failures: AtomicU64,
    pub(crate) resume_monitor_failures: AtomicU64,
    pub(crate) adoption_reconcile_failures: AtomicU64,
    /// Counts `reconcile_producers_direct` passes.
    pub(crate) producer_reconciles: AtomicU64,
    /// Counts the checks the waits on a subagent (a foreground delegation's,
    /// `read_subagent_result`'s) make of the child.
    pub(crate) subagent_wait_checks: AtomicU64,
    /// Holds the runner of an ACP agent's own subagent as it reaches the
    /// first tool call the agent reports in it, as a slow write before it
    /// would.
    pub(crate) acp_subagent_tool_call_hold: Mutex<Option<Arc<PagingRaceHook>>>,
    /// Counts the ACP runners' wakes to steer, whether or not there was
    /// input to steer.
    pub(crate) acp_steer_wakes: AtomicU64,
    /// The sessions bridge calls were given to, in order.
    pub(crate) bridge_attributions: Mutex<Vec<cookie_agent_protocol::SessionId>>,
    /// What each approval review read of its session's log, in order: from
    /// which sequence, and how many records.
    pub(crate) reviewer_reads: Mutex<Vec<(u64, usize)>>,
}

impl TestHooks {
    /// Records that a bridge call goes to `session`.
    pub(crate) fn bridge_attributed(&self, session: cookie_agent_protocol::SessionId) {
        self.bridge_attributions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(session);
    }

    /// The sessions bridge calls went to so far.
    pub(crate) fn bridge_attributions(&self) -> Vec<cookie_agent_protocol::SessionId> {
        self.bridge_attributions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Holds the next ACP subagent runner to reach a tool call report:
    /// `reached` fires there, and it goes on once `release` is notified.
    pub(crate) fn hold_acp_subagent_tool_call(
        &self,
    ) -> (oneshot::Receiver<()>, Arc<tokio::sync::Notify>) {
        let (reached, receiver) = oneshot::channel();
        let release = Arc::new(tokio::sync::Notify::new());
        *self
            .acp_subagent_tool_call_hold
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Arc::new(PagingRaceHook {
            reached: Mutex::new(Some(reached)),
            release: Arc::clone(&release),
        }));
        (receiver, release)
    }

    /// Waits at the hold [`Self::hold_acp_subagent_tool_call`] installed,
    /// once.
    pub(crate) async fn acp_subagent_tool_call_held(&self) {
        let hook = self
            .acp_subagent_tool_call_hold
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some(hook) = hook {
            if let Some(reached) = hook
                .reached
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take()
            {
                let _ = reached.send(());
            }
            hook.release.notified().await;
        }
    }
}

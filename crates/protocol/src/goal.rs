use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::GoalId;

/// A value this build does not know reads as `cancelled`: a cancelled goal,
/// which allows no lifecycle change.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
#[schemars(extend("x-open" = true))]
pub enum GoalStatus {
    Active,
    Paused,
    Blocked,
    Completed,
    #[serde(other)]
    Cancelled,
}

/// User-only transitions; completion and blocking use `GoalUpdateStatus`.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GoalLifecycleAction {
    Pause,
    Resume,
    Cancel,
}

/// An unknown reader value is unmet and cannot count toward completion.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
#[schemars(extend("x-open" = true))]
pub enum GoalRequirementStatus {
    Pending,
    InProgress,
    Completed,
    #[serde(other)]
    #[schemars(skip)]
    Unknown,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct GoalItem {
    /// A condition that must hold for the goal to be achieved.
    #[schemars(regex(pattern = r"\S"))]
    pub description: String,
    /// Pending: not being worked on yet. In progress: being worked on or verified. Completed: verified to hold.
    pub status: GoalRequirementStatus,
}

/// Root-session projection, rebuilt from goal events independently of compaction.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct GoalState {
    pub goal_id: GoalId,
    pub objective: String,
    pub status: GoalStatus,
    pub requirements: Vec<GoalItem>,
    pub revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub started_at: jiff::Timestamp,
    pub updated_at: jiff::Timestamp,
}

impl GoalState {
    /// Fold a durable lifecycle event and its optional replacement as one change.
    /// Older history can complete from paused and does not carry evidence;
    /// command handlers enforce the stricter contract for new updates.
    pub fn apply_lifecycle(
        &mut self,
        status: GoalStatus,
        requirements: Option<Vec<GoalItem>>,
        reason: Option<String>,
        revision: u64,
        at: jiff::Timestamp,
    ) -> bool {
        if revision <= self.revision
            || reason
                .as_ref()
                .is_some_and(|reason| reason.trim().is_empty())
            || requirements.as_ref().is_some_and(|items| {
                self.status != GoalStatus::Active
                    || !matches!(status, GoalStatus::Completed | GoalStatus::Blocked)
                    || items.is_empty()
                    || items.iter().any(|item| item.description.trim().is_empty())
            })
        {
            return false;
        }
        let valid = match (self.status, status) {
            (GoalStatus::Active, GoalStatus::Paused | GoalStatus::Cancelled)
            | (
                GoalStatus::Paused | GoalStatus::Blocked,
                GoalStatus::Active | GoalStatus::Cancelled,
            ) => true,
            (GoalStatus::Active, GoalStatus::Blocked) => reason.is_some(),
            (GoalStatus::Active | GoalStatus::Paused, GoalStatus::Completed) => {
                let items = requirements.as_deref().unwrap_or(&self.requirements);
                !items.is_empty()
                    && items
                        .iter()
                        .all(|item| item.status == GoalRequirementStatus::Completed)
            }
            _ => false,
        };
        if !valid {
            return false;
        }
        if let Some(requirements) = requirements {
            self.requirements = requirements;
        }
        self.reason = reason;
        self.status = status;
        self.revision = revision;
        self.updated_at = at;
        true
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct GoalGetParams {}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct GoalGetResult {
    #[serde(deserialize_with = "crate::deserialize_required_option")]
    #[schemars(with = "crate::NullableSchema<GoalState>", required)]
    pub goal: Option<GoalState>,
}

/// Explicit lifecycle transitions requested by the working agent.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GoalUpdateStatus {
    Completed,
    Blocked,
}

/// `goal_update` revises the active root goal. An explicit status change and
/// its reason can be committed together with a full requirements replacement.
#[derive(Clone, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct GoalUpdateParams {
    /// The full replacement list in display order. Include unchanged requirements. Omit to keep the current list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1))]
    pub requirements: Option<Vec<GoalItem>>,
    /// Completed: the objective and every requirement are verified. Blocked: no meaningful work can continue without outside intervention. Omit for a progress update.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<GoalUpdateStatus>,
    /// Required with status; omit otherwise. For completed, give the evidence. For blocked, say what is missing and what would unblock the work.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(regex(pattern = r"\S"))]
    pub reason: Option<String>,
}

/// `goal_create` starts a goal on the agent's own initiative when the root
/// session has no active, paused or blocked goal.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct GoalSetParams {
    /// The requested outcome, including constraints and success criteria. You cannot edit it after creation.
    #[schemars(regex(pattern = r"\S"))]
    pub objective: String,
    /// The initial requirements. Omit to establish them later with goal_update.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1))]
    pub requirements: Option<Vec<GoalItem>>,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct GoalUpdateResult {
    pub goal: GoalState,
}

/// Whether a reminder introduces the objective or continues previously consumed work.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GoalReminderKind {
    Started,
    Continuation,
}

/// Pending reminder metadata, NOT a durable send idempotency key.
/// Coalescing uses the goal ID and revision, independently of the presentation kind.
/// After consumption another continuation at the same revision uses a fresh send.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, JsonSchema, PartialEq, Serialize)]
pub struct GoalReminderIdentity {
    pub goal_id: GoalId,
    pub revision: u64,
    pub kind: GoalReminderKind,
}

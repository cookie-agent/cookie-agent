//! Cron jobs (`docs/site/specs/cron.md`): prompts the daemon fires on a
//! schedule, into an existing session or into a new session per fire.
//! Client protocol 1.15.0.
//!
//! The schedule, the target, and the actor are closed by design: a new kind
//! of schedule or target is a new kind of job, which an older client could
//! neither show nor edit. What a fire did and why a job is disabled are
//! open: an older client shows a value it does not know as such.

use std::{borrow::Cow, fmt};

use jiff::Timestamp;
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::{
    AgentId, CronJobId, Open, PermissionMode, PermissionRule, ProducerDeliveryMode, ProjectId,
    ProjectRuntime, RunId, SessionId, SessionStatus,
    agent::{AgentPresetNameSchema, deserialize_optional_preset},
};

pub const CRON_LIST_METHOD: &str = "cron.list";
pub const CRON_CREATE_METHOD: &str = "cron.create";
pub const CRON_UPDATE_METHOD: &str = "cron.update";
pub const CRON_DELETE_METHOD: &str = "cron.delete";
pub const CRON_RUN_METHOD: &str = "cron.run";
pub const CRON_CHANGED_METHOD: &str = "cron.changed";

/// The most bytes a job's prompt may have.
pub const CRON_PROMPT_MAX_BYTES: usize = 32 * 1024;
/// The most characters a new-session job's `thread_key` format may have
/// (client protocol 1.95.0).
pub const CRON_THREAD_KEY_MAX_CHARS: usize = 64;
/// The most characters a thread key may have once formatted.
pub const THREAD_KEY_MAX_CHARS: usize = 200;
/// The most bytes a `thread_prompt` may have.
pub const THREAD_PROMPT_MAX_BYTES: usize = 32 * 1024;

const fn attach_global() -> bool {
    true
}

const fn firing_default() -> bool {
    true
}

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn attaches_global(global: &bool) -> bool {
    *global
}

/// Reads a member that is present as `Some`, so that `Option<Option<T>>`
/// tells an absent member (`None`) from `null` (`Some(None)`).
fn deserialize_present<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

/// When a job fires. The daemon stores and returns `cron` and `at`; `in`
/// is accepted on create and update only and becomes `at` at once.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
#[schemars(transform = crate::event::open_object_schema)]
pub enum CronSchedule {
    /// A five-field cron expression (minute, hour, day of month, month, day
    /// of week) in the daemon host's local time; day of month and day of
    /// week combine with OR when both are restricted, as in Vixie cron.
    Cron(String),
    /// Once, this long from now: a whole number with `s`, `m`, `h`, or `d`,
    /// from `1s` to `365d`.
    In(String),
    /// Once, at this time.
    At(Timestamp),
}

/// How many fires a cron schedule delivers before the job finishes: a whole
/// number from 1, or `"unlimited"`. Commands also take a whole number of 0
/// or less for `"unlimited"`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CronMaxRuns {
    Count(u32),
    Unlimited,
}

impl CronMaxRuns {
    const UNLIMITED: &'static str = "unlimited";

    /// The limit `count` names: 0 or less is no limit; `None` past
    /// `u32::MAX`.
    #[must_use]
    pub fn from_count(count: i64) -> Option<Self> {
        if count <= 0 {
            return Some(Self::Unlimited);
        }
        u32::try_from(count).ok().map(Self::Count)
    }

    /// The limit as a whole number, 0 for no limit, as `from_count` reads
    /// it.
    #[must_use]
    pub fn count(self) -> i64 {
        match self {
            Self::Count(count) => i64::from(count),
            Self::Unlimited => 0,
        }
    }

    /// Whether `runs` fires reach this limit.
    #[must_use]
    pub fn reached(self, runs: u64) -> bool {
        match self {
            Self::Count(count) => runs >= u64::from(count),
            Self::Unlimited => false,
        }
    }
}

impl Default for CronMaxRuns {
    fn default() -> Self {
        Self::Count(1)
    }
}

impl fmt::Display for CronMaxRuns {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Count(count) => count.fmt(formatter),
            Self::Unlimited => formatter.write_str(Self::UNLIMITED),
        }
    }
}

impl Serialize for CronMaxRuns {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Count(count) => serializer.serialize_u32(*count),
            Self::Unlimited => serializer.serialize_str(Self::UNLIMITED),
        }
    }
}

impl<'de> Deserialize<'de> for CronMaxRuns {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Wire {
            Count(i64),
            Text(String),
        }
        match Wire::deserialize(deserializer)? {
            Wire::Count(count) => Self::from_count(count)
                .ok_or_else(|| serde::de::Error::custom("max_runs must be at most 4294967295")),
            Wire::Text(text) if text == Self::UNLIMITED => Ok(Self::Unlimited),
            Wire::Text(_) => Err(serde::de::Error::custom(
                "max_runs must be a whole number (0 or less for no limit) or \"unlimited\"",
            )),
        }
    }
}

impl JsonSchema for CronMaxRuns {
    fn inline_schema() -> bool {
        true
    }

    fn schema_name() -> Cow<'static, str> {
        Cow::Borrowed("CronMaxRuns")
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "oneOf": [
                {"type": "integer", "minimum": 1, "maximum": 4_294_967_295_u64},
                {"type": "string", "const": "unlimited"}
            ]
        })
    }
}

/// `max_runs` as commands take it: [`CronMaxRuns`], or a whole number of 0
/// or less for `"unlimited"` (client protocol 1.42.0).
pub struct CronMaxRunsInput;

impl JsonSchema for CronMaxRunsInput {
    fn inline_schema() -> bool {
        true
    }

    fn schema_name() -> Cow<'static, str> {
        Cow::Borrowed("CronMaxRunsInput")
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "oneOf": [
                {"type": "integer", "maximum": 4_294_967_295_u64},
                {"type": "string", "const": "unlimited"}
            ]
        })
    }
}

/// Where each fire goes.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
#[schemars(transform = crate::event::open_object_schema)]
// A target is built once per job and per fire; boxing the template would
// only move it.
#[allow(clippy::large_enum_variant)]
pub enum CronTarget {
    /// A root session.
    Root(SessionId),
    /// A delegated session.
    Subagent(SessionId),
    /// A new root session per fire, from this template.
    New(CronTemplate),
}

impl CronTarget {
    /// The target kind, which is the resource of the `cron` permission.
    #[must_use]
    pub const fn kind(&self) -> TargetKind {
        match self {
            Self::Root(_) => TargetKind::Root,
            Self::Subagent(_) => TargetKind::Subagent,
            Self::New(_) => TargetKind::New,
        }
    }

    /// The session an in-session job fires into.
    #[must_use]
    pub const fn session(&self) -> Option<SessionId> {
        match self {
            Self::Root(session) | Self::Subagent(session) => Some(*session),
            Self::New(_) => None,
        }
    }
}

/// A cron job's or a webhook's target kind, the resource of the `cron` and
/// `webhook` permissions: a root session, a subagent's session, or a new
/// root session per fire or event.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetKind {
    Root,
    Subagent,
    New,
}

impl TargetKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Root => "root",
            Self::Subagent => "subagent",
            Self::New => "new",
        }
    }
}

impl fmt::Display for TargetKind {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// The model choice of a new-session job's or webhook's sessions: a model and
/// an effort, both optional, resolved at every fire (client protocol 5.0.0;
/// `docs/site/specs/delegate-model-effort.md` section 8).
#[derive(Clone, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct JobModel {
    /// A model key (`openai/gpt-6.2-sol`), `default_model`, `small_model`,
    /// or `utility_model`, or for an ACP agent one of its own model values;
    /// the agent's own models when omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// How much the sessions think, 0 (the model's least thinking) to 100
    /// (its most), laid over each model's own levels; each model's default
    /// level when omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 0, max = 100))]
    pub effort: Option<i64>,
}

/// What a new-session job's sessions start with. `runtimes`, `global`, and
/// `cwd` have the shape of `session.create`'s members of the same names.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct CronTemplate {
    /// The agent each run session starts with; it must be able to run as a
    /// root (`primary` or `all`).
    pub agent: AgentId,
    #[serde(
        default,
        deserialize_with = "deserialize_optional_preset",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "Option<AgentPresetNameSchema>")]
    pub preset: Option<String>,
    /// The model choice of each run session, written by the user and by
    /// agents alike (`docs/site/specs/delegate-model-effort.md` section
    /// 8.4); the agent's own model chain when omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<JobModel>,
    /// Rules added to each run session as its permission overlay.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(length(max = 256))]
    pub permission_rules: Vec<PermissionRule>,
    /// The runtimes a run session attaches besides `global`, in order, as
    /// `session.create`'s `runtimes` names them; as `session.create`
    /// without `runtimes` when omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(max = 256))]
    pub runtimes: Option<Vec<ProjectRuntime>>,
    /// Whether a run session attaches the global runtime; `true` when
    /// omitted.
    #[serde(default = "attach_global", skip_serializing_if = "attaches_global")]
    pub global: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1, max = 4096))]
    pub cwd: Option<String>,
    /// The project the run sessions belong to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<ProjectId>,
    /// For an ACP agent, the runtime its runs run it on, attached when
    /// `runtimes` does not name it (client protocol 1.70.0); the first
    /// attached runtime that offers it when omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acp_runtime: Option<crate::RuntimeId>,
    /// A thread key (client protocol 1.95.0; `docs/site/specs/webhooks.md`
    /// section 8): a time format, as `strftime` takes it, applied to each
    /// fire's scheduled time in the host's local time. Fires with the same
    /// key go into one session, which the first of them creates; a format
    /// without `%` is one session for every fire. Each fire creates a
    /// session when omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1, max = 256))]
    pub thread_key: Option<String>,
    /// Instructions each session the job creates gets once, as a plain user
    /// message before its first fire, and again before the first fire after
    /// each compaction of that session (client protocol 1.95.0).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1, max = 32768))]
    pub thread_prompt: Option<String>,
    /// What the sessions it creates are called (client protocol 1.97.0;
    /// `docs/site/specs/webhooks-view.md` section 6): plain text, given when
    /// the job is made, in place of its title in their titles, which the
    /// thread key or the time still follows. Its title when omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1, max = crate::TITLE_MAX_CHARS))]
    pub title: Option<String>,
    /// Whether each session it creates is left untitled for the automatic
    /// title to name after its first turn, as a session the user starts is
    /// (client protocol 1.97.0); `title` then goes unused. Off when
    /// `[session_title] generate_on_first_turn` is.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub title_auto: bool,
}

impl CronTemplate {
    /// A template that runs `agent` with every other member at its default.
    #[must_use]
    pub fn for_agent(agent: AgentId) -> Self {
        Self {
            agent,
            preset: None,
            model: None,
            permission_rules: Vec::new(),
            runtimes: None,
            global: true,
            cwd: None,
            project: None,
            acp_runtime: None,
            thread_key: None,
            thread_prompt: None,
            title: None,
            title_auto: false,
        }
    }
}

/// One thread of a new-session job: the session its key's fires go into
/// (client protocol 1.95.0).
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct CronThread {
    pub key: String,
    pub session_id: SessionId,
    /// When a fire last went into it.
    pub last_used: Timestamp,
}

/// Who created or changed a job: you, through a client, or an agent from a
/// session.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
#[schemars(transform = crate::event::open_object_schema)]
pub enum CronActor {
    User,
    Agent(CronAgentActor),
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct CronAgentActor {
    pub agent: AgentId,
    pub session: SessionId,
}

/// Why a job is disabled.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CronDisabledReason {
    /// It ran `max_runs` times, or its one-shot time passed.
    Finished,
    /// It failed this many times in a row.
    Failed { failures: u32 },
    /// You or an agent disabled it.
    Disabled { by: CronActor },
}

crate::open_enum!(tagged CronDisabledReason, tag = "kind", {
    Finished => "finished",
    Failed => "failed",
    Disabled => "disabled",
});

crate::open_enum! {
    /// Why a fire was skipped. A value this build does not know is still a
    /// skip.
    #[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, JsonSchema, PartialEq, Serialize)]
    #[serde(rename_all = "snake_case")]
    pub enum CronSkipReason {
        /// The job's previous fire into its session was still waiting.
        PreviousFireNotDelivered,
        /// The run session of the job's previous fire was still running.
        PreviousRunStillRunning,
        /// The daemon was not running at the fire time; `missed` counts the
        /// fires missed.
        DaemonWasDown,
        /// The daemon stopped after recording the fire and before
        /// delivering it.
        Interrupted,
        /// `[cron] enabled = false` held at the fire time.
        FiringDisabled,
        /// The daemon was waiting to restart (client protocol 1.19.0).
        DaemonRestarting,
        /// The target session's automatic runs were held (client protocol
        /// 1.34.0; `docs/site/specs/held-sessions.md`).
        SessionHeld,
    }
}

/// What a fire did.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CronFireOutcome {
    /// Recorded and being delivered.
    Pending,
    /// The prompt was accepted by its session, or its new session was
    /// created.
    Delivered,
    Skipped {
        reason: CronSkipReason,
    },
    /// The fire could not start, or the run it started failed.
    Failed {
        error: String,
    },
}

crate::open_enum!(tagged CronFireOutcome, tag = "kind", {
    Pending => "pending",
    Delivered => "delivered",
    Skipped => "skipped",
    Failed => "failed",
});

/// How the run a fire started, or steered into, ended.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct CronRunEnd {
    pub status: SessionStatus,
    pub at: Timestamp,
}

/// One entry of a job's history.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct CronFire {
    /// The schedule's time; absent for a run now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scheduled_at: Option<Timestamp>,
    /// When the daemon fired, or recorded the skip.
    pub fired_at: Timestamp,
    /// A run now (`cron.run` or `cron_run`), which counts toward neither
    /// `max_runs` nor the failure count.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub run_now: bool,
    pub outcome: Open<CronFireOutcome>,
    /// For a fire skipped because the daemon was down, how many fires were
    /// missed, from `scheduled_at` on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub missed: Option<u64>,
    /// The session the fire went to: the new session for a new-session job,
    /// the child session for an agent's run now of one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
    /// The run the prompt started or joined, once it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<RunId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_end: Option<CronRunEnd>,
    /// The thread key of a fire of a job with a thread key (client protocol
    /// 1.95.0).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_key: Option<String>,
}

/// One job with its state and history.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct CronJob {
    pub id: CronJobId,
    /// A display label; titles of up to [`crate::TITLE_MAX_CHARS`]
    /// characters are written, and longer stored ones still read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub prompt: String,
    pub schedule: CronSchedule,
    /// Meaningful for a cron schedule; a one-shot fires once.
    pub max_runs: CronMaxRuns,
    pub target: CronTarget,
    /// For an in-session job, and a new-session job with a thread key,
    /// whose fires into an existing thread use it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<ProducerDeliveryMode>,
    /// For a new-session job: the run sessions' permission mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<PermissionMode>,
    /// The job's own `[cron] max_consecutive_failures`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_consecutive_failures: Option<u32>,
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disabled_reason: Option<Open<CronDisabledReason>>,
    pub created_by: CronActor,
    pub created_at: Timestamp,
    /// The next due time; absent for a disabled or finished job.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_fire: Option<Timestamp>,
    /// Scheduled fires delivered, counted against `max_runs`.
    #[serde(default)]
    pub runs: u64,
    #[serde(default)]
    pub consecutive_failures: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_fire: Option<Timestamp>,
    /// The latest fires, oldest first, as many as `[cron] history` keeps.
    #[serde(default)]
    pub history: Vec<CronFire>,
    /// A new-session job's threads, the most recently used last (client
    /// protocol 1.95.0).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub threads: Vec<CronThread>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CronsListParams {}

/// Every job, in creation order.
#[derive(Clone, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct CronsListResult {
    pub jobs: Vec<CronJob>,
    /// Whether the daemon fires jobs: `[cron] enabled`.
    #[serde(default = "firing_default")]
    pub firing: bool,
}

/// Create a job.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CronCreateParams {
    /// At most [`crate::TITLE_MAX_CHARS`] characters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1, max = crate::TITLE_MAX_CHARS))]
    pub title: Option<String>,
    #[schemars(length(min = 1, max = 32768))]
    pub prompt: String,
    pub schedule: CronSchedule,
    /// Cron schedules only; 1 when omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<CronMaxRunsInput>")]
    pub max_runs: Option<CronMaxRuns>,
    pub target: CronTarget,
    /// In-session jobs and new-session jobs with a thread key; `queue` when
    /// omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<ProducerDeliveryMode>,
    /// New-session jobs only; `auto_approve_n` when omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<PermissionMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub max_consecutive_failures: Option<u32>,
    /// `true` when omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

/// Change a job. Only the members present change; `null` clears an
/// optional one. A new schedule or enabling the job computes its next fire
/// from now; enabling it also resets its failure count.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CronUpdateParams {
    pub cron: CronJobId,
    /// At most [`crate::TITLE_MAX_CHARS`] characters.
    #[serde(
        default,
        deserialize_with = "deserialize_present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(length(min = 1, max = crate::TITLE_MAX_CHARS))]
    pub title: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule: Option<CronSchedule>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<CronMaxRunsInput>")]
    pub max_runs: Option<CronMaxRuns>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<CronTarget>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<ProducerDeliveryMode>,
    #[serde(
        default,
        deserialize_with = "deserialize_present",
        skip_serializing_if = "Option::is_none"
    )]
    pub permission_mode: Option<Option<PermissionMode>>,
    #[serde(
        default,
        deserialize_with = "deserialize_present",
        skip_serializing_if = "Option::is_none"
    )]
    pub max_consecutive_failures: Option<Option<u32>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

impl CronUpdateParams {
    /// An update of `id` that changes nothing yet.
    #[must_use]
    pub const fn new(id: CronJobId) -> Self {
        Self {
            cron: id,
            title: None,
            prompt: None,
            schedule: None,
            max_runs: None,
            target: None,
            mode: None,
            permission_mode: None,
            max_consecutive_failures: None,
            enabled: None,
        }
    }
}

/// The job after a create or an update.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct CronJobResult {
    pub job: CronJob,
}

/// Delete a job. Its run sessions stay.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CronDeleteParams {
    pub cron: CronJobId,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct CronDeleteResult {}

/// Fire a job now, as a scheduled fire would. It is recorded as a run now,
/// counts toward neither `max_runs` nor the failure count, and moves
/// nothing else.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CronRunParams {
    pub cron: CronJobId,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct CronRunResult {
    pub job: CronJob,
    /// The session the fire went to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<SessionId>,
}

/// A job was created, changed, fired, or deleted; refetch `cron.list`.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct CronsChangedNotification {}

/// The job a new-session job's run session was started by
/// (`SessionMeta::cron`).
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct SessionCron {
    pub job_id: CronJobId,
    pub fired_at: Timestamp,
    /// The thread the session is, for a job with a thread key (client
    /// protocol 1.95.0).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_key: Option<String>,
}

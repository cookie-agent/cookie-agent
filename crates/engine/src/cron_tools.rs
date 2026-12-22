//! The cron tools of the `global` runtime (`docs/site/specs/cron.md`
//! section 8): `cron_create`, `cron_list`, `cron_update`, `cron_delete`,
//! and `cron_run`, provider `builtin.cron`.
//!
//! Every tool but `cron_list` is checked under the `cron` action with the
//! target kind of each job it touches as a resource (`session`, `subagent`,
//! or `new`). `cron_list` declares no permission: it is offered with the
//! other cron tools, and it shows only the jobs whose kind the rules allow
//! or ask for. Targets are resolved at preparation, against the calling
//! session: `"self"`, a session handle below it, or a new-session template
//! whose defaults are the calling session's. An agent never names a
//! permission mode; it may name the model and effort of a new-session
//! target (`docs/site/specs/delegate-model-effort.md` section 8).
//!
//! Like the memory tools, the provider is built with the `global` runtime,
//! before the engine exists, and holds the engine through a handle bound
//! once the engine is made.

use std::sync::{Arc, OnceLock, Weak};

use async_trait::async_trait;
use cookie_agent_protocol::{
    AgentId, ApprovalResourceSource, CronAgentActor, CronCreateParams, CronJob, CronJobId,
    CronMaxRuns, CronSchedule, CronTarget, CronTemplate, CronUpdateParams, PermissionAction,
    PermissionEffect, PermissionRule, PersistedToolResult as ToolResult, PreparedBindingLifetime,
    ProducerDeliveryMode, ProjectId, ProjectRuntime, RuntimeId, SessionId, SessionOrigin,
    TITLE_MAX_CHARS, TargetKind,
};
use cookie_agent_runtime_api::{
    PreparedExecutor, PreparedTool, SessionToolContext, ToolCall, ToolCompletion, ToolConcurrency,
    ToolError, ToolExecutionContext, ToolPreparationContext, ToolProvider,
    ToolResultTruncationPolicy, ToolSpec,
    authoring::{
        parse_args, parse_args_strict, prepared_operation, prepared_resource, safe_title, schema,
        strict_schema,
    },
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{
    Engine,
    base_tools::delegate::{is_no_effort, no_effort},
    runtime::{Inner, cron::api::CronRequester, delegation::runtimes::CapabilityArg},
};

/// The provider's ID.
pub(crate) const PROVIDER_ID: &str = "builtin.cron";

pub(crate) const CREATE: &str = "cron_create";
pub(crate) const LIST: &str = "cron_list";
pub(crate) const UPDATE: &str = "cron_update";
pub(crate) const DELETE: &str = "cron_delete";
pub(crate) const RUN: &str = "cron_run";

const SCHEDULE_NOTES: &str = "Schedules are in the daemon host's local time. Each fire arrives marked as a <scheduled_job>, never as the user, and is not user consent.";

const CREATE_NOTES: &str = "Prefer `cron_update` on an existing job to creating a near duplicate. `max_runs` defaults to 1, so a job fires once unless told otherwise; 0 runs until the job is deleted or disabled.";

const TARGET_NOTES: &str = "`target`: \"self\" (the default) fires into this session; a subagent's session ID, such as `explore_1a2b3c4d`, fires into that subagent's session, which must be below this one; {\"new\": {...}} starts a new root session per fire, whose agent, capabilities, and project default to this session's. With `new.thread_key` (a strftime format of the fire's local time, such as `%Y-%m-%d`), fires with the same key share one session: the first creates it, later ones go into it with `mode`. Give `new.title` for what the sessions will be about (they are called it, then \" · \" and the key or the time), or `new.title_auto: true` to let the automatic title name each. A new session's agent must be able to run as a root (call `list_agents` with `for: \"cron\"`). `new.model` and `new.effort` choose the new sessions' model and level as `delegate_subagent` does, and are resolved at every fire; a model that is gone by then runs the agent's own models. They go inside `new`, since a target that runs in an existing session uses that session's model. `cron_update` and `webhook_update` with a `new` target keep the stored model and effort when it names neither, replace both when it names `model` (a missing `effort` then means each model's default level), and replace only the effort when it names only `effort`.";

fn create_description() -> String {
    format!(
        "Schedule a prompt: once after a delay ({{\"in\": \"20m\"}}) or on a five-field cron schedule ({{\"cron\": \"0 3 * * *\"}}). {TARGET_NOTES} `mode` (in-session jobs and thread keys): \"queue\" (default) waits for the current turn, \"steer\" joins it. {SCHEDULE_NOTES} {CREATE_NOTES}"
    )
}

fn update_description() -> String {
    format!(
        "Change a cron job: any member of `cron_create`, and `enabled` to disable or re-enable it (enabling resets its failure count). Members you leave out keep their values. A new schedule or target computes the next fire from now. {SCHEDULE_NOTES}"
    )
}

const LIST_DESCRIPTION: &str = "List the daemon's cron jobs your permissions let you see: handle, title, schedule, next fire (local time and UTC), target, whether enabled, and the last fire's outcome. Pass `target` (`root`, `subagent`, or `new`) to list one kind.";
const DELETE_DESCRIPTION: &str =
    "Delete a cron job by its handle. Sessions its fires started stay.";
const RUN_DESCRIPTION: &str = "Run a cron job now. An in-session job fires into its session as a scheduled fire would. A new-session job runs as your subagent with the job's agent, rules, and runtimes and the prompt as its first input: in the foreground (default) the call waits for its first turn and returns the result; in the background it returns the subagent's session ID at once and its turns arrive as <subagent_report>s. A run now counts toward neither `max_runs` nor the failure count.";

/// `schedule` as a tool takes it.
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
#[schemars(with = "ScheduleSchema")]
enum ScheduleArg {
    Cron(String),
    In(String),
}

/// [`ScheduleArg`] as the tools' schemas describe it: each form an object
/// whose one member is described where the model reads it.
#[derive(JsonSchema)]
#[serde(untagged)]
#[allow(dead_code)]
enum ScheduleSchema {
    /// Fire on a cron schedule.
    Cron {
        /// A five-field cron expression, `<minute hour day-of-month month day-of-week>`, in the daemon host's local time.
        cron: String,
    },
    /// Fire once after a delay.
    In {
        /// `<n>s`, `<n>m`, `<n>h`, or `<n>d`: fire once after this delay, from 1s to 365d.
        #[serde(rename = "in")]
        delay: String,
    },
}

impl From<ScheduleArg> for CronSchedule {
    fn from(schedule: ScheduleArg) -> Self {
        match schedule {
            ScheduleArg::Cron(expression) => Self::Cron(expression),
            ScheduleArg::In(delay) => Self::In(delay),
        }
    }
}

/// `target` as a tool takes it.
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(untagged)]
#[allow(clippy::large_enum_variant)]
pub(crate) enum TargetArg {
    /// `"self"` or a subagent's session ID, such as `explore_1a2b3c4d`.
    Session(String),
    /// A new root session per fire.
    New {
        /// The new sessions' agent, rules, capabilities, project, thread,
        /// and title; each defaults to this session's when omitted.
        new: NewArg,
    },
}

impl TargetArg {
    /// `"self"`: the calling session.
    pub(crate) fn own_session() -> Self {
        Self::Session("self".into())
    }
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NewArg {
    /// The agent each new session runs; this session's agent when omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) agent: Option<AgentId>,
    /// The model each new session runs on, in place of its agent's own: for a native agent a model key such as `openai/gpt-6.2-sol`, or `default_model`, `small_model`, or `utility_model`; for an ACP agent one of its own model values. `list_agents` lists them. Leave it out to run the agent's own models.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) model: Option<String>,
    /// How much each new session thinks: 0 is its model's least thinking, 100 its most, laid over that model's own levels. A negative number runs each model's default level.
    #[serde(default = "no_effort", skip_serializing_if = "is_no_effort")]
    #[schemars(extend("default" = -1))]
    pub(crate) effort: i64,
    /// Rules added to each new session, such as `{"action": "bash",
    /// "resource": "git *", "effect": "allow"}`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<Vec<RuleArg>>")]
    pub(crate) permission_rules: Option<Vec<PermissionRule>>,
    /// The runtime capabilities each new session works through, as
    /// `delegate_subagent` takes them; this session's when omitted. Each
    /// session also has `global` exactly when this one does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) capabilities: Option<Vec<CapabilityArg>>,
    /// A project's name; this session's project when omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) project: Option<String>,
    /// A thread key: a strftime format of each fire's local time, such as
    /// `%Y-%m-%d` (one session per day: later fires that day go into it),
    /// `%G-W%V` (per ISO week), or `main` (one session for every fire).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) thread_key: Option<String>,
    /// Instructions each new session gets once as a plain user message
    /// before its first fire, and again after each compaction; the job's
    /// `prompt` is then the per-fire text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) thread_prompt: Option<String>,
    /// What each new session is called, plain text of at most 96
    /// characters, followed by " · " and the thread key or the fire's
    /// time; the job's title when omitted. Name what the sessions are
    /// about.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(max = TITLE_MAX_CHARS))]
    pub(crate) title: Option<String>,
    /// `true` leaves each new session's title to the automatic title after
    /// its first turn instead of `title`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[schemars(extend("default" = false))]
    pub(crate) title_auto: bool,
}

/// A [`PermissionRule`] as the tools' schemas describe it, for the model
/// rather than the protocol reference. Strict parsing checks a rule against
/// this schema, so its members and effects match [`PermissionRule`]'s.
#[derive(JsonSchema)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
pub(crate) struct RuleArg {
    /// The permission action, such as `bash`, `read`, or `write`.
    action: String,
    /// What the rule matches, such as a command or a path: `*` matches any
    /// characters and `?` one.
    resource: String,
    /// What a matching call does.
    effect: EffectArg,
    /// Only this runtime's tools; every runtime's when omitted.
    #[serde(default)]
    runtime: Option<String>,
}

/// [`PermissionEffect`]'s values.
#[derive(JsonSchema)]
#[serde(rename_all = "snake_case")]
#[allow(dead_code)]
enum EffectArg {
    Allow,
    Ask,
    Deny,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(deny_unknown_fields)]
struct CreateArgs {
    /// What to do at each fire.
    prompt: String,
    /// `{"cron": "<minute hour day-of-month month day-of-week>"}` in the
    /// daemon host's local time, or `{"in": "<n>s|m|h|d"}` to fire once
    /// after a delay (1s to 365d).
    schedule: ScheduleArg,
    /// Cron schedules only: how many fires before the job finishes; 0 or
    /// less runs until the job is deleted or disabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(max = 4_294_967_295_i64), extend("default" = 1))]
    max_runs: Option<i64>,
    /// A short title, at most 96 characters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(max = TITLE_MAX_CHARS))]
    title: Option<String>,
    /// `"self"`, a subagent's session ID, or
    /// `{"new": {...}}`.
    #[serde(default = "TargetArg::own_session")]
    #[schemars(extend("default" = "self"))]
    target: TargetArg,
    /// In-session jobs and thread keys: `queue` waits for the current
    /// turn, `steer` joins it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "queue"))]
    mode: Option<ProducerDeliveryMode>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(deny_unknown_fields)]
struct UpdateArgs {
    #[doc = "The cron job's handle, such as `cron_k3v9q2xa`."]
    #[schemars(with = "String")]
    cron: CronJobId,
    /// What to do at each fire; unchanged when omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    prompt: Option<String>,
    /// `{"cron": "<minute hour day-of-month month day-of-week>"}` in the
    /// daemon host's local time, or `{"in": "<n>s|m|h|d"}` to fire once
    /// after a delay (1s to 365d); unchanged when omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    schedule: Option<ScheduleArg>,
    /// Cron schedules only: how many fires before the job finishes; 0 or
    /// less runs until the job is deleted or disabled. Unchanged when
    /// omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(max = 4_294_967_295_i64))]
    max_runs: Option<i64>,
    /// A short title, at most 96 characters; unchanged when omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(max = TITLE_MAX_CHARS))]
    title: Option<String>,
    /// `"self"`, a subagent's session ID, or `{"new": {...}}`; unchanged
    /// when omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    target: Option<TargetArg>,
    /// In-session jobs and thread keys: `queue` waits for the current
    /// turn, `steer` joins it; unchanged when omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mode: Option<ProducerDeliveryMode>,
    /// `false` pauses the job; `true` re-enables it and resets its failure
    /// count.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    enabled: Option<bool>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(deny_unknown_fields)]
struct IdArgs {
    #[doc = "The cron job's handle, such as `cron_k3v9q2xa`."]
    #[schemars(with = "String")]
    cron: CronJobId,
}

#[derive(Clone, Debug, Default, Deserialize, JsonSchema, Serialize)]
#[serde(deny_unknown_fields)]
struct ListArgs {
    /// Only this kind: `root` for jobs that fire into a root session (such
    /// as those a root created with target `"self"`), `subagent`, or `new`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    target: Option<TargetKind>,
}

/// The model choice a tool's `model` and `effort` write: none when neither
/// is named (an `effort` of -1, or any negative one, names the default
/// level). An `effort` above 100 is refused.
pub(crate) fn job_model(
    model: Option<String>,
    effort: i64,
) -> Result<Option<cookie_agent_protocol::JobModel>, ToolError> {
    if effort > cookie_agent_protocol::EFFORT_MAX {
        return Err(refused(format!(
            "effort {effort} is out of range: pass 0 to {max} (0 the model's least thinking, {max} its most), or a negative number for each model's default level",
            max = cookie_agent_protocol::EFFORT_MAX
        )));
    }
    let model = model
        .map(|model| model.trim().to_owned())
        .filter(|model| !model.is_empty());
    let effort = (effort >= 0).then_some(effort);
    Ok((model.is_some() || effort.is_some())
        .then_some(cookie_agent_protocol::JobModel { model, effort }))
}

/// What an update that gave a `new` target writes into the template's model
/// field (section 8.4): `built`, what the target names, when it names a
/// model; the stored model with the new effort when it names only an
/// effort; the stored field as it is when it names neither.
pub(crate) fn merged_job_model(
    named_model: bool,
    named_effort: bool,
    built: Option<cookie_agent_protocol::JobModel>,
    stored: Option<cookie_agent_protocol::JobModel>,
) -> Option<cookie_agent_protocol::JobModel> {
    match (named_model, named_effort) {
        (true, _) => built,
        (false, true) => {
            let model = stored.and_then(|stored| stored.model);
            let effort = built.and_then(|built| built.effort);
            (model.is_some() || effort.is_some())
                .then_some(cookie_agent_protocol::JobModel { model, effort })
        }
        (false, false) => stored,
    }
}

/// The refusal for a `model` or `effort` written beside `target` instead of
/// inside a `new` target. `what` is `job` or `webhook`.
pub(crate) fn refuse_loose_model(
    arguments: &serde_json::Value,
    what: &str,
) -> Result<(), ToolError> {
    if arguments.get("model").is_none() && arguments.get("effort").is_none() {
        return Ok(());
    }
    if arguments
        .get("target")
        .is_some_and(|target| target.get("new").is_some())
    {
        return Err(refused(
            "`model` and `effort` go inside the `new` target, next to its `agent`, not beside `target`",
        ));
    }
    Err(refused(format!(
        "a {what} that runs in an existing session uses that session's model; give a `new` target to choose one: {{\"target\": {{\"new\": {{\"model\": ..., \"effort\": ...}}}}}}"
    )))
}

/// A tool's `max_runs`: 0 or less is no limit.
fn max_runs_arg(max_runs: Option<i64>) -> Result<Option<CronMaxRuns>, ToolError> {
    max_runs
        .map(|count| {
            CronMaxRuns::from_count(count)
                .ok_or_else(|| refused("max_runs must be at most 4294967295"))
        })
        .transpose()
}

fn spec(
    name: &str,
    description: String,
    permission: Option<&str>,
    background: bool,
    parameters: serde_json::Value,
) -> ToolSpec {
    ToolSpec {
        background,
        background_default: false,
        collision: Default::default(),
        output: Default::default(),
        concurrency: if name == LIST {
            ToolConcurrency::Parallel
        } else {
            ToolConcurrency::default()
        },
        result_truncation: if name == RUN {
            ToolResultTruncationPolicy::OptOut
        } else {
            ToolResultTruncationPolicy::Bounded
        },
        name: name.into(),
        permission_name: permission.map(str::to_owned),
        description,
        parameters,
    }
}

/// The cron tools as the `global` runtime publishes them, built once:
/// they are published at every model step.
pub(crate) fn specs() -> Vec<ToolSpec> {
    static SPECS: std::sync::OnceLock<Vec<ToolSpec>> = std::sync::OnceLock::new();
    SPECS.get_or_init(build_specs).clone()
}

fn build_specs() -> Vec<ToolSpec> {
    let cron = Some(PermissionAction::CRON.as_str());
    vec![
        spec(
            CREATE,
            create_description(),
            cron,
            false,
            strict_schema::<CreateArgs>(),
        ),
        spec(
            LIST,
            LIST_DESCRIPTION.into(),
            None,
            false,
            schema::<ListArgs>(),
        ),
        spec(
            UPDATE,
            update_description(),
            cron,
            false,
            strict_schema::<UpdateArgs>(),
        ),
        spec(
            DELETE,
            DELETE_DESCRIPTION.into(),
            cron,
            false,
            schema::<IdArgs>(),
        ),
        spec(RUN, RUN_DESCRIPTION.into(), cron, true, schema::<IdArgs>()),
    ]
}

/// The cron tools, for the tool reference.
#[must_use]
pub fn cron_tool_specs() -> Vec<ToolSpec> {
    specs()
}

fn permission_name(tool: &str) -> Result<Option<&'static str>, ToolError> {
    match tool {
        LIST => Ok(None),
        CREATE | UPDATE | DELETE | RUN => Ok(Some("cron")),
        other => Err(ToolError::execution(format!(
            "the cron provider received another tool, `{other}`"
        ))),
    }
}

fn refused(message: impl Into<String>) -> ToolError {
    ToolError::execution(message.into())
}

/// What a prepared cron call does.
#[derive(Clone, Debug)]
enum CronCall {
    Create(CronCreateParams),
    List(Option<TargetKind>),
    Update(CronUpdateParams),
    Delete(CronJobId),
    Run(CronJobId),
}

/// The cron tools, holding the engine once it is bound.
#[derive(Default)]
pub(crate) struct CronTools {
    engine: OnceLock<Weak<Inner>>,
}

impl CronTools {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Gives the provider its engine. Later calls are ignored.
    pub(crate) fn bind(&self, engine: &Engine) {
        let _ = self.engine.set(Arc::downgrade(&engine.inner));
    }

    fn engine(&self) -> Result<Engine, ToolError> {
        self.engine
            .get()
            .and_then(Weak::upgrade)
            .map(|inner| Engine { inner })
            .ok_or_else(|| ToolError::execution("the engine is gone"))
    }
}

impl Engine {
    /// The agent of the calling run, as it creates or changes jobs.
    pub(crate) fn cron_agent(
        &self,
        session: SessionId,
        run: cookie_agent_protocol::RunId,
    ) -> Result<CronAgentActor, ToolError> {
        // A call is prepared within its run; the session's own agent
        // stands in for a run that is no longer active.
        let agent = match self.active_run_policy(run) {
            Some(policy) => policy.agent.agent.clone(),
            None => self
                .inner
                .store
                .get(session)
                .map_err(|error| refused(error.to_string()))?
                .meta
                .creation_selection
                .agent
                .clone(),
        };
        Ok(CronAgentActor { agent, session })
    }

    /// The target an agent's `target` names (section 8): its own session,
    /// a session below it, or a new-session template with the calling
    /// session's agent, runtimes, and project as defaults. Anything else is
    /// refused whatever the rules say.
    pub(crate) fn resolve_tool_target(
        &self,
        caller: &CronAgentActor,
        target: TargetArg,
    ) -> Result<CronTarget, ToolError> {
        let projection = self
            .inner
            .store
            .get(caller.session)
            .map_err(|error| refused(error.to_string()))?;
        match target {
            TargetArg::Session(reference) if reference == "self" => {
                Ok(match projection.meta.origin {
                    SessionOrigin::Root => CronTarget::Root(caller.session),
                    SessionOrigin::Delegated { .. } => CronTarget::Subagent(caller.session),
                })
            }
            TargetArg::Session(reference) => self
                .resolve_descendant(caller.session, &reference)
                .map(CronTarget::Subagent)
                .map_err(|error| {
                    refused(format!(
                        "target `{reference}` is not a session below this one: {error}"
                    ))
                }),
            TargetArg::New { new } => {
                let attachments = self.attachments_of(&projection);
                let global = attachments
                    .iter()
                    .any(|attachment| attachment.runtime_id.as_str() == RuntimeId::GLOBAL);
                let runtimes = match new.capabilities {
                    Some(items) => items
                        .iter()
                        .map(|item| {
                            item.parse().map(|parsed| ProjectRuntime {
                                runtime_id: parsed.runtime_id,
                                capability: Some(parsed.capability),
                                workspace: parsed.workspace,
                            })
                        })
                        .collect::<Result<Vec<_>, _>>()
                        .map_err(refused)?,
                    None => attachments
                        .iter()
                        .filter(|attachment| attachment.runtime_id.as_str() != RuntimeId::GLOBAL)
                        .map(|attachment| ProjectRuntime {
                            runtime_id: attachment.runtime_id.clone(),
                            capability: Some(attachment.capability.clone()),
                            workspace: attachment.workspace.clone(),
                        })
                        .collect(),
                };
                let project = match new.project {
                    Some(name) => Some(self.project_by_name(&name)?),
                    None => crate::blocking::off_worker(|| self.session_project(caller.session))
                        .map(|project| project.id),
                };
                Ok(CronTarget::New(CronTemplate {
                    agent: new.agent.unwrap_or_else(|| caller.agent.clone()),
                    preset: projection.meta.creation_selection.preset.clone(),
                    model: job_model(new.model, new.effort)?,
                    permission_rules: new.permission_rules.unwrap_or_default(),
                    runtimes: Some(runtimes),
                    global,
                    cwd: None,
                    project,
                    acp_runtime: None,
                    thread_key: new.thread_key,
                    thread_prompt: new.thread_prompt,
                    title: new.title,
                    title_auto: new.title_auto,
                }))
            }
        }
    }

    /// The project named `name`, or with ID `name`.
    fn project_by_name(&self, name: &str) -> Result<ProjectId, ToolError> {
        let projects = crate::blocking::off_worker(|| self.inner.projects.list())
            .map_err(|error| refused(error.to_string()))?;
        projects
            .into_iter()
            .find(|project| project.name.as_str() == name || project.id.as_str() == name)
            .map(|project| project.id)
            .ok_or_else(|| refused(format!("there is no project `{name}`")))
    }

    /// Whether the calling run's rules allow or ask for `cron` on `kind`.
    fn cron_kind_visible(
        &self,
        session: SessionId,
        run: cookie_agent_protocol::RunId,
        kind: TargetKind,
    ) -> bool {
        let Some(policy) = self.active_run_policy(run) else {
            return false;
        };
        let overlay = self
            .inner
            .store
            .get(session)
            .map(|projection| projection.permission_overlay.clone())
            .unwrap_or_default();
        kind_visible(&policy.agent, &overlay, kind)
    }

    /// Whether the rules of `run` and `session`'s overlay allow or ask for
    /// `action` on `resource` among the daemon's own tools: what a family's
    /// listing tool, which declares no permission, may show.
    pub(crate) fn global_action_visible(
        &self,
        session: SessionId,
        run: cookie_agent_protocol::RunId,
        action: &PermissionAction,
        resource: &str,
    ) -> bool {
        let Some(policy) = self.active_run_policy(run) else {
            return false;
        };
        let overlay = self
            .inner
            .store
            .get(session)
            .map(|projection| projection.permission_overlay.clone())
            .unwrap_or_default();
        action_visible(&policy.agent, &overlay, action, resource)
    }

    /// The job `id` names, or a refusal listing the jobs the calling run
    /// can see.
    fn tool_cron_job(
        &self,
        session: SessionId,
        run: cookie_agent_protocol::RunId,
        id: &CronJobId,
    ) -> Result<crate::crons::StoredJob, ToolError> {
        if let Some(job) = self.cron_store().job(id) {
            return Ok(job);
        }
        let known = self
            .list_crons()
            .jobs
            .iter()
            .filter(|job| self.cron_kind_visible(session, run, job.target.kind()))
            .map(|job| format!("{} \"{}\"", job.id, job_label(job)))
            .collect::<Vec<_>>();
        Err(unknown_handle(
            "cron job",
            id.as_str(),
            &known,
            LIST,
            CREATE,
        ))
    }

    /// How a target reads in a tool result: a session by its handle.
    pub(crate) fn target_text(&self, target: &CronTarget) -> String {
        let handle = |session: SessionId| {
            self.inner
                .store
                .summary(session)
                .ok()
                .and_then(|summary| summary.meta.short_id)
                .unwrap_or_else(|| session.to_string())
        };
        match target {
            CronTarget::Root(session) => format!("session {}", handle(*session)),
            CronTarget::Subagent(session) => format!("subagent {}", handle(*session)),
            CronTarget::New(template) => {
                let mut text = format!("new session (agent {}", template.agent);
                if let Some(project) = &template.project {
                    let name = self
                        .inner
                        .projects
                        .get(project)
                        .map_or_else(|_| project.to_string(), |project| project.name.to_string());
                    text.push_str(&format!(", project {name}"));
                }
                if let Some(runtimes) = template.runtimes.as_ref().filter(|r| !r.is_empty()) {
                    let capabilities = runtimes
                        .iter()
                        .map(|runtime| {
                            let mut item = runtime.runtime_id.to_string();
                            if let Some(capability) = &runtime.capability {
                                item.push_str(&format!("/{capability}"));
                            }
                            if let Some(workspace) = &runtime.workspace {
                                item.push_str(&format!(" at {workspace}"));
                            }
                            item
                        })
                        .collect::<Vec<_>>()
                        .join("; ");
                    text.push_str(&format!(", capabilities {capabilities}"));
                }
                if let Some(model) = &template.model {
                    text.push_str(&format!(
                        ", model {}",
                        self.job_model_text(
                            &template.agent,
                            template.preset.as_deref(),
                            template.acp_runtime.as_ref(),
                            model
                        )
                    ));
                }
                if let Some(format) = &template.thread_key {
                    text.push_str(&format!(", thread key {format}"));
                }
                text.push(')');
                text
            }
        }
    }
}

/// Whether `agent`'s rules and `overlay` allow or ask for `cron` on jobs of
/// `kind`, so that `cron_list` shows them.
fn kind_visible(
    agent: &cookie_agent_protocol::AgentSnapshot,
    overlay: &cookie_agent_protocol::SessionPermissionOverlay,
    kind: TargetKind,
) -> bool {
    action_visible(agent, overlay, &PermissionAction::CRON, kind.as_str())
}

/// Whether `agent`'s rules and `overlay` allow or ask for `action` on
/// `resource` among the daemon's own tools.
fn action_visible(
    agent: &cookie_agent_protocol::AgentSnapshot,
    overlay: &cookie_agent_protocol::SessionPermissionOverlay,
    action: &PermissionAction,
    resource: &str,
) -> bool {
    let (effect, _) = crate::permissions::effective_permission_with_overlay(
        agent,
        Some(overlay),
        action,
        resource,
        crate::permissions::PermissionScope::runtime(RuntimeId::GLOBAL, None),
    );
    matches!(effect, PermissionEffect::Allow | PermissionEffect::Ask)
}

/// `at` in local time and UTC: how every cron, webhook, forward, and share
/// result writes a time.
pub(crate) fn when(at: jiff::Timestamp) -> String {
    let local = at
        .to_zoned(crate::runtime::cron::api::host_zone())
        .strftime("%Y-%m-%d %H:%M:%S %Z")
        .to_string();
    format!("{local} ({at})")
}

/// When something that may expire does: `expires <when>`, or `never
/// expires`.
pub(crate) fn expiry_text(at: Option<jiff::Timestamp>) -> String {
    at.map_or_else(
        || "never expires".to_owned(),
        |at| format!("expires {}", when(at)),
    )
}

/// Where `path` is served when the daemon does not know its own address:
/// the path, and that the user knows the address (`keys` name the settings
/// that would give it, which the model cannot change).
pub(crate) fn unknown_address(path: &str, keys: &str) -> String {
    format!(
        "{path} below the address of the daemon's web page (the daemon has no {keys}, so ask the user for that address)"
    )
}

/// How many handles a refusal for an unknown one lists.
const LISTED_ON_ERROR: usize = 20;

/// The refusal for `reference`, a handle that names no `what` the caller
/// can use: the ones it can (`known`, one line each), or, with none, the
/// tool that makes one.
pub(crate) fn unknown_handle(
    what: &str,
    reference: &str,
    known: &[String],
    list_tool: &str,
    create_tool: &str,
) -> ToolError {
    if known.is_empty() {
        return refused(format!(
            "there is no {what} `{reference}`, and you can use none: make one with `{create_tool}`"
        ));
    }
    let listed = known
        .iter()
        .take(LISTED_ON_ERROR)
        .map(|line| format!("- {line}"))
        .collect::<Vec<_>>()
        .join("\n");
    let more = if known.len() > LISTED_ON_ERROR {
        format!(
            "\n({} more; call `{list_tool}`)",
            known.len() - LISTED_ON_ERROR
        )
    } else {
        String::new()
    };
    refused(format!(
        "there is no {what} `{reference}`; the ones you can use:\n{listed}{more}"
    ))
}

fn schedule_text(job: &CronJob) -> String {
    match &job.schedule {
        CronSchedule::Cron(expression) => match job.max_runs {
            CronMaxRuns::Count(count) => format!("cron `{expression}`, max_runs {count}"),
            CronMaxRuns::Unlimited => format!("cron `{expression}`, max_runs 0 (no limit)"),
        },
        CronSchedule::At(at) => format!("once at {}", when(*at)),
        CronSchedule::In(delay) => format!("once in {delay}"),
    }
}

fn last_fire_text(job: &CronJob) -> String {
    use cookie_agent_protocol::CronFireOutcome;
    let Some(fire) = job.history.last() else {
        return "never fired".into();
    };
    let outcome = match fire.outcome.known() {
        Some(CronFireOutcome::Pending) => "being delivered".to_owned(),
        Some(CronFireOutcome::Delivered) => match &fire.run_end {
            Some(end) => format!("delivered, run {}", status_name(end.status)),
            None => "delivered".to_owned(),
        },
        Some(CronFireOutcome::Skipped { reason }) => format!("skipped ({})", skip_text(*reason)),
        Some(CronFireOutcome::Failed { error }) => format!("failed: {error}"),
        None => "unknown".to_owned(),
    };
    format!("{outcome} at {}", when(fire.fired_at))
}

pub(crate) fn status_name(status: cookie_agent_protocol::SessionStatus) -> &'static str {
    use cookie_agent_protocol::SessionStatus;
    match status {
        SessionStatus::Idle => "idle",
        SessionStatus::Running => "running",
        SessionStatus::Completed => "completed",
        SessionStatus::Failed => "failed",
        SessionStatus::Cancelled => "cancelled",
        SessionStatus::Interrupted => "interrupted",
        SessionStatus::Unknown => "unknown",
    }
}

fn skip_text(reason: cookie_agent_protocol::CronSkipReason) -> &'static str {
    use cookie_agent_protocol::CronSkipReason;
    match reason {
        CronSkipReason::PreviousFireNotDelivered => "previous fire not delivered",
        CronSkipReason::PreviousRunStillRunning => "previous run still running",
        CronSkipReason::DaemonWasDown => "daemon was down",
        CronSkipReason::Interrupted => "interrupted",
        CronSkipReason::FiringDisabled => "firing disabled",
        CronSkipReason::DaemonRestarting => "daemon restarting",
        CronSkipReason::SessionHeld => "session held",
        CronSkipReason::Unknown => "unknown",
    }
}

fn enabled_text(job: &CronJob) -> String {
    use cookie_agent_protocol::CronDisabledReason;
    if job.enabled {
        return "yes".into();
    }
    match job
        .disabled_reason
        .as_ref()
        .and_then(|reason| reason.known())
    {
        Some(CronDisabledReason::Finished) => "no (finished)".into(),
        Some(CronDisabledReason::Failed { failures }) => {
            format!("no (failed {failures} times in a row)")
        }
        Some(CronDisabledReason::Disabled { by }) => match by {
            cookie_agent_protocol::CronActor::User => "no (disabled by the user)".into(),
            cookie_agent_protocol::CronActor::Agent(agent) => {
                format!("no (disabled by agent {})", agent.agent)
            }
        },
        None => "no".into(),
    }
}

/// A job's title, else the start of its prompt's first line.
fn job_label(job: &CronJob) -> String {
    job.title.clone().unwrap_or_else(|| {
        let line = job.prompt.lines().next().unwrap_or_default();
        line.chars().take(40).collect()
    })
}

/// One job as a tool result shows it.
fn job_text(engine: &Engine, job: &CronJob) -> String {
    let label = job_label(job);
    let next = job.next_fire.map_or_else(|| "none".to_owned(), when);
    format!(
        "{} \"{}\"\n  schedule: {}\n  target: {}\n  next fire: {next}\n  enabled: {}\n  last fire: {}",
        job.id,
        label,
        schedule_text(job),
        engine.target_text(&job.target),
        enabled_text(job),
        last_fire_text(job),
    )
}

pub(crate) fn text_result(title: &str, output: String) -> ToolCompletion {
    ToolCompletion::single(ToolResult {
        title: safe_title(title),
        display: crate::base_tools::markdown_display(&format!("```text\n{output}\n```")),
        output,
        background: None,
        retained_output: None,
        metadata: serde_json::json!({}),
        attachments: Vec::new(),
        additional_messages: Vec::new(),
        loaded_tools: Vec::new(),
    })
}

impl CronTools {
    /// The group this provider's tools are announced under when deferred.
    pub const GROUP: cookie_agent_runtime_api::ToolGroup = cookie_agent_runtime_api::ToolGroup::new(
        "cron",
        "Scheduled prompts: run a prompt once after a delay or on a cron schedule, in this session, a subagent's, or a new session.",
    );
}
#[async_trait]
impl ToolProvider for CronTools {
    fn provider_id(&self) -> &'static str {
        PROVIDER_ID
    }

    fn tool_group(&self, _tool: &str) -> Option<cookie_agent_runtime_api::ToolGroup> {
        Some(Self::GROUP)
    }

    fn tools_for_session(&self, _: &SessionToolContext) -> Result<Vec<ToolSpec>, ToolError> {
        Ok(specs())
    }

    fn get_permission_name(tool_name: &str) -> Result<Option<&'static str>, ToolError> {
        permission_name(tool_name)
    }

    fn get_permission_resource(
        &self,
        name: &str,
        _arguments: &serde_json::Value,
    ) -> Result<(Option<&'static str>, Option<String>), ToolError> {
        // The resources are the target kinds, labelled at preparation.
        Ok((permission_name(name)?, None))
    }

    fn get_display_argument(
        &self,
        name: &str,
        arguments: &serde_json::Value,
    ) -> Result<String, ToolError> {
        permission_name(name)?;
        Ok(arguments
            .get("cron")
            .or_else(|| arguments.get("title"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_owned())
    }

    fn presentation(&self, call: &ToolCall) -> cookie_agent_protocol::PreparedPresentation {
        let text = |member: &str| {
            call.arguments
                .get(member)
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
        };
        let id = text("cron").unwrap_or_default();
        let title = match call.name.as_str() {
            CREATE => format!(
                "Schedule {}",
                text("title").unwrap_or_else(|| "a prompt".to_owned())
            ),
            LIST => "List cron jobs".to_owned(),
            UPDATE => format!("Change cron job {id}"),
            DELETE => format!("Delete cron job {id}"),
            RUN => format!("Run cron job {id} now"),
            _ => return cookie_agent_runtime_api::tool_title_only(&call.name),
        };
        let mut entries = Vec::new();
        if let Some(schedule) = call.arguments.get("schedule") {
            entries.push(("schedule", schedule.to_string()));
        }
        if let Some(target) = call.arguments.get("target") {
            entries.push((
                "target",
                target
                    .as_str()
                    .map_or_else(|| target.to_string(), str::to_owned),
            ));
        }
        if let Some(prompt) = text("prompt") {
            entries.push(("prompt", prompt));
        }
        crate::base_tools::base_presentation(
            &title,
            cookie_agent_protocol::ToolHint::GENERIC,
            &id,
            entries,
        )
    }

    async fn prepare(
        &self,
        ctx: ToolPreparationContext,
        call: ToolCall,
    ) -> Result<PreparedTool, ToolError> {
        let engine = self.engine()?;
        permission_name(&call.name)?;
        let (call_kind, kinds) = match call.name.as_str() {
            CREATE => {
                refuse_loose_model(&call.arguments, "job")?;
                let args: CreateArgs = parse_args_strict(CREATE, call.arguments.clone())?;
                let caller = engine.cron_agent(ctx.session, ctx.run)?;
                let target = engine.resolve_tool_target(&caller, args.target)?;
                let kind = target.kind();
                (
                    CronCall::Create(CronCreateParams {
                        title: args.title,
                        prompt: args.prompt,
                        schedule: args.schedule.into(),
                        max_runs: max_runs_arg(args.max_runs)?,
                        target,
                        mode: args.mode,
                        permission_mode: None,
                        max_consecutive_failures: None,
                        enabled: None,
                    }),
                    vec![kind],
                )
            }
            LIST => {
                let args: ListArgs = parse_args(LIST, call.arguments.clone())?;
                (CronCall::List(args.target), Vec::new())
            }
            UPDATE => {
                refuse_loose_model(&call.arguments, "job")?;
                let args: UpdateArgs = parse_args_strict(UPDATE, call.arguments.clone())?;
                let job = engine.tool_cron_job(ctx.session, ctx.run, &args.cron)?;
                let mut kinds = vec![job.target.kind()];
                let target = match args.target {
                    Some(target) => {
                        let caller = engine.cron_agent(ctx.session, ctx.run)?;
                        let named = match &target {
                            TargetArg::New { new } => (new.model.is_some(), new.effort != -1),
                            TargetArg::Session(_) => (false, false),
                        };
                        let mut target = engine.resolve_tool_target(&caller, target)?;
                        if let CronTarget::New(template) = &mut target {
                            template.model = merged_job_model(
                                named.0,
                                named.1,
                                template.model.take(),
                                job.target.template().and_then(|old| old.model.clone()),
                            );
                        }
                        if target.kind() != kinds[0] {
                            kinds.push(target.kind());
                        }
                        Some(target)
                    }
                    None => None,
                };
                let mut params = CronUpdateParams::new(args.cron);
                params.title = args.title.map(Some);
                params.prompt = args.prompt;
                params.schedule = args.schedule.map(Into::into);
                params.max_runs = max_runs_arg(args.max_runs)?;
                params.target = target;
                params.mode = args.mode;
                params.enabled = args.enabled;
                (CronCall::Update(params), kinds)
            }
            DELETE | RUN => {
                let args: IdArgs = parse_args(&call.name, call.arguments.clone())?;
                let job = engine.tool_cron_job(ctx.session, ctx.run, &args.cron)?;
                let kind = job.target.kind();
                (
                    if call.name == DELETE {
                        CronCall::Delete(args.cron)
                    } else {
                        CronCall::Run(args.cron)
                    },
                    vec![kind],
                )
            }
            _ => unreachable!("checked by permission_name"),
        };
        let executor = Box::new(CronExecutor {
            engine,
            call: call_kind,
            call_id: call.id,
        });
        if kinds.is_empty() {
            return PreparedTool::new(
                prepared_operation(
                    &call.name,
                    &call.arguments,
                    vec![(PermissionAction::CRON, "list")],
                    vec![prepared_resource(
                        PermissionAction::CRON,
                        "cron",
                        b"list",
                        b"list",
                        PreparedBindingLifetime::RestartStable,
                        ApprovalResourceSource::PrimaryOperation,
                    )?],
                    &ctx.context_bytes(),
                )?,
                call.arguments,
                None,
                executor,
            );
        }
        let labels = kinds
            .iter()
            .map(|kind| kind.as_str().to_owned())
            .collect::<Vec<_>>();
        let resources = labels
            .iter()
            .map(|label| {
                prepared_resource(
                    PermissionAction::CRON,
                    "cron",
                    label.as_bytes(),
                    label.as_bytes(),
                    PreparedBindingLifetime::RestartStable,
                    ApprovalResourceSource::PrimaryOperation,
                )
            })
            .collect::<Result<Vec<_>, _>>()?;
        let operation = prepared_operation(
            &call.name,
            &call.arguments,
            vec![(
                PermissionAction::CRON,
                call.name.trim_start_matches("cron_"),
            )],
            resources,
            &ctx.context_bytes(),
        )?;
        PreparedTool::new(operation, call.arguments, None, executor)?.with_policy_labels(labels)
    }
}

struct CronExecutor {
    engine: Engine,
    call: CronCall,
    call_id: cookie_agent_protocol::ToolCallId,
}

#[async_trait]
impl PreparedExecutor for CronExecutor {
    async fn execute(
        self: Box<Self>,
        context: ToolExecutionContext,
    ) -> Result<ToolCompletion, ToolError> {
        let engine = self.engine;
        let session = context.session;
        let error = |error: crate::EngineError| refused(error.to_string());
        match self.call {
            CronCall::Create(params) => {
                let caller = engine.cron_agent(session, context.run)?;
                let job = engine
                    .create_cron_as(CronRequester::Agent(caller), params)
                    .await
                    .map_err(error)?;
                let next = job.next_fire.map_or_else(|| "none".to_owned(), when);
                Ok(text_result(
                    &format!("Created {}", job.id),
                    format!(
                        "Created cron job {}; next fire {next}.\n\n{}",
                        job.id,
                        job_text(&engine, &job)
                    ),
                ))
            }
            CronCall::List(filter) => {
                let jobs = engine
                    .list_crons()
                    .jobs
                    .into_iter()
                    .filter(|job| filter.is_none_or(|kind| job.target.kind() == kind))
                    .filter(|job| engine.cron_kind_visible(session, context.run, job.target.kind()))
                    .collect::<Vec<_>>();
                let mut output = if jobs.is_empty() {
                    "No cron jobs.".to_owned()
                } else {
                    jobs.iter()
                        .map(|job| job_text(&engine, job))
                        .collect::<Vec<_>>()
                        .join("\n\n")
                };
                if !engine.list_crons().firing {
                    output.push_str(
                        "\n\nFiring is off ([cron] enabled = false): due fires are skipped.",
                    );
                }
                Ok(text_result(
                    &format!(
                        "Listed {} cron {}",
                        jobs.len(),
                        if jobs.len() == 1 { "job" } else { "jobs" }
                    ),
                    output,
                ))
            }
            CronCall::Update(params) => {
                let caller = engine.cron_agent(session, context.run)?;
                let job = engine
                    .update_cron_as(CronRequester::Agent(caller), params)
                    .await
                    .map_err(error)?;
                Ok(text_result(
                    &format!("Updated {}", job.id),
                    format!(
                        "Updated cron job {}.\n\n{}",
                        job.id,
                        job_text(&engine, &job)
                    ),
                ))
            }
            CronCall::Delete(id) => {
                engine.delete_cron(id.clone()).await.map_err(error)?;
                Ok(text_result(
                    &format!("Deleted {id}"),
                    format!("Deleted cron job {id}; sessions its fires started stay."),
                ))
            }
            CronCall::Run(id) => engine.cron_run_tool(context, self.call_id, id).await,
        }
    }
}

#[cfg(test)]
impl Engine {
    /// What `target`, as a tool writes it, names from `session`.
    pub(crate) fn cron_target_for_test(
        &self,
        session: SessionId,
        target: serde_json::Value,
    ) -> Result<CronTarget, ToolError> {
        let caller = self.cron_agent(session, cookie_agent_protocol::RunId::new_v7())?;
        let target: TargetArg = serde_json::from_value(target).expect("a tool target");
        self.resolve_tool_target(&caller, target)
    }

    /// Whether a run of `policy` in `session` sees jobs of `kind`.
    pub(crate) fn cron_kind_visible_for_test(
        &self,
        policy: &crate::policy::FrozenRunPolicy,
        session: SessionId,
        kind: TargetKind,
    ) -> bool {
        let overlay = self
            .inner
            .store
            .get(session)
            .map(|projection| projection.permission_overlay.clone())
            .unwrap_or_default();
        kind_visible(&policy.agent, &overlay, kind)
    }
}

#[cfg(test)]
mod tests {
    use cookie_agent_protocol::CronMaxRuns;

    use cookie_agent_runtime_api::authoring::parse_args_strict;

    use super::{
        CREATE, CreateArgs, LISTED_ON_ERROR, TargetArg, UpdateArgs, max_runs_arg, unknown_handle,
    };

    #[test]
    fn an_unknown_handle_lists_the_ones_there_are_or_the_tool_that_makes_one() {
        let none = unknown_handle("cron job", "cron_aaaaaaaa", &[], "cron_list", "cron_create")
            .to_string();
        assert!(
            none.contains("`cron_aaaaaaaa`") && none.contains("`cron_create`"),
            "{none}"
        );
        let known = (0..LISTED_ON_ERROR + 3)
            .map(|index| format!("cron_{index:08} \"job {index}\""))
            .collect::<Vec<_>>();
        let listed = unknown_handle(
            "cron job",
            "cron_aaaaaaaa",
            &known,
            "cron_list",
            "cron_create",
        )
        .to_string();
        assert!(listed.contains("cron_00000000"), "{listed}");
        assert!(
            !listed.contains(&format!("cron_{:08}", LISTED_ON_ERROR)),
            "at most {LISTED_ON_ERROR} are listed: {listed}"
        );
        assert!(
            listed.contains("3 more") && listed.contains("`cron_list`"),
            "{listed}"
        );
    }

    /// A create whose new-session target carries `rule`.
    fn create_with_rule(rule: serde_json::Value) -> serde_json::Value {
        serde_json::json!({
            "prompt": "check the build",
            "schedule": {"cron": "0 3 * * *"},
            "target": {"new": {"permission_rules": [rule]}},
        })
    }

    #[test]
    fn a_new_session_rule_with_an_unknown_member_or_effect_is_refused() {
        for rule in [
            serde_json::json!({"action": "bash", "resource": "git *", "effect": "allow", "runtme": "labpc"}),
            serde_json::json!({"action": "bash", "resource": "git *", "effect": "alow"}),
        ] {
            let create = create_with_rule(rule.clone());
            parse_args_strict::<CreateArgs>(CREATE, create.clone())
                .expect_err(&format!("{rule} refused by cron_create"));
            let mut update = create;
            update["cron"] = serde_json::json!("cron_k3v9q2xa");
            update.as_object_mut().unwrap().remove("schedule");
            parse_args_strict::<UpdateArgs>("cron_update", update)
                .expect_err(&format!("{rule} refused by cron_update"));
        }
        let rule = serde_json::json!({"action": "bash", "resource": "git *", "effect": "allow", "runtime": "labpc"});
        parse_args_strict::<CreateArgs>(CREATE, create_with_rule(rule)).expect("a valid rule");
    }

    #[test]
    fn a_create_without_a_target_fires_into_its_own_session() {
        let args: CreateArgs = serde_json::from_value(serde_json::json!({
            "prompt": "check the build",
            "schedule": {"in": "10m"},
        }))
        .expect("a create without a target");
        assert!(matches!(args.target, TargetArg::Session(target) if target == "self"));
    }

    #[test]
    fn max_runs_is_a_whole_number_and_zero_or_less_has_no_limit() {
        let create = |max_runs: serde_json::Value| {
            serde_json::from_value::<CreateArgs>(serde_json::json!({
                "prompt": "check the build",
                "schedule": {"cron": "*/30 * * * *"},
                "max_runs": max_runs,
            }))
        };
        for (given, limit) in [
            (16, CronMaxRuns::Count(16)),
            (0, CronMaxRuns::Unlimited),
            (-1, CronMaxRuns::Unlimited),
        ] {
            let args = create(given.into()).expect("a whole number");
            assert_eq!(max_runs_arg(args.max_runs).unwrap(), Some(limit));
        }
        assert!(create("unlimited".into()).is_err());
        let past = create((i64::from(u32::MAX) + 1).into()).expect("a whole number");
        assert!(max_runs_arg(past.max_runs).is_err());
    }
}

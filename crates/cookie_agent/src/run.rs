use std::{
    collections::{HashSet, VecDeque},
    future::Future,
    io::{self, Read as IoRead, Write as IoWrite},
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context as _, anyhow};
use clap::{ArgGroup, Args, ValueEnum};
use cookie_agent_client_state::run_watch::{RunEnd, RunEndStatus, RunNote, RunWatch};
use cookie_agent_engine::{Engine, EngineError, events::OutputMessage};
use cookie_agent_protocol::{
    AgentId, ApprovalRespondParams, ApprovalStatus, ApprovalUserDecision, AvailableModelDescriptor,
    ClientResponseId, ClientRunId, EventSubscriptionMessage, ModelKey, ModelSelection, OutputDelta,
    OutputGap, OutputStream, PermissionAction, PermissionEffect, PermissionMode, RunId,
    RunSelection, RunStartParams, SessionId, SessionMeta, SessionOrigin, StoredEvent, ToolCallId,
    UsageRollup, VariantId, WildcardPattern,
};
use serde::Serialize;
use tokio::sync::mpsc;
use uuid::Uuid;

pub const EXIT_FAILURE: i32 = 1;
pub const EXIT_PERMISSION: i32 = 3;
pub const EXIT_CANCELLED: i32 = 4;
pub const EXIT_ENVIRONMENT: i32 = 5;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, ValueEnum)]
pub enum OutputMode {
    #[default]
    Text,
    Json,
    None,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, ValueEnum)]
pub enum PermissionModeArg {
    #[default]
    #[value(alias = "auto_approve")]
    AutoApprove,
    #[value(alias = "auto_approve_n")]
    AutoApproveN,
    #[value(alias = "auto_approve_y")]
    AutoApproveY,
    Ask,
    Yolo,
}

impl From<PermissionModeArg> for PermissionMode {
    fn from(value: PermissionModeArg) -> Self {
        match value {
            PermissionModeArg::AutoApprove => Self::AutoApprove,
            PermissionModeArg::AutoApproveN => Self::AutoApproveN,
            PermissionModeArg::AutoApproveY => Self::AutoApproveY,
            PermissionModeArg::Ask => Self::Ask,
            PermissionModeArg::Yolo => Self::Yolo,
        }
    }
}

/// One `--allowed-tools` entry: every tool of a permission action.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub enum AllowedTool {
    Action(PermissionAction),
}

impl AllowedTool {
    fn action(&self) -> PermissionAction {
        let Self::Action(action) = self;
        action.clone()
    }

    #[allow(clippy::unused_self)]
    const fn resource(&self) -> &'static str {
        "*"
    }
}

impl std::str::FromStr for AllowedTool {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        PermissionAction::new(value).map(Self::Action).map_err(|_| {
            "expected a permission action, such as read, write, bash, subagent, or mcp".into()
        })
    }
}

/// One `--tool-group` entry: a tool group's state in the run's session.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ToolGroupArg {
    pub selector: cookie_agent_protocol::ToolGroupSelector,
    pub state: cookie_agent_protocol::ToolGroupState,
}

impl std::str::FromStr for ToolGroupArg {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let (selector, state) = value
            .rsplit_once('=')
            .ok_or_else(|| "expected SELECTOR=on|deferred|off, such as mcp:exa=off".to_owned())?;
        let selector = selector
            .parse::<cookie_agent_protocol::ToolGroupSelector>()
            .map_err(|error| error.to_string())?;
        if selector.is_pattern() {
            return Err(format!("`{selector}` is a pattern; name one group"));
        }
        let state = match state {
            "on" => cookie_agent_protocol::ToolGroupState::On,
            "deferred" => cookie_agent_protocol::ToolGroupState::Deferred,
            "off" => cookie_agent_protocol::ToolGroupState::Off,
            _ => return Err("a tool group's state is on, deferred, or off".into()),
        };
        Ok(Self { selector, state })
    }
}

/// One `--skill-state` entry: whether the agent sees a skill.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SkillStateArg {
    pub skill: cookie_agent_protocol::SkillPattern,
    pub state: cookie_agent_protocol::SkillState,
}

impl std::str::FromStr for SkillStateArg {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let (name, state) = value
            .rsplit_once('=')
            .ok_or_else(|| "expected NAME=on|off, such as deploy=off".to_owned())?;
        let skill =
            cookie_agent_protocol::SkillPattern::new(name).map_err(|error| error.to_string())?;
        if skill.is_pattern() {
            return Err(format!("`{name}` is a pattern; name one skill"));
        }
        let state = match state {
            "on" => cookie_agent_protocol::SkillState::On,
            "off" => cookie_agent_protocol::SkillState::Off,
            _ => return Err("a skill's state is on or off".into()),
        };
        Ok(Self { skill, state })
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Args)]
#[command(group(
    ArgGroup::new("prompt_source")
        .required(true)
        .multiple(false)
))]
pub struct RunArgs {
    /// Prompt submitted to the selected agent. Use '-' to read standard input.
    #[arg(value_name = "PROMPT", group = "prompt_source")]
    pub positional_prompt: Option<String>,
    /// Prompt submitted to the selected agent. Use '-' to read standard input.
    #[arg(short = 'p', long, value_name = "PROMPT", group = "prompt_source")]
    pub prompt: Option<String>,
    /// Read the prompt from a file. Use '-' to read standard input.
    #[arg(short = 'f', long, value_name = "PATH", group = "prompt_source")]
    pub prompt_file: Option<PathBuf>,
    /// Root-runnable agent ID.
    #[arg(short = 'a', long)]
    pub agent: Option<AgentId>,
    /// Agent preset used for a newly created session.
    #[arg(long)]
    pub preset: Option<String>,
    /// Available provider/model selection.
    #[arg(short = 'm', long)]
    pub model: Option<ModelKey>,
    /// Named model variant, or 'base' for no variant.
    #[arg(long)]
    pub variant: Option<String>,
    /// Permission handling mode for this session; `[approval] default_mode`
    /// when omitted.
    #[arg(long, value_enum)]
    pub permission_mode: Option<PermissionModeArg>,
    /// Permission action to allow. May be repeated or comma-delimited.
    #[arg(long, value_delimiter = ',')]
    pub allowed_tools: Vec<AllowedTool>,
    /// A tool group's state in the session, as SELECTOR=on|deferred|off
    /// (such as mcp:exa=off or coding@labpc=deferred). May be repeated.
    #[arg(long = "tool-group", value_name = "SELECTOR=STATE")]
    pub tool_groups: Vec<ToolGroupArg>,
    /// Whether the agent sees a skill in the session, as NAME=on|off. May
    /// be repeated.
    #[arg(long = "skill-state", value_name = "NAME=STATE")]
    pub skill_states: Vec<SkillStateArg>,
    /// Load a user-invocable skill before running the prompt.
    #[arg(long)]
    pub skill: Option<String>,
    /// Arguments supplied to --skill.
    #[arg(long, requires = "skill")]
    pub skill_args: Option<String>,
    /// Maximum committed root model turns.
    #[arg(long, default_value_t = 100, value_parser = clap::value_parser!(u32).range(1..))]
    pub max_turns: u32,
    /// Run timeout in seconds.
    #[arg(long, default_value_t = 600, value_parser = clap::value_parser!(u64).range(1..))]
    pub timeout: u64,
    /// Continue an existing session instead of creating one.
    #[arg(long)]
    pub resume_session: Option<SessionId>,
    /// Override the user data directory for sessions and artifacts.
    #[arg(long)]
    pub data_dir: Option<PathBuf>,
    /// Standard-output format.
    #[arg(short = 'o', long, value_enum)]
    pub output: Option<OutputMode>,
    /// Write command output to a file instead of standard output.
    #[arg(long)]
    pub output_file: Option<PathBuf>,
    /// Emit progress and, in JSON mode, tool-output records.
    #[arg(long)]
    pub verbose: bool,
    /// Alias for '--output json'.
    #[arg(long, conflicts_with = "output")]
    pub json: bool,
}

impl RunArgs {
    pub fn output_mode(&self) -> OutputMode {
        if self.json {
            OutputMode::Json
        } else {
            self.output.unwrap_or_default()
        }
    }

    pub fn validate_cli(&self) -> Result<(), &'static str> {
        if self.output_mode() == OutputMode::None && self.output_file.is_some() {
            return Err("--output-file cannot be used with '--output none'");
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
enum TerminalStatus {
    Completed,
    Failed,
    Cancelled,
    Interrupted,
}

impl From<RunEndStatus> for TerminalStatus {
    fn from(status: RunEndStatus) -> Self {
        match status {
            RunEndStatus::Completed => Self::Completed,
            RunEndStatus::Failed => Self::Failed,
            RunEndStatus::Cancelled => Self::Cancelled,
            RunEndStatus::Interrupted => Self::Interrupted,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum CancellationCause {
    Permission,
    User,
}

#[derive(Serialize)]
struct JsonEvent<'a> {
    r#type: &'static str,
    event: &'a StoredEvent,
}

#[derive(Serialize)]
struct JsonToolOutput<'a> {
    r#type: &'static str,
    call_id: ToolCallId,
    stream: OutputStream,
    byte_offset: u64,
    data: &'a str,
}

#[derive(Serialize)]
struct JsonToolOutputGap {
    r#type: &'static str,
    call_id: ToolCallId,
    stream: OutputStream,
    next_offset: u64,
}

#[derive(Serialize)]
struct JsonSummary {
    r#type: &'static str,
    session_id: SessionId,
    run_id: RunId,
    status: TerminalStatus,
    exit_code: i32,
    turns: u32,
    approval_rejections: u32,
    event_recoveries: u32,
    cancellation: Option<CancellationCause>,
    final_text: Option<String>,
    /// The final text is a silent reply, `<no_reply/>`.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    silent: bool,
    error: Option<String>,
    usage: UsageRollup,
}

struct TerminalResult {
    end: RunEnd,
    exit_code: i32,
}

struct RunDisplay<'a> {
    args: &'a RunArgs,
    mode: OutputMode,
}

struct DriverState {
    cursor: u64,
    /// What the run's events mean: whose they are, its turns, its end.
    watch: RunWatch,
    approval_rejections: u32,
    event_recoveries: u32,
    rejected: HashSet<cookie_agent_protocol::ApprovalId>,
    cancellation_requested: bool,
    cancellation: Option<CancellationCause>,
    tool_outputs: Vec<mpsc::Receiver<OutputMessage>>,
}

impl DriverState {
    fn new(watch: RunWatch, cursor: u64) -> Self {
        Self {
            cursor,
            watch,
            approval_rejections: 0,
            event_recoveries: 0,
            rejected: HashSet::new(),
            cancellation_requested: false,
            cancellation: None,
            tool_outputs: Vec::new(),
        }
    }
}

pub async fn execute(engine: &Engine, args: RunArgs) -> i32 {
    // Unlocked handles, which lock per write: this future holds them across
    // awaits on the main thread, and a held lock would block every runtime
    // worker that logs or prints meanwhile, the run's own work included.
    let mut stdin = io::stdin();
    let mut stdout = io::stdout();
    let mut stderr = io::stderr();
    execute_with_io(engine, args, &mut stdin, &mut stdout, &mut stderr, || {
        let signals = cookie_agent_protocol::StopSignals::new();
        async move {
            match signals {
                Ok(mut signals) => signals.recv().await,
                Err(_) => std::future::pending().await,
            }
        }
    })
    .await
}

pub async fn execute_with_io<F>(
    engine: &Engine,
    args: RunArgs,
    stdin: &mut dyn IoRead,
    stdout: &mut dyn IoWrite,
    stderr: &mut dyn IoWrite,
    listen: impl FnOnce() -> F,
) -> i32
where
    F: Future<Output = ()>,
{
    if let Err(error) = args.validate_cli() {
        let _ = writeln!(stderr, "cookie run: {error}");
        return EXIT_ENVIRONMENT;
    }
    let prompt = match resolve_prompt(&args, stdin) {
        Ok(prompt) => prompt,
        Err(error) => {
            let _ = writeln!(
                stderr,
                "cookie run: {}",
                cookie_agent_protocol::diagnostics::detail(&format!("{error:#}"))
            );
            return EXIT_ENVIRONMENT;
        }
    };
    // Leave the default signal handlers in place during the blocking prompt read.
    let interrupt = listen();
    let mode = args.output_mode();
    let mut file = match args.output_file.as_ref() {
        Some(path) => match std::fs::File::create(path) {
            Ok(file) => Some(io::BufWriter::new(file)),
            Err(error) => {
                let _ = writeln!(stderr, "cookie run: open output file: {error}");
                return EXIT_ENVIRONMENT;
            }
        },
        None => None,
    };
    let mut sink = io::sink();
    let output: &mut dyn IoWrite = if mode == OutputMode::None {
        &mut sink
    } else if let Some(file) = file.as_mut() {
        file
    } else {
        stdout
    };

    let prepared = match prepare_run(engine, &args, prompt).await {
        Ok(prepared) => prepared,
        Err(error) => {
            let _ = writeln!(stderr, "cookie run: {:#}", error.error);
            return error.exit_code;
        }
    };
    progress(
        &args,
        stderr,
        &format!(
            "session {} run {} started",
            prepared.session_id, prepared.run_id
        ),
    );

    let outcome = drive_run(engine, &args, mode, output, stderr, prepared, interrupt).await;
    match outcome {
        Ok((session_id, run_id, state, terminal)) => {
            let exit_code = terminal_exit(&terminal, state.cancellation);
            if let Err(error) = write_terminal(
                engine,
                output,
                mode,
                session_id,
                run_id,
                &state,
                TerminalResult {
                    end: terminal,
                    exit_code,
                },
            ) {
                let _ = writeln!(stderr, "cookie run: write terminal output: {error:#}");
                return EXIT_ENVIRONMENT;
            }
            progress(&args, stderr, &format!("run {run_id} finished"));
            exit_code
        }
        Err(error) => {
            let _ = writeln!(
                stderr,
                "cookie run: headless driver failed: {}",
                cookie_agent_protocol::diagnostics::detail(&format!("{error:#}"))
            );
            EXIT_FAILURE
        }
    }
}

struct PreparedRun {
    session_id: SessionId,
    root_session_id: SessionId,
    run_id: RunId,
    receiver: mpsc::Receiver<EventSubscriptionMessage>,
    replay: VecDeque<StoredEvent>,
    cursor: u64,
}

struct PrepareError {
    error: anyhow::Error,
    exit_code: i32,
}

impl PrepareError {
    fn handled(reason: String) -> Self {
        Self {
            error: anyhow!(reason).context("input handled by plugin; no run started"),
            exit_code: 0,
        }
    }

    fn setup(error: impl Into<anyhow::Error>) -> Self {
        Self {
            error: error.into(),
            exit_code: EXIT_ENVIRONMENT,
        }
    }

    fn run(error: impl Into<anyhow::Error>) -> Self {
        Self {
            error: error.into(),
            exit_code: EXIT_FAILURE,
        }
    }
}

async fn prepare_run(
    engine: &Engine,
    args: &RunArgs,
    prompt: String,
) -> Result<PreparedRun, PrepareError> {
    let snapshot = engine
        .runtime_snapshot()
        .map_err(|error| {
            PrepareError::setup(anyhow!(error).context("load runtime snapshot for headless run"))
        })?
        .snapshot;
    let resumed = match args.resume_session {
        Some(session_id) => Some(engine.resume(session_id).await.map_err(|error| {
            PrepareError::setup(anyhow!(error).context("resume headless session"))
        })?),
        None => None,
    };
    let remembered = resumed
        .as_ref()
        .map(|session| engine.session_model_selection(session.session_id))
        .transpose()
        .map_err(|error| PrepareError::setup(anyhow!(error)))?;
    let selection = resolve_selection(
        &snapshot.agents,
        (
            snapshot.default_agent.as_ref(),
            engine.configuration().runtime.agents.default.is_some(),
        ),
        &snapshot.models,
        &snapshot.providers,
        resumed.as_ref(),
        remembered.as_ref(),
        args,
    )
    .map_err(PrepareError::setup)?;
    let session = match resumed {
        Some(session) => session,
        None => engine.create_session(selection.clone()).map_err(|error| {
            PrepareError::setup(anyhow!(error).context("create headless session"))
        })?,
    };
    let root_session_id = session_root_id(&session);
    engine
        .set_permission_mode(
            session.session_id,
            args.permission_mode
                .map_or_else(|| engine.default_permission_mode(), Into::into),
            headless_origin(),
        )
        .await
        .map_err(|error| {
            PrepareError::setup(anyhow!(error).context("set headless permission mode"))
        })?;
    apply_allowed_tools(engine, session.session_id, &args.allowed_tools)
        .await
        .map_err(PrepareError::setup)?;
    apply_exposure(engine, session.session_id, args)
        .await
        .map_err(PrepareError::setup)?;
    let prompt = args.skill.as_ref().map_or(prompt.clone(), |skill| {
        cookie_agent_protocol::encode_skill_submission_with_prompt(
            skill,
            args.skill_args.as_deref().unwrap_or_default(),
            Some(&prompt),
        )
    });
    let cursor = engine
        .get_session(session.session_id)
        .map_err(|error| PrepareError::setup(anyhow!(error).context("reload headless session")))?
        .last_event_seq;
    let (replay, receiver) = engine
        .subscribe(session.session_id, Some(cursor))
        .await
        .map_err(|error| {
            PrepareError::setup(anyhow!(error).context("subscribe to headless session events"))
        })?;
    let run_id = engine
        .start_run(
            RunStartParams {
                reset_fallback: args.model.is_some()
                    || args.variant.is_some()
                    || args.agent.is_some()
                    || args.preset.is_some(),
                session: session.session_id,
                client_run_id: ClientRunId::new(Uuid::now_v7().to_string())
                    .expect("UUID is a valid client run ID"),
                selection,
                content: prompt.into(),
            },
            headless_origin(),
        )
        .await
        .map_err(|error| match error {
            EngineError::InputHandled(reason) => PrepareError::handled(reason),
            error => PrepareError::run(anyhow!(error).context("start headless run")),
        })?
        .run_id;
    Ok(PreparedRun {
        session_id: session.session_id,
        root_session_id,
        run_id,
        receiver,
        replay: replay
            .events
            .into_iter()
            .map(std::sync::Arc::unwrap_or_clone)
            .collect(),
        cursor,
    })
}

fn session_root_id(session: &SessionMeta) -> SessionId {
    match &session.origin {
        SessionOrigin::Root => session.session_id,
        SessionOrigin::Delegated {
            root_session_id, ..
        } => *root_session_id,
    }
}

fn resolve_prompt(args: &RunArgs, stdin: &mut dyn IoRead) -> anyhow::Result<String> {
    match (
        args.positional_prompt.as_deref(),
        args.prompt.as_deref(),
        args.prompt_file.as_deref(),
    ) {
        (Some(prompt), None, None) | (None, Some(prompt), None) => {
            if prompt == "-" {
                // Read below.
            } else {
                return Ok(prompt.to_owned());
            }
        }
        (None, None, Some(path)) if path != Path::new("-") => {
            return std::fs::read_to_string(path)
                .with_context(|| format!("read prompt file {path:?}"));
        }
        (None, None, Some(_)) => {}
        _ => return Err(anyhow!("exactly one prompt source is required")),
    }
    let mut prompt = String::new();
    stdin
        .read_to_string(&mut prompt)
        .context("read prompt from standard input")?;
    Ok(prompt)
}

fn resolve_selection(
    agents: &[cookie_agent_protocol::AgentDescriptor],
    (default_agent, configured): (Option<&AgentId>, bool),
    models: &[AvailableModelDescriptor],
    providers: &[cookie_agent_protocol::ProviderDescriptor],
    resumed: Option<&SessionMeta>,
    remembered: Option<&RunSelection>,
    args: &RunArgs,
) -> anyhow::Result<RunSelection> {
    let previous = remembered.or_else(|| resumed.map(|session| &session.creation_selection));
    let root_session = resumed.is_none_or(|session| matches!(session.origin, SessionOrigin::Root));
    if !root_session && args.agent.is_some() {
        return Err(anyhow!("--agent cannot override a delegated session"));
    }
    let preset_exists = |name: &str| {
        agents
            .iter()
            .any(|agent| agent.preset.as_deref() == Some(name))
    };
    // Explicit flags must name something real; a preset or agent carried over
    // from the session's history falls back best-effort when it is gone.
    let preset = match args.preset.clone() {
        Some(name) if !preset_exists(&name) => {
            return Err(anyhow!("agent preset `{name}` is not available"));
        }
        Some(name) => Some(name),
        None => previous
            .and_then(|selection| selection.preset.clone())
            .filter(|name| preset_exists(name)),
    };
    let find = |agent_id: &AgentId| {
        agents.iter().find(|agent| {
            agent.id == *agent_id
                && agent.preset == preset
                && (agent.runnable_as_root || !root_session)
        })
    };
    let default = cookie_agent_client_state::default_agent_id(default_agent);
    let default_agent = || {
        agents
            .iter()
            .filter(|agent| agent.runnable_as_root && agent.preset == preset)
            .find(|agent| agent.id == default)
            .or_else(|| {
                // A different agent can have different permissions. Only
                // fall back when the default was implicit.
                if configured {
                    return None;
                }
                agents
                    .iter()
                    .find(|agent| agent.runnable_as_root && agent.preset == preset)
            })
    };
    let agent = match &args.agent {
        Some(agent_id) => find(agent_id),
        None => previous
            .and_then(|selection| find(&selection.agent))
            .or_else(default_agent),
    }
    .ok_or_else(|| match &args.agent {
        Some(id) => anyhow!("agent `{id}` is not available for this session"),
        None if configured => anyhow!(
            "default agent `{default}` cannot run here; choose an agent with --agent or change `[agents] default` in config.toml"
        ),
        None => anyhow!(
            "no agent can start this session; open `cookie` and use `/onboard` to set up an agent, \
             or add a root agent under ~/.cookie-agent/agents/"
        ),
    })?;

    // An ACP agent runs on its synthetic model, which no catalog lists: the
    // agent chooses its own model.
    if let Some(acp_model) = agent
        .resolved_fallback
        .first()
        .filter(|selection| cookie_agent_client_state::acp::is_acp_model(selection))
    {
        if args.model.is_some() || args.variant.is_some() {
            return Err(anyhow!(
                "agent `{}` is an ACP agent, which chooses its own model: name it in the agent \
                 document's `models` instead of --model or --variant",
                agent.id
            ));
        }
        return Ok(RunSelection {
            agent: agent.id.clone(),
            model: acp_model.clone(),
            preset,
            acp_runtime: None,
        });
    }

    let base_model = if let Some(model) = &args.model {
        let descriptor = model_descriptor(models, model).ok_or_else(|| {
            match crate::availability::model_unavailable_reason(providers, model) {
                Some(reason) => anyhow!("model `{model}` is not available: {reason}"),
                None => anyhow!("model `{model}` is not available"),
            }
        })?;
        ModelSelection {
            model: model.clone(),
            variant: descriptor.default_variant.clone(),
        }
    } else if args.agent.is_none()
        && args.preset.is_none()
        && let Some(previous) = previous
        && previous.agent == agent.id
        && selection_is_live(models, &previous.model)
    {
        previous.model.clone()
    } else {
        agent
            .resolved_fallback
            .iter()
            .find(|selection| selection_is_live(models, selection))
            .cloned()
            .or_else(|| models.first().map(default_model_selection))
            .ok_or_else(
                || match crate::availability::unusable_configured_providers(providers) {
                    Some(detail) => anyhow!("no live model is available; {detail}"),
                    None => anyhow!("no live model is available"),
                },
            )?
    };
    let mut model = base_model;
    if let Some(variant) = args.variant.as_deref() {
        model.variant = if variant == "base" {
            None
        } else {
            Some(variant.parse::<VariantId>().context("parse --variant")?)
        };
    }
    if !selection_is_live(models, &model) {
        return Err(anyhow!("selected model and variant are not available"));
    }
    Ok(RunSelection {
        agent: agent.id.clone(),
        model,
        preset,
        acp_runtime: None,
    })
}

fn model_descriptor<'a>(
    models: &'a [AvailableModelDescriptor],
    key: &ModelKey,
) -> Option<&'a AvailableModelDescriptor> {
    models.iter().find(|model| &model.key == key)
}

fn default_model_selection(descriptor: &AvailableModelDescriptor) -> ModelSelection {
    ModelSelection {
        model: descriptor.key.clone(),
        variant: descriptor.default_variant.clone(),
    }
}

fn variant_is_valid(descriptor: &AvailableModelDescriptor, variant: Option<&VariantId>) -> bool {
    variant.is_none_or(|variant| {
        descriptor
            .variants
            .iter()
            .any(|candidate| candidate.id == *variant)
    })
}

fn selection_is_live(models: &[AvailableModelDescriptor], selection: &ModelSelection) -> bool {
    model_descriptor(models, &selection.model)
        .is_some_and(|descriptor| variant_is_valid(descriptor, selection.variant.as_ref()))
}

async fn apply_allowed_tools(
    engine: &Engine,
    session_id: SessionId,
    allowed: &[AllowedTool],
) -> anyhow::Result<()> {
    let rules = allowed
        .iter()
        .map(|allowed| (allowed.action(), allowed.resource().to_owned()))
        .collect::<HashSet<_>>();
    for (action, resource) in rules {
        engine
            .set_session_permission(
                session_id,
                &action,
                None,
                WildcardPattern::new(resource).context("parse allowed-tools resource")?,
                PermissionEffect::Allow,
                headless_origin(),
            )
            .await
            .context("apply headless allowed-tools policy")?;
    }
    Ok(())
}

/// `--tool-group` and `--skill-state`, over the session's own choices (a
/// resumed session's included).
async fn apply_exposure(
    engine: &Engine,
    session_id: SessionId,
    args: &RunArgs,
) -> anyhow::Result<()> {
    if args.tool_groups.is_empty() && args.skill_states.is_empty() {
        return Ok(());
    }
    let mut exposure = engine
        .get_session_tools(session_id)
        .context("read the session's tool groups")?
        .exposure;
    for group in &args.tool_groups {
        exposure
            .tool_groups
            .retain(|rule| rule.selector != group.selector);
        exposure
            .tool_groups
            .push(cookie_agent_protocol::ToolGroupRule {
                selector: group.selector.clone(),
                state: group.state,
                from_project: false,
            });
    }
    for skill in &args.skill_states {
        exposure.skills.retain(|rule| rule.skill != skill.skill);
        exposure.skills.push(cookie_agent_protocol::SkillRule {
            skill: skill.skill.clone(),
            state: skill.state,
            from_project: false,
        });
    }
    engine
        .set_session_tools(session_id, exposure, headless_origin())
        .await
        .context("apply --tool-group and --skill-state")?;
    Ok(())
}

/// Why a headless run declines an agent's question to the user.
const HEADLESS_QUESTION_REASON: &str = "a headless `cookie run` has no one to answer";

fn headless_origin() -> cookie_agent_protocol::EventOrigin {
    cookie_agent_protocol::EventOrigin::new("client:headless")
        .expect("static event origin is valid")
}

async fn drive_run<F>(
    engine: &Engine,
    args: &RunArgs,
    mode: OutputMode,
    output: &mut dyn IoWrite,
    stderr: &mut dyn IoWrite,
    mut prepared: PreparedRun,
    interrupt: F,
) -> anyhow::Result<(SessionId, RunId, DriverState, RunEnd)>
where
    F: Future<Output = ()>,
{
    let mut state = DriverState::new(
        RunWatch::new(prepared.session_id, prepared.run_id),
        prepared.cursor,
    );
    let mut approvals = tokio::time::interval(Duration::from_millis(25));
    approvals.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let timeout = tokio::time::sleep(Duration::from_secs(args.timeout));
    tokio::pin!(timeout);
    tokio::pin!(interrupt);
    let display = RunDisplay { args, mode };

    loop {
        drain_tool_output(&mut state, mode, args.verbose, output)?;
        if let Some(event) = prepared.replay.pop_front() {
            match accept_event(&mut state, event) {
                AcceptedEvent::Duplicate => continue,
                AcceptedEvent::Event(event) => {
                    if let Some(terminal) = process_event(
                        engine,
                        &display,
                        output,
                        stderr,
                        prepared.run_id,
                        &mut state,
                        *event,
                    )
                    .await?
                    {
                        drain_tool_output(&mut state, mode, args.verbose, output)?;
                        return Ok((prepared.session_id, prepared.run_id, state, terminal));
                    }
                    continue;
                }
            }
        }

        tokio::select! {
            message = prepared.receiver.recv() => {
                match message {
                    Some(EventSubscriptionMessage::Event { event }) => {
                        prepared.replay.push_back(std::sync::Arc::unwrap_or_clone(event));
                    }
                    // Headless output is built from durable events only.
                    Some(EventSubscriptionMessage::Transient { .. }) => {}
                    Some(EventSubscriptionMessage::Gap { .. }) | None => {
                        state.event_recoveries = state.event_recoveries.saturating_add(1);
                        recover_events(engine, &mut prepared, state.cursor).await?;
                    }
                    // A revert refuses a running session, so this run's own
                    // events are never cut; resume from the cut regardless.
                    Some(EventSubscriptionMessage::Rewound { through_seq, .. }) => {
                        state.cursor = state.cursor.min(through_seq);
                        state.event_recoveries = state.event_recoveries.saturating_add(1);
                        recover_events(engine, &mut prepared, state.cursor).await?;
                    }
                }
            }
            _ = approvals.tick(), if !state.cancellation_requested => {
                if engine.decline_unattended_questions(
                    prepared.root_session_id,
                    HEADLESS_QUESTION_REASON,
                ) > 0 {
                    progress(args, stderr, "declined the agent's question: no one is here to answer");
                }
                if reject_escalated(engine, prepared.root_session_id, &mut state).await? {
                    progress(args, stderr, "escalated approval rejected; cancelling run");
                    request_cancel(
                        engine,
                        prepared.run_id,
                        CancellationCause::Permission,
                        &mut state,
                    ).await?;
                }
            }
            () = &mut timeout, if !state.cancellation_requested => {
                progress(args, stderr, "timeout reached; cancelling run");
                request_cancel(
                    engine,
                    prepared.run_id,
                    CancellationCause::User,
                    &mut state,
                ).await?;
            }
            () = &mut interrupt, if !state.cancellation_requested => {
                progress(args, stderr, "interrupt received; cancelling run");
                request_cancel(
                    engine,
                    prepared.run_id,
                    CancellationCause::User,
                    &mut state,
                ).await?;
            }
        }
    }
}

enum AcceptedEvent {
    Duplicate,
    Event(Box<StoredEvent>),
}

fn accept_event(state: &mut DriverState, event: StoredEvent) -> AcceptedEvent {
    if event.seq <= state.cursor {
        AcceptedEvent::Duplicate
    } else {
        state.cursor = event.seq;
        AcceptedEvent::Event(Box::new(event))
    }
}

async fn recover_events(
    engine: &Engine,
    prepared: &mut PreparedRun,
    cursor: u64,
) -> anyhow::Result<()> {
    let (replay, receiver) = engine
        .subscribe(prepared.session_id, Some(cursor))
        .await
        .context("recover headless event subscription")?;
    prepared.receiver = receiver;
    prepared.replay = replay
        .events
        .into_iter()
        .map(std::sync::Arc::unwrap_or_clone)
        .collect();
    Ok(())
}

async fn process_event(
    engine: &Engine,
    display: &RunDisplay<'_>,
    output: &mut dyn IoWrite,
    stderr: &mut dyn IoWrite,
    active_run_id: RunId,
    state: &mut DriverState,
    event: StoredEvent,
) -> anyhow::Result<Option<RunEnd>> {
    let note = state.watch.observe(&event);
    if matches!(note, RunNote::Foreign) {
        return Ok(None);
    }
    if display.mode == OutputMode::Json {
        write_json_line(
            output,
            &JsonEvent {
                r#type: "event",
                event: &event,
            },
        )?;
    }
    match note {
        RunNote::ToolStarted(start) if display.args.verbose => {
            if display.mode == OutputMode::Json {
                subscribe_tool_output(engine, start.tool_call_id, state, output)?;
            }
        }
        RunNote::TurnCommitted => {
            if state.watch.turns() >= display.args.max_turns && !state.cancellation_requested {
                progress(display.args, stderr, "turn limit reached; cancelling run");
                request_cancel(engine, active_run_id, CancellationCause::User, state).await?;
            }
        }
        RunNote::AutoApproveRejected if !state.cancellation_requested => {
            state.approval_rejections = state.approval_rejections.saturating_add(1);
            progress(
                display.args,
                stderr,
                "auto-approve(N) rejection; cancelling run",
            );
            request_cancel(engine, active_run_id, CancellationCause::Permission, state).await?;
        }
        RunNote::Finished(end) => {
            let lead = match end.status {
                RunEndStatus::Completed => None,
                RunEndStatus::Failed => Some("cookie run"),
                RunEndStatus::Cancelled => Some("cookie run cancelled"),
                RunEndStatus::Interrupted => Some("cookie run interrupted"),
            };
            if let (Some(lead), Some(reason)) = (lead, &end.reason) {
                writeln!(stderr, "{lead}: {reason}")?;
            }
            return Ok(Some(end));
        }
        RunNote::ToolTerminated { termination, title } => {
            if termination.outcome == cookie_agent_protocol::ToolTerminationOutcome::Failed {
                writeln!(
                    stderr,
                    "cookie tool {}: {}",
                    termination.tool_call_id,
                    cookie_agent_protocol::diagnostics::tool(termination)
                )?;
            }
            if display.args.verbose && display.mode != OutputMode::Json {
                write_tool_summary(stderr, title, termination)?;
            }
        }
        RunNote::InternalAgentFailed { kind, failure } => {
            writeln!(
                stderr,
                "cookie internal agent {kind:?}: {}",
                cookie_agent_protocol::diagnostics::internal(failure)
            )?;
        }
        RunNote::InternalAgentFallback {
            kind,
            from,
            to,
            attempts,
            failure,
        } => {
            writeln!(
                stderr,
                "cookie {}",
                cookie_agent_protocol::diagnostics::internal_fallback(
                    kind, from, to, attempts, failure
                )
            )?;
        }
        RunNote::ModelFallback { from, error } => {
            writeln!(
                stderr,
                "cookie model {} fallback: {}",
                from.selection.model,
                cookie_agent_protocol::diagnostics::model(error)
            )?;
        }
        RunNote::Diagnostic {
            source,
            kind,
            message,
        } => {
            let subject = cookie_agent_protocol::diagnostic_subject(source, kind)
                .map_or_else(String::new, |subject| format!(" {subject}"));
            writeln!(
                stderr,
                "cookie{subject}: {}",
                cookie_agent_protocol::diagnostics::detail(message)
            )?;
        }
        _ => {}
    }
    Ok(None)
}

async fn request_cancel(
    engine: &Engine,
    run_id: RunId,
    cause: CancellationCause,
    state: &mut DriverState,
) -> anyhow::Result<()> {
    state.cancellation_requested = true;
    match engine.cancel_run(run_id, headless_origin()).await {
        Ok(result) => {
            if result.cancelled {
                state.cancellation = Some(cause);
            }
            Ok(())
        }
        Err(EngineError::MissingRun(missing)) if missing == run_id => Ok(()),
        Err(error) => Err(anyhow!(error).context("cancel headless run")),
    }
}

async fn reject_escalated(
    engine: &Engine,
    root_session_id: SessionId,
    state: &mut DriverState,
) -> anyhow::Result<bool> {
    let approvals = engine.list_approvals(root_session_id, Some(ApprovalStatus::Escalated))?;
    let mut rejected_any = false;
    for approval in approvals.approvals {
        let approval_id = approval.request.approval_id();
        if !state.rejected.insert(approval_id) {
            continue;
        }
        let wire = serde_json::to_value(&approval.request)?;
        let request_revision = wire["revision"]
            .as_u64()
            .ok_or_else(|| anyhow!("approval revision is unavailable"))?;
        engine
            .approval_respond(
                ApprovalRespondParams {
                    session_rule: None,
                    session: approval.session_id,
                    approval_id,
                    request_revision,
                    operation_fingerprint: approval.request.operation_fingerprint().clone(),
                    client_response_id: ClientResponseId::new(Uuid::now_v7().to_string())
                        .expect("UUID is a valid client response ID"),
                    decision: ApprovalUserDecision::Reject,
                    feedback: None,

                    agent_option: None,
                },
                headless_origin(),
            )
            .await
            .context("reject escalated headless approval")?;
        state.approval_rejections = state.approval_rejections.saturating_add(1);
        rejected_any = true;
    }
    Ok(rejected_any)
}

fn subscribe_tool_output(
    engine: &Engine,
    call_id: ToolCallId,
    state: &mut DriverState,
    output: &mut dyn IoWrite,
) -> anyhow::Result<()> {
    for stream in engine.tool_output_streams(call_id).unwrap_or_default() {
        if let Some((snapshot, receiver)) = engine.subscribe_tool_output(call_id, stream) {
            for delta in snapshot.chunks {
                write_tool_delta(output, &delta)?;
            }
            state.tool_outputs.push(receiver);
        }
    }
    Ok(())
}

fn drain_tool_output(
    state: &mut DriverState,
    mode: OutputMode,
    verbose: bool,
    output: &mut dyn IoWrite,
) -> anyhow::Result<()> {
    if !verbose || mode != OutputMode::Json {
        return Ok(());
    }
    let mut retained = Vec::with_capacity(state.tool_outputs.len());
    for mut receiver in state.tool_outputs.drain(..) {
        loop {
            match receiver.try_recv() {
                Ok(OutputMessage::Delta(delta)) => write_tool_delta(output, &delta)?,
                Ok(OutputMessage::Gap(gap)) => write_tool_gap(output, &gap)?,
                Err(mpsc::error::TryRecvError::Empty) => {
                    retained.push(receiver);
                    break;
                }
                Err(mpsc::error::TryRecvError::Disconnected) => break,
            }
        }
    }
    state.tool_outputs = retained;
    Ok(())
}

fn write_tool_delta(output: &mut dyn IoWrite, delta: &OutputDelta) -> anyhow::Result<()> {
    write_json_line(
        output,
        &JsonToolOutput {
            r#type: "tool_output",
            call_id: delta.call_id,
            stream: delta.stream.clone(),
            byte_offset: delta.byte_offset,
            data: &delta.data,
        },
    )
}

fn write_tool_gap(output: &mut dyn IoWrite, gap: &OutputGap) -> anyhow::Result<()> {
    write_json_line(
        output,
        &JsonToolOutputGap {
            r#type: "tool_output_gap",
            call_id: gap.call_id,
            stream: gap.stream.clone(),
            next_offset: gap.next_offset,
        },
    )
}

fn terminal_exit(end: &RunEnd, cancellation: Option<CancellationCause>) -> i32 {
    match end.status {
        RunEndStatus::Completed => 0,
        RunEndStatus::Failed => EXIT_FAILURE,
        RunEndStatus::Cancelled if cancellation == Some(CancellationCause::Permission) => {
            EXIT_PERMISSION
        }
        RunEndStatus::Cancelled | RunEndStatus::Interrupted => EXIT_CANCELLED,
    }
}

fn write_terminal(
    engine: &Engine,
    output: &mut dyn IoWrite,
    mode: OutputMode,
    session_id: SessionId,
    run_id: RunId,
    state: &DriverState,
    result: TerminalResult,
) -> anyhow::Result<()> {
    let TerminalResult {
        end: terminal,
        exit_code,
    } = result;
    // A silent reply prints nothing (`docs/site/specs/silent-replies.md`).
    if mode == OutputMode::Text
        && !terminal.silent
        && let Some(text) = &terminal.final_text
    {
        output.write_all(text.as_bytes())?;
        output.write_all(b"\n")?;
    }
    if mode == OutputMode::Json {
        let usage = engine
            .session_usage(session_id)
            .context("load headless usage summary")?
            .usage;
        write_json_line(
            output,
            &JsonSummary {
                r#type: "summary",
                session_id,
                run_id,
                status: terminal.status.into(),
                exit_code,
                turns: state.watch.turns(),
                approval_rejections: state.approval_rejections,
                event_recoveries: state.event_recoveries,
                cancellation: state.cancellation,
                final_text: terminal.final_text,
                silent: terminal.silent,
                error: terminal.reason,
                usage,
            },
        )?;
    }
    output.flush()?;
    Ok(())
}

/// Lines of a call's display text a verbose text run prints under its title.
const MAX_TOOL_SUMMARY_LINES: usize = 8;

/// A verbose text run's account of one finished call: its title and how it
/// ended, then the head of its result's display as text (the daemon's text
/// fallback of each block), indented.
fn write_tool_summary(
    stderr: &mut dyn IoWrite,
    title: Option<String>,
    termination: &cookie_agent_protocol::ToolCallTermination,
) -> anyhow::Result<()> {
    use cookie_agent_protocol::ToolTerminationOutcome;
    let title = title
        .or_else(|| {
            termination
                .result
                .as_ref()
                .map(|result| result.title.to_string())
        })
        .unwrap_or_else(|| termination.tool_call_id.to_string());
    let outcome = match termination.outcome {
        ToolTerminationOutcome::Completed => "",
        ToolTerminationOutcome::Failed => " (failed)",
        ToolTerminationOutcome::Cancelled => " (cancelled)",
        ToolTerminationOutcome::Interrupted => " (interrupted)",
    };
    writeln!(stderr, "cookie run: tool {title}{outcome}")?;
    let text = termination
        .result
        .as_ref()
        .map(|result| cookie_agent_protocol::display_text(&result.display))
        .unwrap_or_default();
    let lines = text.lines().collect::<Vec<_>>();
    for line in lines.iter().take(MAX_TOOL_SUMMARY_LINES) {
        writeln!(stderr, "    {line}")?;
    }
    if lines.len() > MAX_TOOL_SUMMARY_LINES {
        writeln!(
            stderr,
            "    … {} more lines",
            lines.len() - MAX_TOOL_SUMMARY_LINES
        )?;
    }
    Ok(())
}

fn progress(args: &RunArgs, stderr: &mut dyn IoWrite, message: &str) {
    if args.verbose {
        let _ = writeln!(stderr, "cookie run: {message}");
    }
}

fn write_json_line(writer: &mut dyn IoWrite, value: &impl Serialize) -> anyhow::Result<()> {
    serde_json::to_writer(&mut *writer, value)?;
    writer.write_all(b"\n")?;
    writer.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use cookie_agent_protocol::EventPayload;

    use super::*;

    fn run_args(extra: &[&str]) -> RunArgs {
        use clap::{Args as _, FromArgMatches as _};
        let command = RunArgs::augment_args(clap::Command::new("run"));
        let matches = command
            .try_get_matches_from(["run"].iter().chain(extra).chain(&["hello"]))
            .expect("arguments parse");
        RunArgs::from_arg_matches(&matches).expect("run arguments")
    }

    fn acp_agent() -> cookie_agent_protocol::AgentDescriptor {
        let model: ModelKey = "acp/codex".parse().expect("model key");
        cookie_agent_protocol::AgentDescriptor {
            official: false,
            official_version: None,
            unavailable: None,
            id: AgentId::new("codex").expect("agent ID"),
            preset: None,
            description: "Codex".to_owned(),
            mode: cookie_agent_protocol::AgentMode::All,
            enabled: true,
            runnable_as_root: true,
            resolved_fallback: vec![ModelSelection {
                model,
                variant: None,
            }],
            delegation_targets: Vec::new(),
            runtime: None,
            runtimes: Vec::new(),
            unset_models: Vec::new(),
        }
    }

    #[test]
    fn an_acp_agent_runs_on_its_own_model_without_a_provider() {
        let agents = [acp_agent()];
        let selection = resolve_selection(
            &agents,
            (None, false),
            &[],
            &[],
            None,
            None,
            &run_args(&["-a", "codex"]),
        )
        .expect("selected");
        assert_eq!(selection.agent.as_str(), "codex");
        assert_eq!(selection.model.model.to_string(), "acp/codex");
        let refused = resolve_selection(
            &agents,
            (None, false),
            &[],
            &[],
            None,
            None,
            &run_args(&["-a", "codex", "-m", "anthropic/claude"]),
        )
        .expect_err("--model is refused");
        assert!(
            refused.to_string().contains("chooses its own model"),
            "{refused}"
        );
    }

    #[test]
    fn cursor_suppresses_duplicates_and_accepts_persisted_sequence_gaps() {
        let session_id = SessionId::new_v7();
        let event = |seq| StoredEvent {
            engine_version: None,
            origin: None,
            session_id,
            run_id: None,
            seq,
            timestamp: "2026-01-01T00:00:00Z".parse().expect("timestamp"),
            payload: EventPayload::UserInputSubmitted {
                content: "cursor test".into(),
                client_input_id: None,
            },
        };
        let mut state = DriverState::new(RunWatch::new(session_id, RunId::new_v7()), 2);
        assert!(matches!(
            accept_event(&mut state, event(2)),
            AcceptedEvent::Duplicate
        ));
        assert!(matches!(
            accept_event(&mut state, event(4)),
            AcceptedEvent::Event(_)
        ));
        assert_eq!(state.cursor, 4);
        assert!(matches!(
            accept_event(&mut state, event(3)),
            AcceptedEvent::Duplicate
        ));
        assert_eq!(state.cursor, 4);
    }

    #[test]
    fn permission_exit_requires_a_confirmed_cancelled_terminal() {
        let cancelled = RunEnd {
            status: RunEndStatus::Cancelled,
            final_text: None,
            silent: false,
            reason: None,
        };
        let interrupted = RunEnd {
            status: RunEndStatus::Interrupted,
            final_text: None,
            silent: false,
            reason: None,
        };
        assert_eq!(
            terminal_exit(&cancelled, Some(CancellationCause::Permission)),
            EXIT_PERMISSION
        );
        assert_eq!(
            terminal_exit(&interrupted, Some(CancellationCause::Permission)),
            EXIT_CANCELLED
        );
        assert_eq!(terminal_exit(&cancelled, None), EXIT_CANCELLED);
    }
}

//! `cookie cron`: list, show, create, edit, delete, enable, disable, and run
//! a daemon's cron jobs with the `cron.*` methods, so it works against a
//! remote daemon (`docs/site/specs/cron.md` section 12).

use anyhow::Context as _;
use clap::{Args, Subcommand, ValueEnum};
use cookie_agent::run::PermissionModeArg;
use cookie_agent_client_state::cron::{
    self as cron, CronDraft, CronDraftTarget, bare_template, update_changes_anything,
};
use cookie_agent_client_state::job_model::{DefaultModels, JobModels};
use cookie_agent_protocol::{
    CronActor, CronJob, CronJobId, CronTarget, CronUpdateParams, ProducerDeliveryMode, ProjectInfo,
    ProjectName, SessionGetParams, SessionId, SessionOrigin,
};
use cookie_agent_protocol_transport::Client;
use jiff::{Timestamp, tz::TimeZone};

use super::memory::MemoryIo;

#[derive(Debug, PartialEq, Eq, Subcommand)]
pub(crate) enum CronCommand {
    /// List the jobs: id, title, schedule, next fire, target, state, and
    /// the last fire's outcome.
    List,
    /// Show a job: its details, its prompt, and its history.
    Show {
        #[arg(value_parser = parse_job_id)]
        id: CronJobId,
    },
    /// Create a job that fires a prompt into a session (`--session`) or
    /// into a new session per fire (`--agent`).
    Create(CronCreateArgs),
    /// Change a job; only the options given change.
    Edit {
        #[arg(value_parser = parse_job_id)]
        id: CronJobId,
        #[command(flatten)]
        changes: CronEditArgs,
    },
    /// Delete a job; its run sessions stay. Asks first unless `--yes`.
    Rm {
        #[arg(value_parser = parse_job_id)]
        id: CronJobId,
        /// Delete without asking.
        #[arg(long, short)]
        yes: bool,
    },
    /// Enable a job: its next fire is computed from now and its failure
    /// count resets.
    Enable {
        #[arg(value_parser = parse_job_id)]
        id: CronJobId,
    },
    /// Disable a job; it keeps its history.
    Disable {
        #[arg(value_parser = parse_job_id)]
        id: CronJobId,
    },
    /// Fire a job now, as a scheduled fire would. It counts toward neither
    /// its run limit nor its failures.
    Run {
        #[arg(value_parser = parse_job_id)]
        id: CronJobId,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, ValueEnum)]
pub(crate) enum DeliveryArg {
    Steer,
    Queue,
}

impl From<DeliveryArg> for ProducerDeliveryMode {
    fn from(value: DeliveryArg) -> Self {
        match value {
            DeliveryArg::Steer => Self::Steer,
            DeliveryArg::Queue => Self::Queue,
        }
    }
}

#[derive(Debug, PartialEq, Eq, Args)]
#[command(group(
    clap::ArgGroup::new("delivered_into")
        .args(["session", "thread_key"])
        .multiple(true)
))]
pub(crate) struct CronCreateArgs {
    /// The prompt each fire sends.
    #[arg(long)]
    prompt: String,
    /// A five-field cron expression in the daemon host's local time, such
    /// as `0 3 * * *`, or a delay, such as `in 20m`.
    #[arg(long, allow_hyphen_values = true)]
    schedule: String,
    /// A name lists show instead of the prompt's start.
    #[arg(long)]
    name: Option<String>,
    /// Cron schedules only: how many fires the job delivers, a whole
    /// number, 0 or less for no limit; 1 when omitted.
    #[arg(long, value_name = "RUNS", allow_negative_numbers = true)]
    max_runs: Option<String>,
    /// Fire into this session (root or delegated).
    #[arg(
        long,
        value_name = "SESSION_ID",
        conflicts_with = "agent",
        required_unless_present = "agent"
    )]
    session: Option<SessionId>,
    /// In-session jobs and thread keys: `steer` into a running turn or
    /// `queue` after it; `queue` when omitted.
    #[arg(long, value_enum, requires = "delivered_into")]
    delivery: Option<DeliveryArg>,
    /// Start a new session with this agent per fire.
    #[arg(long)]
    agent: Option<String>,
    /// New-session jobs: the model: a model key, `default_model`,
    /// `small_model`, `utility_model`, or an ACP agent's model value.
    #[arg(long, conflicts_with = "session")]
    model: Option<String>,
    /// New-session jobs: how much the sessions think, a level of the model
    /// by name such as `low` or `high`; the model's default level when
    /// omitted.
    #[arg(long, value_name = "LEVEL", conflicts_with = "session")]
    level: Option<String>,
    /// New-session jobs: the run sessions' permission mode;
    /// `auto-approve-n` when omitted.
    #[arg(long, value_enum, conflicts_with = "session")]
    permission_mode: Option<PermissionModeArg>,
    /// New-session jobs: the project the run sessions belong to.
    #[arg(long, value_parser = super::project::parse_project_name, conflicts_with = "session")]
    project: Option<ProjectName>,
    /// New-session jobs: a thread key, a time format of each fire's local
    /// time such as `%Y-%m-%d`; fires with the same key share a session.
    #[arg(long, value_name = "FORMAT", conflicts_with = "session")]
    thread_key: Option<String>,
    /// New-session jobs: instructions each session the job creates gets
    /// once, and again after each compaction.
    #[arg(long, value_name = "TEXT", conflicts_with = "session")]
    thread_prompt: Option<String>,
    /// New-session jobs: what the sessions are called, then " · " and the thread key or
    /// the time; the job's name when not given. At most 96 characters.
    #[arg(long, value_name = "TEXT", conflicts_with = "session")]
    title: Option<String>,
    /// New-session jobs: let the model name each one after its first turn.
    #[arg(long, conflicts_with = "session")]
    title_auto: bool,
    /// Create the job disabled.
    #[arg(long)]
    disabled: bool,
}

#[derive(Debug, Default, PartialEq, Eq, Args)]
pub(crate) struct CronEditArgs {
    /// A new prompt.
    #[arg(long)]
    prompt: Option<String>,
    /// A new schedule: a cron expression or a delay such as `in 20m`.
    #[arg(long, allow_hyphen_values = true)]
    schedule: Option<String>,
    /// A new name; an empty one removes it.
    #[arg(long)]
    name: Option<String>,
    /// A new run limit: a whole number, 0 or less for no limit.
    #[arg(long, value_name = "RUNS", allow_negative_numbers = true)]
    max_runs: Option<String>,
    /// Fire into this session instead.
    #[arg(long, value_name = "SESSION_ID", conflicts_with = "agent")]
    session: Option<SessionId>,
    /// In-session jobs and thread keys: `steer` or `queue`.
    #[arg(long, value_enum)]
    delivery: Option<DeliveryArg>,
    /// Start a new session with this agent per fire instead.
    #[arg(long)]
    agent: Option<String>,
    /// New-session jobs: the model, as `create` takes it; an empty one removes it.
    /// The level stays and lands on the new model's levels.
    #[arg(long)]
    model: Option<String>,
    /// New-session jobs: a level of the model by name, as `create` takes it;
    /// an empty one is the model's default level.
    #[arg(long, value_name = "LEVEL")]
    level: Option<String>,
    /// New-session jobs: the run sessions' permission mode.
    #[arg(long, value_enum)]
    permission_mode: Option<PermissionModeArg>,
    /// New-session jobs: a thread key's time format; an empty one makes
    /// each fire start a session again.
    #[arg(long, value_name = "FORMAT")]
    thread_key: Option<String>,
    /// New-session jobs: the thread prompt; an empty one removes it.
    #[arg(long, value_name = "TEXT")]
    thread_prompt: Option<String>,
    /// New-session jobs: the sessions' title; an empty one gives them the job's name.
    #[arg(long, value_name = "TEXT")]
    title: Option<String>,
    /// New-session jobs: let the model name each one (`--title-auto=false` to
    /// stop).
    #[arg(long, value_name = "BOOL", num_args = 0..=1, default_missing_value = "true")]
    title_auto: Option<bool>,
}

pub(crate) fn parse_job_id(value: &str) -> Result<CronJobId, String> {
    CronJobId::new(value).map_err(|error| format!("`{value}` is not a job id: {error}"))
}

pub(crate) async fn run_cron(url: &str, token: &str, command: CronCommand) -> anyhow::Result<()> {
    use std::io::IsTerminal as _;
    if let CronCommand::Rm { yes: false, .. } = &command {
        anyhow::ensure!(
            std::io::stdin().is_terminal(),
            "cookie cron rm asks before deleting; pass --yes to delete without a terminal"
        );
    }
    let client = Client::connect_websocket_with_token(url, token).await?;
    super::handshake_ready(&client, super::client_identity("cli")).await?;
    run_cron_with(&client, command, &mut super::memory::StdioMemoryIo).await
}

pub(crate) async fn run_cron_with<I: MemoryIo>(
    client: &Client,
    command: CronCommand,
    io: &mut I,
) -> anyhow::Result<()> {
    let zone = TimeZone::system();
    match command {
        CronCommand::List => {
            let listed = client.list_crons().await.context("crons.list failed")?;
            if !listed.firing {
                io.write_line("Firing is off ([cron] enabled = false): jobs do not fire.")?;
            }
            if listed.jobs.is_empty() {
                return io.write_line("No cron jobs.");
            }
            let names = JobNames::of(client, &listed.jobs).await;
            for job in &listed.jobs {
                for line in job_lines(job, &names.target(&job.target), Timestamp::now(), &zone) {
                    io.write_line(&line)?;
                }
            }
            Ok(())
        }
        CronCommand::Show { id } => {
            let job = find_job(client, &id).await?;
            let names = JobNames::of(client, std::slice::from_ref(&job)).await;
            for line in show_lines(&job, &names, Timestamp::now(), &zone) {
                io.write_line(&line)?;
            }
            Ok(())
        }
        CronCommand::Create(args) => {
            let draft = create_draft(client, args).await?;
            let mut params = draft.0.create_params().map_err(anyhow::Error::msg)?;
            if draft.1 {
                params.enabled = Some(false);
            }
            let job = client
                .create_cron(params)
                .await
                .map_err(anyhow::Error::new)?
                .job;
            io.write_line(&format!(
                "Created job {} ({}).",
                job.id,
                cron::job_title(&job)
            ))?;
            next_fire_line(io, &job, &zone)
        }
        CronCommand::Edit { id, changes } => {
            let job = find_job(client, &id).await?;
            let update = edit_update(client, &job, changes, &zone).await?;
            if !update_changes_anything(&update) {
                return io.write_line(&format!("Job {id} is unchanged."));
            }
            let job = client
                .update_cron(update)
                .await
                .map_err(anyhow::Error::new)?
                .job;
            io.write_line(&format!(
                "Updated job {} ({}).",
                job.id,
                cron::job_title(&job)
            ))?;
            next_fire_line(io, &job, &zone)
        }
        CronCommand::Rm { id, yes } => {
            let job = find_job(client, &id).await?;
            let title = cron::job_title(&job);
            if !yes && !io.confirm(&format!("Delete job {id} ({title})? [y/N]"), false)? {
                return io.write_line(&format!("Job {id} was not deleted."));
            }
            client
                .delete_cron(id.clone())
                .await
                .map_err(anyhow::Error::new)?;
            io.write_line(&format!("Deleted job {id} ({title})."))
        }
        CronCommand::Enable { id } => set_enabled(client, id, true, io, &zone).await,
        CronCommand::Disable { id } => set_enabled(client, id, false, io, &zone).await,
        CronCommand::Run { id } => {
            let ran = client
                .run_cron(id.clone())
                .await
                .map_err(anyhow::Error::new)?;
            let fire = ran
                .job
                .history
                .last()
                .map(cron::fire_outcome)
                .unwrap_or_else(|| "fired".to_owned());
            match ran.session {
                Some(session) => {
                    io.write_line(&format!("Ran job {id}: {fire}, in session {session}."))
                }
                None => io.write_line(&format!("Ran job {id}: {fire}.")),
            }
        }
    }
}

async fn set_enabled<I: MemoryIo>(
    client: &Client,
    id: CronJobId,
    enabled: bool,
    io: &mut I,
    zone: &TimeZone,
) -> anyhow::Result<()> {
    let mut update = CronUpdateParams::new(id.clone());
    update.enabled = Some(enabled);
    let job = client
        .update_cron(update)
        .await
        .map_err(anyhow::Error::new)?
        .job;
    let verb = if enabled { "Enabled" } else { "Disabled" };
    io.write_line(&format!("{verb} job {id} ({}).", cron::job_title(&job)))?;
    next_fire_line(io, &job, zone)
}

fn next_fire_line<I: MemoryIo>(io: &mut I, job: &CronJob, zone: &TimeZone) -> anyhow::Result<()> {
    match job.next_fire {
        Some(next) => io.write_line(&format!(
            "Next fire: {} ({}).",
            cron::local_minute(next, zone),
            cron::until(next, Timestamp::now())
        )),
        None => io.write_line(&format!("No next fire: {}.", cron::state_label(job))),
    }
}

/// The job `id`, from `cron.list`.
async fn find_job(client: &Client, id: &CronJobId) -> anyhow::Result<CronJob> {
    client
        .list_crons()
        .await
        .context("crons.list failed")?
        .jobs
        .into_iter()
        .find(|job| job.id == *id)
        .with_context(|| format!("there is no cron job {id}; see `cookie cron list`"))
}

/// The titles of the sessions jobs fire into and were created in, as far
/// as `session.get` finds them, and the projects their new sessions go in,
/// from `project.list` when a job names one.
pub(crate) struct JobNames {
    titles: Vec<(SessionId, String)>,
    projects: Vec<ProjectInfo>,
    catalog: JobCatalog,
}

/// The models, agents, and default-model names a job's model and level are
/// read against, as far as the daemon tells.
#[derive(Default)]
pub(crate) struct JobCatalog {
    models: Vec<cookie_agent_protocol::AvailableModelDescriptor>,
    agents: Vec<cookie_agent_protocol::AgentDescriptor>,
    defaults: Option<DefaultModels>,
}

impl JobCatalog {
    pub(crate) async fn load(client: &Client) -> Self {
        let (models, agents) = match client.runtime_snapshot().await {
            Ok(result) => (result.snapshot.models, result.snapshot.agents),
            Err(_) => (Vec::new(), Vec::new()),
        };
        let defaults = client
            .get_onboarding()
            .await
            .ok()
            .map(|status| DefaultModels::from_status(&status));
        Self {
            models,
            agents,
            defaults,
        }
    }

    pub(crate) fn view(&self) -> JobModels<'_> {
        JobModels {
            models: &self.models,
            agents: &self.agents,
            defaults: self.defaults.as_ref(),
        }
    }
}

/// The effort a level named `level` saves for a job of `agent` on `model`:
/// the middle of its band, none for the default level or no name. Refused,
/// with the model's levels, for a name that is none.
pub(crate) async fn level_effort(
    client: &Client,
    agent: &str,
    model: &str,
    level: &str,
) -> anyhow::Result<Option<i64>> {
    if level.trim().is_empty() {
        return Ok(None);
    }
    let catalog = JobCatalog::load(client).await;
    let levels = catalog.view().levels(agent, model).with_context(|| {
        format!(
            "`{level}` is not a level: no levels are known for {}",
            if model.trim().is_empty() {
                "the agent's own model"
            } else {
                model.trim()
            }
        )
    })?;
    levels.effort_named(level).map_err(anyhow::Error::msg)
}

impl JobNames {
    async fn of(client: &Client, jobs: &[CronJob]) -> Self {
        let mut titles = Vec::new();
        let sessions = jobs.iter().flat_map(|job| {
            let creator = match &job.created_by {
                CronActor::Agent(agent) => Some(agent.session),
                CronActor::User => None,
            };
            job.target.session().into_iter().chain(creator)
        });
        for session in sessions {
            if titles.iter().any(|(known, _)| *known == session) {
                continue;
            }
            if let Ok(got) = client.get_session(SessionGetParams { session }).await
                && let Some(title) = got.session.title
            {
                titles.push((session, title.as_str().to_owned()));
            }
        }
        let names_model = jobs.iter().any(|job| match &job.target {
            CronTarget::New(template) => template.model.is_some(),
            _ => false,
        });
        let catalog = if names_model {
            JobCatalog::load(client).await
        } else {
            JobCatalog::default()
        };
        let names_project = jobs.iter().any(|job| match &job.target {
            CronTarget::New(template) => template.project.is_some(),
            _ => false,
        });
        let projects = if names_project {
            client
                .list_projects()
                .await
                .map(|listed| listed.projects)
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        Self {
            titles,
            projects,
            catalog,
        }
    }

    fn title(&self, session: SessionId) -> Option<String> {
        self.titles
            .iter()
            .find(|(known, _)| *known == session)
            .map(|(_, title)| title.clone())
    }

    fn target(&self, target: &CronTarget) -> String {
        cron::target_label(target, &self.projects, &self.catalog.view(), |session| {
            self.title(session)
        })
    }
}

/// A job in `cookie cron list`: a line of its id, title, and state, then
/// an indented line of its schedule, next fire, target, and last outcome.
pub(crate) fn job_lines(
    job: &CronJob,
    target: &str,
    now: Timestamp,
    zone: &TimeZone,
) -> Vec<String> {
    let mut first = format!("{}  {}", job.id, cron::job_title(job));
    if !job.enabled {
        first.push_str(&format!("  ({})", cron::state_label(job)));
    }
    let next = match job.next_fire {
        Some(next) => format!(
            "next {} ({})",
            cron::local_minute(next, zone),
            cron::until(next, now)
        ),
        None => "no next fire".to_owned(),
    };
    vec![
        first,
        format!(
            "    {} · {next} · {target} · last {}",
            cron::schedule_reading(&job.schedule, job.max_runs, zone),
            cron::last_outcome(job)
        ),
    ]
}

/// `cookie cron show`: the job's details, its prompt, and its history,
/// newest first.
pub(crate) fn show_lines(
    job: &CronJob,
    names: &JobNames,
    now: Timestamp,
    zone: &TimeZone,
) -> Vec<String> {
    let mut lines = vec![cron::job_title(job)];
    lines.extend(
        cron::detail_lines(
            job,
            now,
            zone,
            &names.projects,
            &names.catalog.view(),
            |session| names.title(session),
        )
        .into_iter()
        .map(|detail| match detail.session {
            Some(session) => format!("{}: {} · session {session}", detail.label, detail.value),
            None => format!("{}: {}", detail.label, detail.value),
        }),
    );
    lines.push(String::new());
    lines.extend(job.prompt.lines().map(str::to_owned));
    lines.push(String::new());
    if let cookie_agent_protocol::CronTarget::New(template) = &job.target
        && let Some(thread_prompt) = &template.thread_prompt
    {
        lines.push("Thread prompt:".to_owned());
        lines.extend(thread_prompt.lines().map(|line| format!("  {line}")));
        lines.push(String::new());
    }
    if !job.threads.is_empty() {
        lines.push("Threads:".to_owned());
        for thread in job.threads.iter().rev() {
            lines.push(format!(
                "  {} · session {} · used {}",
                thread.key,
                names
                    .title(thread.session_id)
                    .unwrap_or_else(|| thread.session_id.to_string()),
                cron::local_minute(thread.last_used, zone)
            ));
        }
        lines.push(String::new());
    }
    if job.history.is_empty() {
        lines.push("No fires yet.".to_owned());
    } else {
        lines.push("History:".to_owned());
        for fire in job.history.iter().rev() {
            let mut line = format!(
                "  {}  {}",
                cron::local_minute(fire.fired_at, zone),
                cron::fire_outcome(fire)
            );
            if let Some(thread) = &fire.thread_key {
                line.push_str(&format!(" · thread {thread}"));
            }
            if let Some(session) = fire.session_id {
                line.push_str(&format!(" · session {session}"));
            }
            lines.push(line);
        }
    }
    lines
}

/// Whether `session` is a delegated session.
async fn is_subagent(client: &Client, session: SessionId) -> anyhow::Result<bool> {
    let got = client
        .get_session(SessionGetParams { session })
        .await
        .map_err(anyhow::Error::new)
        .with_context(|| format!("session {session}"))?;
    Ok(matches!(
        got.session.origin,
        SessionOrigin::Delegated { .. }
    ))
}

fn parse_agent(agent: &str) -> anyhow::Result<cookie_agent_protocol::AgentId> {
    agent
        .parse()
        .map_err(|_| anyhow::anyhow!("`{agent}` is not an agent id"))
}

/// The form `cookie cron create` fills, and whether the job starts
/// disabled.
async fn create_draft(client: &Client, args: CronCreateArgs) -> anyhow::Result<(CronDraft, bool)> {
    let mut draft = match (args.session, &args.agent) {
        (Some(session), _) => CronDraft::for_session(session, is_subagent(client, session).await?),
        (None, Some(agent)) => {
            let mut template = bare_template(parse_agent(agent)?);
            if let Some(name) = &args.project {
                template.project = Some(super::project::find_project(client, name).await?.id);
            }
            let mut draft = CronDraft::for_new_session(template);
            draft.model = args.model.unwrap_or_default();
            if let Some(level) = &args.level {
                draft.effort = level_effort(client, &draft.agent, &draft.model, level).await?;
            }
            draft.permission_mode = args.permission_mode.map(Into::into);
            draft.thread_key = args.thread_key.unwrap_or_default();
            draft.thread_prompt = args.thread_prompt.unwrap_or_default();
            draft.title = args.title.unwrap_or_default();
            draft.title_auto = args.title_auto;
            draft
        }
        (None, None) => anyhow::bail!("give --session or --agent"),
    };
    draft.prompt = args.prompt;
    draft.schedule = args.schedule;
    draft.name = args.name.unwrap_or_default();
    draft.max_runs = args.max_runs.unwrap_or_default();
    if let Some(delivery) = args.delivery {
        anyhow::ensure!(
            !draft.target.is_new() || draft.threaded(),
            "--delivery is for a job that fires into a session or has a --thread-key"
        );
        draft.delivery = delivery.into();
    }
    Ok((draft, args.disabled))
}

/// The update `cookie cron edit` sends: the job's form with the options
/// given applied, against the job.
async fn edit_update(
    client: &Client,
    job: &CronJob,
    changes: CronEditArgs,
    zone: &TimeZone,
) -> anyhow::Result<CronUpdateParams> {
    let mut draft = CronDraft::of_job(job, zone);
    if let Some(session) = changes.session {
        draft.target = CronDraftTarget::Session {
            session,
            subagent: is_subagent(client, session).await?,
        };
        draft.title.clear();
        draft.title_auto = false;
    }
    if let Some(agent) = changes.agent {
        if !draft.target.is_new() {
            draft.target = CronDraftTarget::New {
                template: bare_template(parse_agent(&agent)?),
            };
        }
        draft.agent = agent;
    }
    let new = draft.target.is_new();
    if let Some(model) = changes.model {
        anyhow::ensure!(
            new,
            "--model is for a job that starts a new session per fire"
        );
        draft.model = model;
    }
    if let Some(level) = &changes.level {
        anyhow::ensure!(
            new,
            "--level is for a job that starts a new session per fire"
        );
        draft.effort = level_effort(client, &draft.agent, &draft.model, level).await?;
    }
    if let Some(mode) = changes.permission_mode {
        anyhow::ensure!(
            new,
            "--permission-mode is for a job that starts a new session per fire"
        );
        draft.permission_mode = Some(mode.into());
    }
    for (flag, value, field) in [
        ("--thread-key", changes.thread_key, &mut draft.thread_key),
        (
            "--thread-prompt",
            changes.thread_prompt,
            &mut draft.thread_prompt,
        ),
        ("--title", changes.title, &mut draft.title),
    ] {
        if let Some(value) = value {
            anyhow::ensure!(
                new,
                "{flag} is for a job that starts a new session per fire"
            );
            *field = value;
        }
    }
    if let Some(auto) = changes.title_auto {
        anyhow::ensure!(
            new,
            "--title-auto is for a job that starts a new session per fire"
        );
        draft.title_auto = auto;
    }
    if let Some(delivery) = changes.delivery {
        anyhow::ensure!(
            !new || draft.threaded(),
            "--delivery is for a job that fires into a session or has a thread key"
        );
        draft.delivery = delivery.into();
    }
    if let Some(prompt) = changes.prompt {
        draft.prompt = prompt;
    }
    if let Some(schedule) = changes.schedule {
        draft.schedule = schedule;
    }
    if let Some(name) = changes.name {
        draft.name = name;
    }
    if let Some(max_runs) = changes.max_runs {
        draft.max_runs = max_runs;
    }
    draft.update_params(job, zone).map_err(anyhow::Error::msg)
}

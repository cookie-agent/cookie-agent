//! The scoped instruction capability of one prepared coding file operation.
//! Candidate discovery is lexical on the already resolved tool target; only
//! an explicitly selected subset may cause filesystem I/O. Authorization of
//! that subset belongs to the caller, not the runtime.

use std::path::{Component, Path, PathBuf};

use cookie_agent_protocol::{
    SafeDisplayText,
    runtime_protocol::{MAX_AGENT_MD_CANDIDATES, MAX_AGENT_MD_FETCH_PATHS},
};
use cookie_agent_runtime_api::{
    PreparedExecutor, PreparedTool, ToolCompletion, ToolError, ToolExecutionContext,
    context::{AGENT_MD_MAX_BYTES, AgentMdContext, AgentMdError, read_open_agent_md},
};

/// Keep the aggregate candidate list small even in a 256-call prepare batch.
const MAX_CANDIDATE_BYTES: usize = 16 * 1024;

/// Names the verified workspace and candidate set a particular prepared
/// call supplied. Creation neither stats nor opens any instruction file.
pub struct PreparedAgentMd {
    workspace: PathBuf,
    candidates: Vec<SafeDisplayText>,
}

impl PreparedAgentMd {
    /// Derives candidates for a built-in file operation. The caller must
    /// supply the canonical workspace of that operation's runtime instance.
    /// `None` means the tool or target is outside scoped discovery.
    ///
    /// # Errors
    /// A candidate chain which cannot be represented within the wire bounds
    /// fails rather than silently omitting one of its scopes.
    pub fn for_tool(workspace: &Path, prepared: &PreparedTool) -> Result<Option<Self>, ToolError> {
        let Some(target) = prepared.workspace_agent_md_target() else {
            return Ok(None);
        };
        let Ok(requested) = target.requested.strip_prefix(workspace) else {
            return Ok(None);
        };
        // The resolved target is canonical: on Windows a verbatim path
        // (`\\?\D:\…`), which the workspace as spelled does not prefix.
        let canonical_workspace;
        let resolved = match target.resolved.strip_prefix(workspace) {
            Ok(resolved) => resolved,
            Err(_) => {
                canonical_workspace = std::fs::canonicalize(workspace).ok();
                match canonical_workspace
                    .as_deref()
                    .and_then(|workspace| target.resolved.strip_prefix(workspace).ok())
                {
                    Some(resolved) => resolved,
                    None => return Ok(None),
                }
            }
        };
        if legacy_agents_subtree(requested) || legacy_agents_subtree(resolved) {
            return Ok(None);
        }
        let Some(parent) = resolved.parent() else {
            return Ok(None);
        };
        let components = parent.components().collect::<Vec<_>>();
        if components.len() > MAX_AGENT_MD_CANDIDATES {
            return Err(ToolError::resource_limit(
                "too many AGENTS.md candidate scopes",
            ));
        }
        let mut candidates = Vec::new();
        let mut directory = String::new();
        let mut bytes = 0;
        for component in components {
            let Component::Normal(name) = component else {
                return Err(ToolError::unsupported_security(
                    "instruction scope is not a relative directory",
                ));
            };
            let name = name
                .to_str()
                .filter(|name| !name.contains(['\\', ':']))
                .ok_or_else(|| {
                    ToolError::unsupported_security(
                        "instruction directory cannot be represented as a workspace-relative path",
                    )
                })?;
            if !directory.is_empty() {
                directory.push('/');
            }
            directory.push_str(name);
            let candidate = format!("{directory}/AGENTS.md");
            // The file read itself already supplies the most specific body.
            // Compare the resolved target, including explicitly read aliases.
            if target.reading && Path::new(&candidate) == resolved {
                continue;
            }
            bytes += candidate.len();
            if bytes > MAX_CANDIDATE_BYTES {
                return Err(ToolError::resource_limit(
                    "AGENTS.md candidates exceed their total path size limit",
                ));
            }
            let candidate = SafeDisplayText::new(candidate).map_err(|error| {
                ToolError::resource_limit(format!(
                    "AGENTS.md candidate path is not representable: {error}"
                ))
            })?;
            candidates.push(candidate);
        }
        Ok((!candidates.is_empty()).then(|| Self {
            workspace: workspace.to_owned(),
            candidates,
        }))
    }

    /// The workspace-relative candidate paths, outermost first. These say
    /// nothing about what actually exists or may be read.
    #[must_use]
    pub fn candidates(&self) -> &[SafeDisplayText] {
        &self.candidates
    }

    /// Binds an already authorized subset to this prepared operation.
    /// Validate the whole request before opening any file. A selection
    /// reads in candidate order regardless of the order requested.
    ///
    /// # Errors
    /// Refuses an empty or oversized selection, duplicates, and paths that
    /// were not advertised by this call.
    pub fn select(&self, paths: &[SafeDisplayText]) -> Result<AgentMdSelection, ToolError> {
        if paths.is_empty() || paths.len() > MAX_AGENT_MD_FETCH_PATHS {
            return Err(ToolError::execution(format!(
                "select between 1 and {MAX_AGENT_MD_FETCH_PATHS} AGENTS.md candidates"
            )));
        }
        let selected = self
            .candidates
            .iter()
            .filter(|candidate| paths.contains(candidate))
            .cloned()
            .collect::<Vec<_>>();
        if selected.len() != paths.len() {
            return Err(ToolError::execution(
                "paths must be distinct candidates of this prepared call",
            ));
        }
        Ok(AgentMdSelection {
            workspace: self.workspace.clone(),
            paths: selected,
        })
    }
}

/// The selection approved by the caller for one prepared operation. The
/// public API cannot construct it from a free-standing path.
pub struct AgentMdSelection {
    workspace: PathBuf,
    paths: Vec<SafeDisplayText>,
}

impl AgentMdSelection {
    /// Reads the selected files, in scope order. An absent file adds nothing;
    /// oversized files are skipped in full. This performs blocking I/O.
    ///
    /// # Errors
    /// Returns the selected relative path and the reason if a read or its
    /// confinement check fails. An error is not an empty lookup.
    pub fn read(self, max_bytes: u64) -> Result<AgentMdContext, AgentMdError> {
        let mut result = AgentMdContext::default();
        for path in self.paths {
            let relative: PathBuf = path.as_str().split('/').collect();
            let file =
                crate::fs_cap::open_context_file(&self.workspace, &relative).map_err(|source| {
                    AgentMdError {
                        path: PathBuf::from(path.as_str()),
                        source,
                    }
                })?;
            if let Some(file) = file {
                let diagnostic_path = PathBuf::from(path.as_str());
                let read = read_open_agent_md(file, &diagnostic_path, path, max_bytes)?;
                result.entries.extend(read.entries);
                result.skipped.extend(read.skipped);
            }
        }
        Ok(result)
    }
}

fn legacy_agents_subtree(path: &Path) -> bool {
    let mut components = path.components();
    let matches = |part: Option<Component<'_>>, expected: &str| match part {
        Some(Component::Normal(name)) if cfg!(windows) => name
            .to_str()
            .is_some_and(|name| name.eq_ignore_ascii_case(expected)),
        Some(Component::Normal(name)) => name == expected,
        _ => false,
    };
    matches(components.next(), ".cookie-agent") && matches(components.next(), "agents")
}

/// Attaches the local instruction capability to the prepared executor,
/// keeping the engine independent of how a coding provider opens files.
pub(crate) async fn attach(
    workspace: &Path,
    prepared: PreparedTool,
) -> Result<PreparedTool, ToolError> {
    if prepared.workspace_agent_md_target().is_some() {
        let context = PreparedAgentMd::for_tool(workspace, &prepared)?;
        let mut executor = prepared.executor().lock().await;
        let inner = executor
            .take()
            .ok_or_else(|| ToolError::execution("prepared tool lost its executor"))?;
        *executor = Some(Box::new(LocalScopedExecutor { inner, context }));
    }
    Ok(prepared)
}

struct LocalScopedExecutor {
    inner: Box<dyn PreparedExecutor>,
    context: Option<PreparedAgentMd>,
}

#[async_trait::async_trait]
impl PreparedExecutor for LocalScopedExecutor {
    fn has_scoped_agent_md(&self) -> bool {
        true
    }

    fn agent_md_candidates(&self) -> &[SafeDisplayText] {
        self.context
            .as_ref()
            .map_or(&[], PreparedAgentMd::candidates)
    }

    async fn fetch_agent_md(&self, paths: &[SafeDisplayText]) -> Result<AgentMdContext, ToolError> {
        let selected = self
            .context
            .as_ref()
            .ok_or_else(|| ToolError::execution("no scoped candidates for this call"))?
            .select(paths)?;
        crate::blocking(move || selected.read(AGENT_MD_MAX_BYTES).map_err(crate::tool_error)).await
    }

    async fn revalidate(&self) -> Result<(), ToolError> {
        self.inner.revalidate().await
    }

    async fn execute(
        self: Box<Self>,
        ctx: ToolExecutionContext,
    ) -> Result<ToolCompletion, ToolError> {
        self.inner.execute(ctx).await
    }
}

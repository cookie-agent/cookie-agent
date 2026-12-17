//! `list_subagents` (`docs/site/specs/large-sessions.md` section 3.5): a
//! session's direct children, grouped running, idle and archived.

use std::fmt::Write as _;

use cookie_agent_protocol::{NeedsYou, SessionId, SessionTree};
use cookie_agent_runtime_api::text_tools::{LineRequest, MAX_PAGE_BYTES, counted};
use jiff::Timestamp;

use crate::runtime::sessions::archive::ArchiveBlocker;
use crate::runtime::{Engine, EngineError};

/// A group `list_subagents` lists, in the order it lists them.
#[derive(
    Clone,
    Copy,
    Debug,
    Eq,
    PartialEq,
    Hash,
    serde::Deserialize,
    serde::Serialize,
    schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
#[schemars(inline)]
pub enum SubagentGroup {
    Running,
    Idle,
    Archived,
}

impl SubagentGroup {
    const ALL: [Self; 3] = [Self::Running, Self::Idle, Self::Archived];

    const fn title(self) -> &'static str {
        match self {
            Self::Running => "Running",
            Self::Idle => "Idle",
            Self::Archived => "Archived",
        }
    }

    const fn name(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Idle => "idle",
            Self::Archived => "archived",
        }
    }
}

/// One child as its row shows it.
struct Row {
    group: SubagentGroup,
    session: SessionId,
    handle: String,
    agent: String,
    title: Option<String>,
    state: &'static str,
    /// Last activity, or for an archived one when it was archived.
    at: Timestamp,
    children: usize,
}

/// How long ago `then` was, as a row says it: `40s`, `12m`, `5h`, `3d`.
fn ago(now: Timestamp, then: Timestamp) -> String {
    let seconds = now.as_second().saturating_sub(then.as_second()).max(0);
    match seconds {
        0..60 => format!("{seconds}s"),
        60..3_600 => format!("{}m", seconds / 60),
        3_600..86_400 => format!("{}h", seconds / 3_600),
        _ => format!("{}d", seconds / 86_400),
    }
}

impl Engine {
    /// What a child of a session is doing, as `list_subagents` groups it.
    fn subagent_state(&self, tree: &SessionTree) -> (SubagentGroup, &'static str) {
        let meta = &tree.session;
        if meta.archived_at.is_some() {
            return (SubagentGroup::Archived, "archived");
        }
        let id = meta.session_id;
        let needs_you = self.inner.store.get_resident(id).map_or_else(
            || meta.needs_you.clone(),
            |session| session.meta.needs_you.clone(),
        );
        match self.archive_blocker(&[id]) {
            None => (SubagentGroup::Idle, "idle"),
            Some((_, ArchiveBlocker::Waiting)) if needs_you.contains(&NeedsYou::Question) => {
                (SubagentGroup::Running, "waiting for input")
            }
            Some((_, ArchiveBlocker::Waiting)) => (SubagentGroup::Running, "waiting for approval"),
            Some((_, ArchiveBlocker::Queued)) => (SubagentGroup::Running, "queued"),
            Some((_, ArchiveBlocker::Background)) => (SubagentGroup::Running, "background work"),
            Some((_, ArchiveBlocker::Running)) => (SubagentGroup::Running, "running"),
        }
    }

    /// `list_subagents`' result for `session`: its direct children in the
    /// `groups` asked for, each group paged by `request` on its own.
    pub(crate) fn list_subagents_text(
        &self,
        session: SessionId,
        groups: &[SubagentGroup],
        request: LineRequest,
    ) -> Result<String, EngineError> {
        let tree = self.tree(session)?;
        let mut rows = tree
            .children
            .iter()
            .map(|child| {
                let meta = &child.session;
                let (group, state) = self.subagent_state(child);
                Row {
                    group,
                    session: meta.session_id,
                    handle: meta
                        .short_id
                        .clone()
                        .unwrap_or_else(|| meta.session_id.to_string()),
                    agent: meta.creation_selection.agent.to_string(),
                    title: meta.title.as_ref().map(|title| title.as_str().to_owned()),
                    state,
                    at: meta.archived_at.unwrap_or(meta.last_activity),
                    children: child.children.len(),
                }
            })
            .collect::<Vec<_>>();
        // Newest first.
        rows.sort_by_key(|row| std::cmp::Reverse(row.at));
        let count = |group: SubagentGroup| rows.iter().filter(|row| row.group == group).count();
        let now = Timestamp::now();
        let mut output = format!(
            "Subagents of this session: {} running, {} idle, {} archived.\n",
            count(SubagentGroup::Running),
            count(SubagentGroup::Idle),
            count(SubagentGroup::Archived),
        );
        for group in SubagentGroup::ALL {
            let total = count(group);
            if !groups.contains(&group) {
                if group == SubagentGroup::Archived && total > 0 {
                    let _ = write!(
                        output,
                        "\nArchived: {}, not listed; pass status=[\"archived\"] to list them.\n",
                        counted(total, "subagent")
                    );
                }
                continue;
            }
            let _ = write!(output, "\n{} ({total}):\n", group.title());
            if total == 0 {
                output.push_str("none\n");
                continue;
            }
            let window = request.resolve(total);
            if window.offset > total {
                let _ = writeln!(
                    output,
                    "[offset={} is past the last of its {}]",
                    window.offset,
                    counted(total, "row")
                );
                continue;
            }
            let mut shown = window.first_index();
            for (number, row) in rows
                .iter()
                .filter(|row| row.group == group)
                .enumerate()
                .skip(window.first_index())
                .take(window.limit)
            {
                if output.len() > MAX_PAGE_BYTES {
                    break;
                }
                let _ = write!(output, "{}: {} · {}", number + 1, row.handle, row.agent);
                if let Some(ran) = self.last_ran_on(row.session) {
                    let _ = write!(output, " · {ran}");
                }
                if let Some(title) = row.title.as_deref().filter(|title| !title.is_empty()) {
                    let _ = write!(output, " · \"{title}\"");
                }
                if group == SubagentGroup::Archived {
                    let _ = write!(output, " · archived {} ago", ago(now, row.at));
                } else {
                    let _ = write!(
                        output,
                        " · {} · last active {} ago",
                        row.state,
                        ago(now, row.at)
                    );
                }
                if row.children > 0 {
                    let _ = write!(
                        output,
                        " · {} of its own",
                        counted(row.children, "subagent")
                    );
                }
                output.push('\n');
                shown = number + 1;
            }
            if shown < total {
                let _ = writeln!(
                    output,
                    "[{} more {}; continue with offset={}]",
                    total - shown,
                    if total - shown == 1 { "row" } else { "rows" },
                    shown + 1
                );
            }
        }
        output.push_str(
            "\nGive one more work with `send_message(to=\"<session>\", ...)`; an archived one is unarchived first. Read one's latest result with `read_subagent_result(subagent=\"<session>\")`.",
        );
        Ok(output)
    }
}

impl Engine {
    /// The model and level a subagent last ran on, as `model at level`
    /// (`docs/site/specs/delegate-model-effort.md` section 6); `None` for an
    /// ACP agent, which picks its own, or a session that cannot be read.
    fn last_ran_on(&self, session: SessionId) -> Option<String> {
        let selection = self.session_model_selection(session).ok()?.model;
        if selection.model.provider_id().as_str() == cookie_agent_protocol::ACP_MODEL_PROVIDER {
            return None;
        }
        Some(match &selection.variant {
            Some(variant) => format!("{} at {variant}", selection.model),
            None => selection.model.to_string(),
        })
    }
}

impl SubagentGroup {
    /// The groups listed when a call names none.
    pub(crate) const DEFAULT: [Self; 2] = [Self::Running, Self::Idle];

    /// The value a call writes for this group.
    #[must_use]
    pub(crate) const fn as_str(self) -> &'static str {
        self.name()
    }
}

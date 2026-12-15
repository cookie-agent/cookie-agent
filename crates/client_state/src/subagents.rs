//! How both clients show a session's subagents: grouped Running, Idle and
//! Archived (`docs/site/specs/large-sessions.md` section 3.6), and counted
//! for the chips of a collapsed root (`✋ N waiting for you`, `⟳ M running`,
//! `of T`).

use cookie_agent_protocol::{NeedsYou, SessionId, SessionMeta, SessionTree};

use crate::activity::session_waits_on_background_work;

/// A group a parent's subagents show in, in the order they show.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum SubagentGroup {
    /// Running, waiting for the user, queued, or with background work.
    Running,
    Idle,
    /// Packed away; its page offers only Unarchive.
    Archived,
}

impl SubagentGroup {
    /// The groups in the order they show.
    pub const ALL: [Self; 3] = [Self::Running, Self::Idle, Self::Archived];

    /// The group's label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Running => "Running",
            Self::Idle => "Idle",
            Self::Archived => "Archived",
        }
    }

    /// Whether the group shows folded until the user opens it.
    #[must_use]
    pub const fn folded_by_default(self) -> bool {
        !matches!(self, Self::Running)
    }
}

/// The group `meta` shows in.
#[must_use]
pub fn subagent_group(meta: &SessionMeta) -> SubagentGroup {
    if meta.archived_at.is_some() {
        SubagentGroup::Archived
    } else if is_active(meta) {
        SubagentGroup::Running
    } else {
        SubagentGroup::Idle
    }
}

/// Running, waiting for the user, queued, or waiting on background work.
fn is_active(meta: &SessionMeta) -> bool {
    works_itself(meta) || (meta.archived_at.is_none() && !meta.needs_you.is_empty())
}

/// `children` in their groups, each newest activity first; empty groups are
/// left out.
#[must_use]
pub fn grouped_children(children: &[SessionTree]) -> Vec<(SubagentGroup, Vec<&SessionTree>)> {
    SubagentGroup::ALL
        .into_iter()
        .filter_map(|group| {
            let mut members = children
                .iter()
                .filter(|child| subagent_group(&child.session) == group)
                .collect::<Vec<_>>();
            members.sort_by_key(|child| std::cmp::Reverse(child.session.last_activity));
            (!members.is_empty()).then_some((group, members))
        })
        .collect()
}

/// The subagents of a tree its collapsed root's chips count: every session
/// below the root, nested ones too.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ActiveSubagents {
    /// Sessions that themselves wait for the user's approval or answer,
    /// newest activity first.
    pub waiting: Vec<SessionId>,
    /// The other active sessions (running, queued, or waiting on a
    /// background call or another subagent), newest activity first.
    pub running: Vec<SessionId>,
    /// Every session below the root, archived ones included.
    pub total: usize,
}

impl ActiveSubagents {
    /// Whether the root shows no chips.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.waiting.is_empty() && self.running.is_empty()
    }

    /// What clicking the waiting chip opens: the one waiting subagent, when
    /// exactly one waits; otherwise the click expands the root.
    #[must_use]
    pub fn waiting_target(&self) -> Option<SessionId> {
        match self.waiting.as_slice() {
            [only] => Some(*only),
            _ => None,
        }
    }
}

/// What waits for the user in `tree`'s own session, not in a session below
/// it: `needs_you` is inherited from the sessions below, so a kind one of
/// its children reports is the child's.
fn waits_itself(tree: &SessionTree) -> bool {
    let below = tree
        .children
        .iter()
        .flat_map(|child| child.session.needs_you.iter().copied())
        .collect::<Vec<NeedsYou>>();
    tree.session
        .needs_you
        .iter()
        .any(|kind| !below.contains(kind))
}

/// The chip counts of `root`'s tree.
#[must_use]
pub fn active_subagents(root: &SessionTree) -> ActiveSubagents {
    fn walk(tree: &SessionTree, out: &mut Vec<(SessionMeta, bool)>, total: &mut usize) {
        for child in &tree.children {
            *total += 1;
            if child.session.archived_at.is_none() {
                out.push((child.session.clone(), waits_itself(child)));
            }
            walk(child, out, total);
        }
    }
    let mut members = Vec::new();
    let mut total = 0;
    walk(root, &mut members, &mut total);
    members.sort_by_key(|(meta, _)| std::cmp::Reverse(meta.last_activity));
    let mut counts = ActiveSubagents {
        total,
        ..ActiveSubagents::default()
    };
    for (meta, waits) in members {
        if waits {
            counts.waiting.push(meta.session_id);
        } else if works_itself(&meta) {
            counts.running.push(meta.session_id);
        }
    }
    counts
}

/// Whether `meta`'s own session is at work: a run going, queued input, or
/// waiting on a background call or a subagent. A wait for the user it only
/// inherits from below is not its own.
fn works_itself(meta: &SessionMeta) -> bool {
    meta.archived_at.is_none()
        && (meta.status == cookie_agent_protocol::SessionStatus::Running
            || !meta.queue.is_empty()
            || session_waits_on_background_work(meta))
}

#[cfg(test)]
mod tests {
    use cookie_agent_protocol::{
        NeedsYou, SessionId, SessionMeta, SessionStatus, SessionTree, WaitingOn,
    };

    use super::{SubagentGroup, active_subagents, grouped_children, subagent_group};

    fn meta(status: SessionStatus, minute: u8) -> SessionMeta {
        let revision = format!("sha256:{}", "a".repeat(64));
        serde_json::from_value(serde_json::json!({
            "session_id": SessionId::new_v7(),
            "origin": {"type": "root"},
            "short_id": null,
            "cwd_identity": "/workspace",
            "creation_selection": {
                "agent": "worker",
                "model": {"model": "provider/model", "variant": null},
                "preset": null
            },
            "runtime_revision": revision,
            "catalog_revision": revision,
            "provider_state_revision": revision,
            "model_revision": revision,
            "agent_revision": revision,
            "recipe_registry_revision": revision,
            "manifest_revision": revision,
            "title": null,
            "title_updated_seq": 0,
            "last_event_seq": 1,
            "last_activity": format!("2026-12-14T12:{minute:02}:00Z"),
            "status": status,
            "skipped_events": []
        }))
        .expect("session metadata")
    }

    fn tree(session: SessionMeta, children: Vec<SessionTree>) -> SessionTree {
        SessionTree { session, children }
    }

    fn archived(mut meta: SessionMeta) -> SessionMeta {
        meta.archived_at = Some(meta.last_activity);
        meta
    }

    #[test]
    fn children_group_running_idle_archived_newest_first() {
        let running = meta(SessionStatus::Running, 1);
        let mut background = meta(SessionStatus::Idle, 2);
        background.waiting_on = vec![WaitingOn::BackgroundCall];
        let old_idle = meta(SessionStatus::Completed, 3);
        let new_idle = meta(SessionStatus::Completed, 4);
        let packed = archived(meta(SessionStatus::Completed, 5));
        let children = [&running, &background, &old_idle, &new_idle, &packed]
            .into_iter()
            .map(|meta| tree(meta.clone(), Vec::new()))
            .collect::<Vec<_>>();
        let groups = grouped_children(&children)
            .into_iter()
            .map(|(group, members)| {
                (
                    group,
                    members
                        .iter()
                        .map(|child| child.session.session_id)
                        .collect::<Vec<_>>(),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            groups,
            vec![
                (
                    SubagentGroup::Running,
                    vec![background.session_id, running.session_id]
                ),
                (
                    SubagentGroup::Idle,
                    vec![new_idle.session_id, old_idle.session_id]
                ),
                (SubagentGroup::Archived, vec![packed.session_id]),
            ]
        );
        assert_eq!(subagent_group(&packed), SubagentGroup::Archived);
    }

    #[test]
    fn chips_count_nested_subagents_and_inherited_waits_once() {
        // root ─ parent (waits on its child) ─ asker (asks the user)
        //      ├ runner (running)
        //      ├ idle
        //      └ packed (archived, with an archived child)
        let mut asker = meta(SessionStatus::Running, 1);
        asker.needs_you = vec![NeedsYou::Question];
        let mut parent = meta(SessionStatus::Idle, 2);
        parent.waiting_on = vec![WaitingOn::Subagent];
        parent.needs_you = vec![NeedsYou::Question];
        let runner = meta(SessionStatus::Running, 3);
        let idle = meta(SessionStatus::Completed, 4);
        let packed = archived(meta(SessionStatus::Completed, 5));
        let packed_child = archived(meta(SessionStatus::Completed, 5));
        let root = tree(
            meta(SessionStatus::Idle, 6),
            vec![
                tree(parent.clone(), vec![tree(asker.clone(), Vec::new())]),
                tree(runner.clone(), Vec::new()),
                tree(idle, Vec::new()),
                tree(packed, vec![tree(packed_child, Vec::new())]),
            ],
        );
        let counts = active_subagents(&root);
        assert_eq!(counts.waiting, vec![asker.session_id]);
        assert_eq!(counts.running, vec![runner.session_id, parent.session_id]);
        assert_eq!(counts.total, 6);
        assert_eq!(counts.waiting_target(), Some(asker.session_id));
    }

    #[test]
    fn a_parent_asking_itself_counts_beside_its_child() {
        let mut child = meta(SessionStatus::Running, 1);
        child.needs_you = vec![NeedsYou::Question];
        let mut parent = meta(SessionStatus::Running, 2);
        parent.needs_you = vec![NeedsYou::Approval, NeedsYou::Question];
        let root = tree(
            meta(SessionStatus::Idle, 3),
            vec![tree(parent.clone(), vec![tree(child.clone(), Vec::new())])],
        );
        let counts = active_subagents(&root);
        assert_eq!(counts.waiting, vec![parent.session_id, child.session_id]);
        assert!(counts.running.is_empty());
        // Several wait: the chip expands the root instead of opening one.
        assert_eq!(counts.waiting_target(), None);
    }

    #[test]
    fn an_idle_tree_shows_no_chips() {
        let root = tree(
            meta(SessionStatus::Idle, 2),
            vec![tree(meta(SessionStatus::Completed, 1), Vec::new())],
        );
        let counts = active_subagents(&root);
        assert!(counts.is_empty());
        assert_eq!(counts.total, 1);
    }
}

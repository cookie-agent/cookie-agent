//! The subagents nested under their session in the sessions list: which
//! rows a session's tree shows, collapsed or expanded, the title
//! bar's path to a viewed subagent, and the subagent a delegate call
//! started.
//!
//! The open session's row has its tree. Collapsed (the default), it shows
//! the subagents that run or wait on background work, at any depth, and
//! the subagent the page shows, with their inactive ancestors dimmed.
//! Expanded, it shows the whole hierarchy, each parent's idle and archived
//! subagents folded behind their counts. Another root's row counts its
//! active subagents in chips instead, and expanded lists every subagent
//! on one line (the compact chips the user approved on 2026-12-14). A
//! click on the open session's row, or on any row's chevron, switches
//! between the two, and the browser remembers the choice per session.

use std::collections::{HashMap, HashSet};

use cookie_agent_client_state::{
    activity::session_has_live_work,
    rows::session_sort_key,
    subagents::{SubagentGroup, active_subagents, subagent_group},
};
use cookie_agent_protocol::{
    SessionId, SessionMeta, SessionOrigin, SessionStatus, SessionTree, ToolCallId,
};

/// The `localStorage` key of whether `session_id`'s tree is expanded.
pub fn expanded_key(session_id: SessionId) -> String {
    format!("cookie.tree:{session_id}")
}

/// Whether the value stored under [`expanded_key`] expands the tree: only
/// `expanded` does, so a tree starts collapsed.
pub fn expanded_from_storage(stored: Option<&str>) -> bool {
    stored == Some("expanded")
}

/// One row of the tree.
#[derive(Clone, Debug, PartialEq)]
pub struct TreeRow {
    pub session_id: SessionId,
    pub depth: usize,
    /// The agent's name.
    pub agent: String,
    /// What it was asked: the session's title.
    pub task: String,
    /// The short handle the model refers to it by.
    pub handle: Option<String>,
    pub status: SessionStatus,
    /// The timestamp actually used to order this row among its siblings.
    pub sort_time: jiff::Timestamp,
    /// What its mark shows, as a session row's does.
    pub activity: cookie_agent_client_state::activity::SessionActivity,
    pub has_children: bool,
    pub collapsed: bool,
    /// Shown only to place a live or viewed subagent under it: it is not
    /// live or viewed itself, and the tree is collapsed.
    pub dimmed: bool,
    /// Packed away: its page offers only Unarchive.
    pub archived: bool,
    /// The agent of the subagent that delegated it, when a collapsed
    /// root's flat list shows it (`worker ›`); `None` for the root's own.
    pub parent_agent: Option<String>,
}

/// One line of an expanded tree: a session, or the fold its parent's idle
/// and archived subagents sit behind
/// (`docs/site/specs/large-sessions.md` section 3.6).
#[derive(Clone, Debug, PartialEq)]
pub enum TreeItem {
    Session(TreeRow),
    Folded(FoldLine),
}

impl TreeItem {
    pub fn depth(&self) -> usize {
        match self {
            Self::Session(row) => row.depth,
            Self::Folded(fold) => fold.depth,
        }
    }
}

/// A parent's idle and archived subagents, counted on one line that
/// shows or hides them.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FoldLine {
    pub parent: SessionId,
    /// The depth of the subagents it stands for.
    pub depth: usize,
    pub idle: usize,
    pub archived: usize,
    /// Whether they show, after it.
    pub open: bool,
}

/// Which of an expanded tree's groups show.
#[derive(Clone, Copy, Debug)]
pub struct Folds<'a> {
    /// The sessions whose subagents the user folded away.
    pub collapsed: &'a HashSet<SessionId>,
    /// The sessions whose idle and archived subagents the user unfolded.
    pub unfolded: &'a HashSet<SessionId>,
    /// The session the page shows: the group that holds it shows too.
    pub viewed: Option<SessionId>,
}

/// The chips of a collapsed root whose tree has active subagents
/// (`✋ N waiting for you`, `⟳ M running`, `of T`): who each counts, by
/// agent and task, for its hover list.
#[derive(Clone, Debug, PartialEq)]
pub struct RowChips {
    pub waiting: Vec<(SessionId, String)>,
    pub running: Vec<(SessionId, String)>,
    pub total: usize,
    /// What the waiting chip opens: the one subagent waiting, else `None`,
    /// and the chip expands the root.
    pub target: Option<SessionId>,
}

impl RowChips {
    /// `tree`'s chips; `None` with no active subagent.
    pub fn of(tree: &SessionTree) -> Option<Self> {
        let counts = active_subagents(tree);
        if counts.is_empty() {
            return None;
        }
        let labelled = |ids: &[SessionId]| {
            ids.iter()
                .map(|id| (*id, find(tree, *id).map(subagent_label).unwrap_or_default()))
                .collect::<Vec<_>>()
        };
        Some(Self {
            waiting: labelled(&counts.waiting),
            running: labelled(&counts.running),
            total: counts.total,
            target: counts.waiting_target(),
        })
    }
}

/// The metadata and unread hold the sidebar orders and draws its rows by.
/// The viewed tree also has the daemon's announcements since its last read.
#[derive(Clone, Copy, Default)]
pub struct TreeOrder<'a> {
    pub held_unread: Option<SessionId>,
    pub live_metas: Option<&'a HashMap<SessionId, SessionMeta>>,
}

impl TreeOrder<'_> {
    pub(crate) fn live_meta(&self, snapshot: &SessionMeta) -> Option<&SessionMeta> {
        self.live_metas
            .and_then(|metas| metas.get(&snapshot.session_id))
            .filter(|live| live.last_event_seq >= snapshot.last_event_seq)
    }

    fn meta<'a>(&'a self, tree: &'a SessionTree) -> &'a SessionMeta {
        self.live_meta(&tree.session).unwrap_or(&tree.session)
    }

    /// Keep live metadata as the viewed tree becomes a cached row tree,
    /// where it will no longer have the viewed tree's announcements.
    pub fn retain_live_metas(self, tree: &mut SessionTree) {
        if let Some(live) = self.live_meta(&tree.session) {
            tree.session = live.clone();
        }
        for child in &mut tree.children {
            self.retain_live_metas(child);
        }
    }

    fn children<'a>(&'a self, tree: &'a SessionTree) -> Vec<&'a SessionTree> {
        let mut children = tree.children.iter().collect::<Vec<_>>();
        children.sort_by_key(|child| session_sort_key(self.meta(child), self.held_unread));
        children
    }

    fn row(&self, tree: &SessionTree, depth: usize, collapsed: bool, dimmed: bool) -> TreeRow {
        let session = self.meta(tree);
        let (_, std::cmp::Reverse(sort_time)) = session_sort_key(session, self.held_unread);
        TreeRow {
            session_id: session.session_id,
            depth,
            agent: session.creation_selection.agent.to_string(),
            task: task(session),
            handle: session.short_id.clone(),
            status: session.status,
            sort_time,
            activity: cookie_agent_client_state::activity::session_activity(session),
            has_children: !tree.children.is_empty(),
            collapsed,
            dimmed,
            archived: session.archived_at.is_some(),
            parent_agent: None,
        }
    }

    /// The lines of an expanded root's row that is not open (the compact
    /// rows the user approved on 2026-12-14): every subagent of the tree on
    /// one line, flat, each below the root saying who delegated it. The active
    /// ones first (those waiting for the user leading), then the idle and
    /// archived ones behind a fold line, shown when `open`.
    pub fn flat_rows(self, tree: &SessionTree, open: bool) -> Vec<TreeItem> {
        fn walk<'a>(
            tree: &'a SessionTree,
            parent: Option<&'a SessionMeta>,
            out: &mut Vec<(&'a SessionTree, Option<&'a SessionMeta>)>,
        ) {
            for child in &tree.children {
                out.push((child, parent));
                walk(child, Some(&child.session), out);
            }
        }
        let mut members = Vec::new();
        walk(tree, None, &mut members);
        let row = |(member, parent): &(&SessionTree, Option<&SessionMeta>)| {
            let mut row = self.row(member, 1, false, false);
            row.parent_agent = parent.map(|parent| parent.creation_selection.agent.to_string());
            row
        };
        let active = active_subagents(tree);
        let mut rows = active
            .waiting
            .iter()
            .chain(&active.running)
            .filter_map(|id| {
                members
                    .iter()
                    .find(|(member, _)| member.session.session_id == *id)
            })
            .map(|member| TreeItem::Session(row(member)))
            .collect::<Vec<_>>();
        let shown = |group: SubagentGroup| {
            let mut found = members
                .iter()
                .filter(|(member, _)| {
                    let id = member.session.session_id;
                    subagent_group(self.meta(member)) == group
                        && !active.waiting.contains(&id)
                        && !active.running.contains(&id)
                })
                .collect::<Vec<_>>();
            found.sort_by_key(|(member, _)| std::cmp::Reverse(self.meta(member).last_activity));
            found
        };
        // A session waiting for the user only through one below it shows
        // with the idle ones: its waiting child leads the list.
        let idle = shown(SubagentGroup::Idle)
            .into_iter()
            .chain(shown(SubagentGroup::Running))
            .collect::<Vec<_>>();
        let archived = shown(SubagentGroup::Archived);
        if idle.len() + archived.len() == 0 {
            return rows;
        }
        rows.push(TreeItem::Folded(FoldLine {
            parent: tree.session.session_id,
            depth: 1,
            idle: idle.len(),
            archived: archived.len(),
            open,
        }));
        if open {
            rows.extend(
                idle.into_iter()
                    .chain(archived)
                    .map(|member| TreeItem::Session(row(member))),
            );
        }
        rows
    }

    /// The group `tree`'s session shows in among its siblings: Running
    /// when it, or a session below it, is at work or waits for the user,
    /// so a fold never hides active work.
    fn group_of(&self, tree: &SessionTree) -> SubagentGroup {
        fn active_below(order: &TreeOrder<'_>, tree: &SessionTree) -> bool {
            tree.children.iter().any(|child| {
                subagent_group(order.meta(child)) == SubagentGroup::Running
                    || active_below(order, child)
            })
        }
        match subagent_group(self.meta(tree)) {
            SubagentGroup::Idle if active_below(self, tree) => SubagentGroup::Running,
            group => group,
        }
    }

    /// The lines of the expanded `tree`, depth first: each parent's running
    /// subagents, then its idle and archived ones behind a fold line, shown
    /// once unfolded; without the children of the sessions the user
    /// folded.
    pub fn tree_rows(self, tree: &SessionTree, folds: Folds<'_>) -> Vec<TreeItem> {
        let mut rows = Vec::new();
        self.push_rows(tree, 0, folds, &mut rows);
        rows
    }

    fn push_rows(
        &self,
        tree: &SessionTree,
        depth: usize,
        folds: Folds<'_>,
        rows: &mut Vec<TreeItem>,
    ) {
        let parent = tree.session.session_id;
        let folded = folds.collapsed.contains(&parent);
        rows.push(TreeItem::Session(self.row(tree, depth, folded, false)));
        if folded {
            return;
        }
        let children = self.children(tree);
        let group = |wanted: SubagentGroup| {
            children
                .iter()
                .copied()
                .filter(move |child| self.group_of(child) == wanted)
        };
        for child in group(SubagentGroup::Running) {
            self.push_rows(child, depth + 1, folds, rows);
        }
        let idle = group(SubagentGroup::Idle).count();
        let archived = group(SubagentGroup::Archived).count();
        if idle + archived == 0 {
            return;
        }
        let open = folds.unfolded.contains(&parent)
            || folds.viewed.is_some_and(|viewed| {
                group(SubagentGroup::Idle)
                    .chain(group(SubagentGroup::Archived))
                    .any(|child| contains(child, viewed))
            });
        rows.push(TreeItem::Folded(FoldLine {
            parent,
            depth: depth + 1,
            idle,
            archived,
            open,
        }));
        if open {
            for child in group(SubagentGroup::Idle).chain(group(SubagentGroup::Archived)) {
                self.push_rows(child, depth + 1, folds, rows);
            }
        }
    }

    /// The rows of the collapsed `tree`, depth first: the subagents that
    /// run or wait on background work, and `viewed` (the session the page
    /// shows), each under its ancestors, dimmed unless they too qualify.
    /// The root's row is first when anything shows.
    pub fn live_rows(self, tree: &SessionTree, viewed: Option<SessionId>) -> Vec<TreeRow> {
        let mut rows = Vec::new();
        self.push_live(tree, 0, viewed, &mut rows);
        rows
    }

    fn push_live(
        &self,
        tree: &SessionTree,
        depth: usize,
        viewed: Option<SessionId>,
        rows: &mut Vec<TreeRow>,
    ) {
        let mut shown_below = Vec::new();
        for child in self.children(tree) {
            self.push_live(child, depth + 1, viewed, &mut shown_below);
        }
        // The root's own state does not count: its row is the session's.
        let shown_itself = depth > 0
            && (session_has_live_work(self.meta(tree)) || viewed == Some(tree.session.session_id));
        if shown_itself || !shown_below.is_empty() {
            rows.push(self.row(tree, depth, false, !shown_itself && depth > 0));
            rows.extend(shown_below);
        }
    }
}

fn task(session: &SessionMeta) -> String {
    session
        .title
        .as_ref()
        .map_or_else(|| "untitled".to_owned(), ToString::to_string)
}

/// A subagent's name in the title bar: its agent and its task.
pub fn subagent_label(session: &SessionMeta) -> String {
    format!("{}: {}", session.creation_selection.agent, task(session))
}

/// The sessions from `tree`'s root down to `session_id`, both included;
/// empty when the tree does not hold it.
pub fn path(tree: &SessionTree, session_id: SessionId) -> Vec<&SessionMeta> {
    if tree.session.session_id == session_id {
        return vec![&tree.session];
    }
    for child in &tree.children {
        let mut below = path(child, session_id);
        if !below.is_empty() {
            below.insert(0, &tree.session);
            return below;
        }
    }
    Vec::new()
}

/// The subagents `parent` started, by the delegate call that started each.
pub fn delegates_of(tree: &SessionTree, parent: SessionId) -> Vec<(ToolCallId, &SessionMeta)> {
    let mut found = Vec::new();
    collect_delegates(tree, parent, &mut found);
    found
}

fn collect_delegates<'a>(
    tree: &'a SessionTree,
    parent: SessionId,
    found: &mut Vec<(ToolCallId, &'a SessionMeta)>,
) {
    for child in &tree.children {
        if let SessionOrigin::Delegated {
            parent_session_id,
            parent_tool_call_id,
            ..
        } = &child.session.origin
            && *parent_session_id == parent
        {
            found.push((*parent_tool_call_id, &child.session));
        }
        collect_delegates(child, parent, found);
    }
}

/// What a live subagent is doing, as a delegate call's row says it.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Activity {
    /// An agent's question waits for the user's answer.
    WaitingForAnswer,
    WaitingForApproval,
    /// Running a tool call.
    RunningTool,
    /// Its model is answering.
    Thinking,
    /// Between turns while a background call or subagent is still at work.
    WaitingOnBackgroundWork,
}

impl Activity {
    /// What the subagent's session state says it does: a question waiting
    /// for the user outranks an approval, which outranks a running tool,
    /// which outranks the run itself. `None` for a subagent that is not
    /// running.
    pub fn of(
        running: bool,
        tool_running: bool,
        approval_waiting: bool,
        question_waiting: bool,
    ) -> Option<Self> {
        if question_waiting {
            Some(Self::WaitingForAnswer)
        } else if approval_waiting {
            Some(Self::WaitingForApproval)
        } else if tool_running {
            Some(Self::RunningTool)
        } else if running {
            Some(Self::Thinking)
        } else {
            None
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::WaitingForAnswer => "waiting for your answer",
            Self::WaitingForApproval => "waiting for approval",
            Self::RunningTool => "running a tool",
            Self::Thinking => "thinking",
            Self::WaitingOnBackgroundWork => "waiting on background work",
        }
    }
}

/// The metadata of `session_id` in `tree`.
pub fn find(tree: &SessionTree, session_id: SessionId) -> Option<&SessionMeta> {
    if tree.session.session_id == session_id {
        return Some(&tree.session);
    }
    tree.children
        .iter()
        .find_map(|child| find(child, session_id))
}

/// Whether `session_id` is `tree`'s root or one of its descendants.
pub fn contains(tree: &SessionTree, session_id: SessionId) -> bool {
    tree.session.session_id == session_id
        || tree
            .children
            .iter()
            .any(|child| contains(child, session_id))
}

/// Pushes the ID of `tree`'s root and of every descendant onto `ids`.
pub fn collect_session_ids(tree: &SessionTree, ids: &mut Vec<SessionId>) {
    ids.push(tree.session.session_id);
    for child in &tree.children {
        collect_session_ids(child, ids);
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::{HashMap, HashSet};

    use cookie_agent_client_state::activity::SessionActivity;
    use cookie_agent_protocol::{
        HeldReason, Open, SessionId, SessionMeta, SessionStatus, SessionTree, WaitingOn,
    };

    use super::{
        Activity, FoldLine, Folds, RowChips, TreeItem, TreeOrder, TreeRow, collect_session_ids,
        contains, delegates_of, expanded_from_storage, expanded_key, path, subagent_label,
    };

    /// The session rows of `items`, fold lines left out.
    fn sessions(items: Vec<TreeItem>) -> Vec<TreeRow> {
        items
            .into_iter()
            .filter_map(|item| match item {
                TreeItem::Session(row) => Some(row),
                TreeItem::Folded(_) => None,
            })
            .collect()
    }

    /// Every session of `tree`, as unfolded.
    fn every(tree: &SessionTree) -> HashSet<SessionId> {
        let mut ids = Vec::new();
        collect_session_ids(tree, &mut ids);
        ids.into_iter().collect()
    }

    fn folds<'a>(collapsed: &'a HashSet<SessionId>, unfolded: &'a HashSet<SessionId>) -> Folds<'a> {
        Folds {
            collapsed,
            unfolded,
            viewed: None,
        }
    }

    pub(crate) fn meta(agent: &str, status: SessionStatus) -> SessionMeta {
        let mut meta: SessionMeta = serde_json::from_value(serde_json::json!({
            "session_id": SessionId::new_v7(),
            "origin": {"type": "root"},
            "short_id": null,
            "cwd_identity": "/repo",
            "title": null,
            "last_agent_activity": null,
            "creation_selection": {
                "agent": agent,
                "model": {"model": "custom.local/test", "variant": null},
            },
            "runtime_revision": "sha256:1111111111111111111111111111111111111111111111111111111111111111",
            "catalog_revision": "sha256:2222222222222222222222222222222222222222222222222222222222222222",
            "provider_state_revision": "sha256:3333333333333333333333333333333333333333333333333333333333333333",
            "model_revision": "sha256:4444444444444444444444444444444444444444444444444444444444444444",
            "agent_revision": "sha256:5555555555555555555555555555555555555555555555555555555555555555",
            "recipe_registry_revision": "sha256:6666666666666666666666666666666666666666666666666666666666666666",
            "manifest_revision": "sha256:7777777777777777777777777777777777777777777777777777777777777777",
            "title_updated_seq": 0,
            "last_event_seq": 1,
            "last_activity": "2026-10-20T00:00:00Z",
            "status": "idle",
            "skipped_events": [],
        }))
        .expect("session meta");
        meta.status = status;
        meta
    }

    fn node(agent: &str, status: SessionStatus, children: Vec<SessionTree>) -> SessionTree {
        SessionTree {
            session: meta(agent, status),
            children,
        }
    }

    #[test]
    fn rows_follow_the_tree_and_folding_hides_children() {
        let tree = node(
            "primary",
            SessionStatus::Idle,
            vec![node(
                "worker",
                SessionStatus::Running,
                vec![node("helper", SessionStatus::Completed, Vec::new())],
            )],
        );
        let unfolded = every(&tree);
        let rows =
            sessions(TreeOrder::default().tree_rows(&tree, folds(&HashSet::new(), &unfolded)));
        assert_eq!(
            rows.iter()
                .map(|row| (row.depth, row.agent.as_str(), row.task.as_str()))
                .collect::<Vec<_>>(),
            [
                (0, "primary", "untitled"),
                (1, "worker", "untitled"),
                (2, "helper", "untitled"),
            ]
        );
        assert!(rows[1].status == SessionStatus::Running && rows[1].has_children);
        let worker = tree.children[0].session.session_id;
        let folded = sessions(
            TreeOrder::default().tree_rows(&tree, folds(&HashSet::from([worker]), &unfolded)),
        );
        assert_eq!(folded.len(), 2);
        assert!(folded[1].collapsed);
        assert!(contains(
            &tree,
            tree.children[0].children[0].session.session_id
        ));
        assert!(!contains(&tree, SessionId::new_v7()));
    }

    /// The (depth, agent, dimmed) of `rows` below the root.
    fn shown(rows: &[super::TreeRow]) -> Vec<(usize, &str, bool)> {
        rows.iter()
            .filter(|row| row.depth > 0)
            .map(|row| (row.depth, row.agent.as_str(), row.dimmed))
            .collect()
    }

    #[test]
    fn a_collapsed_tree_shows_running_subagents_under_dimmed_ancestors() {
        // primary ─ planner (completed) ─ coder (running)
        //         │                     └ tester (completed)
        //         ├ reviewer (failed)
        //         └ scout (running) ─ reader (completed)
        let tree = node(
            "primary",
            SessionStatus::Idle,
            vec![
                node(
                    "planner",
                    SessionStatus::Completed,
                    vec![
                        node("coder", SessionStatus::Running, Vec::new()),
                        node("tester", SessionStatus::Completed, Vec::new()),
                    ],
                ),
                node("reviewer", SessionStatus::Failed, Vec::new()),
                node(
                    "scout",
                    SessionStatus::Running,
                    vec![node("reader", SessionStatus::Completed, Vec::new())],
                ),
            ],
        );
        let rows = TreeOrder::default().live_rows(&tree, None);
        assert_eq!(rows[0].depth, 0, "the root leads");
        assert_eq!(
            shown(&rows),
            [
                (1, "scout", false),
                (1, "planner", true),
                (2, "coder", false),
            ]
        );
        // The viewed session shows too, though it finished.
        let reviewer = tree.children[1].session.session_id;
        assert_eq!(
            shown(&TreeOrder::default().live_rows(&tree, Some(reviewer))),
            [
                (1, "scout", false),
                (1, "planner", true),
                (2, "coder", false),
                (1, "reviewer", false),
            ]
        );
        // Expanded and unfolded, everything shows and nothing is dimmed;
        // planner is in the running group for its running coder.
        let unfolded = every(&tree);
        assert_eq!(
            shown(&sessions(
                TreeOrder::default().tree_rows(&tree, folds(&HashSet::new(), &unfolded))
            )),
            [
                (1, "scout", false),
                (2, "reader", false),
                (1, "planner", false),
                (2, "coder", false),
                (2, "tester", false),
                (1, "reviewer", false),
            ]
        );
    }

    #[test]
    fn live_child_metadata_and_unread_hold_order_siblings_and_their_timestamps() {
        let at = |seconds| jiff::Timestamp::from_second(seconds).unwrap();
        let mut opened = node("opened", SessionStatus::Completed, Vec::new());
        opened.session.unread = true;
        opened.session.last_incoming_message = Some(at(10));
        opened.session.last_activity = at(60);
        let opened_id = opened.session.session_id;
        let mut active = node("active", SessionStatus::Running, Vec::new());
        active.session.last_incoming_message = Some(at(20));
        active.session.last_activity = at(40);
        let mut history = node("history", SessionStatus::Completed, Vec::new());
        history.session.last_incoming_message = Some(at(30));
        history.session.last_activity = at(80);
        let tree = node(
            "primary",
            SessionStatus::Idle,
            vec![opened, history, active],
        );
        let collapsed = HashSet::new();
        let unfolded = every(&tree);
        let sidebar = |order: TreeOrder<'_>| {
            sessions(order.tree_rows(&tree, folds(&collapsed, &unfolded)))
                .into_iter()
                .filter(|row| row.depth == 1)
                .map(|row| (row.agent, row.sort_time.as_second()))
                .collect::<Vec<_>>()
        };
        let expected =
            |entries: [(&str, i64); 3]| entries.map(|(agent, at)| (agent.to_owned(), at));
        assert_eq!(
            sidebar(TreeOrder::default()),
            expected([("active", 20), ("opened", 10), ("history", 80)])
        );
        // The open goes read on arrival of the live update but holds its
        // priority among its group, not a slot: a newer incoming message
        // can move it. The running one leads its idle siblings.
        let mut read = tree.children[0].session.clone();
        read.unread = false;
        read.last_incoming_message = Some(at(25));
        let live_metas = HashMap::from([(opened_id, read)]);
        let order = TreeOrder {
            held_unread: Some(opened_id),
            live_metas: Some(&live_metas),
        };
        assert_eq!(
            sidebar(order),
            expected([("active", 20), ("opened", 25), ("history", 80)])
        );
        assert_eq!(
            sidebar(TreeOrder {
                held_unread: None,
                ..order
            }),
            expected([("active", 20), ("history", 80), ("opened", 60)])
        );
    }

    #[test]
    fn collapsed_tree_keeps_waiting_subagents_and_dims_inactive_ancestors() {
        let mut held = node("held", SessionStatus::Completed, Vec::new());
        held.session.waiting_on = vec![WaitingOn::BackgroundCall];
        held.session.held = Some(Open::Known(HeldReason::Stopped {}));
        let mut scheduled = node("scheduled", SessionStatus::Completed, Vec::new());
        scheduled.session.waiting_on = vec![WaitingOn::ScheduledJob];
        let tree = node(
            "primary",
            SessionStatus::Completed,
            vec![node(
                "planner",
                SessionStatus::Completed,
                vec![
                    node(
                        "worker",
                        SessionStatus::Completed,
                        vec![node("helper", SessionStatus::Failed, Vec::new())],
                    ),
                    held,
                    scheduled,
                ],
            )],
        );
        let worker = &tree.children[0].children[0];
        let mut waits_on_helper = worker.session.clone();
        waits_on_helper.waiting_on = vec![WaitingOn::Subagent];
        let mut waits_on_call = worker.children[0].session.clone();
        waits_on_call.waiting_on = vec![WaitingOn::BackgroundCall];
        let mut live = HashMap::from([
            (waits_on_helper.session_id, waits_on_helper),
            (waits_on_call.session_id, waits_on_call),
        ]);
        fn order(live: &HashMap<SessionId, SessionMeta>) -> TreeOrder<'_> {
            TreeOrder {
                live_metas: Some(live),
                ..Default::default()
            }
        }
        assert!(TreeOrder::default().live_rows(&tree, None).is_empty());
        let rows = order(&live).live_rows(&tree, None);
        assert_eq!(
            shown(&rows),
            [
                (1, "planner", true),
                (2, "worker", false),
                (3, "helper", false)
            ]
        );
        assert_eq!(
            rows[2].activity,
            SessionActivity::Waiting(vec![WaitingOn::Subagent])
        );
        assert_eq!(
            rows[3].activity,
            SessionActivity::Waiting(vec![WaitingOn::BackgroundCall])
        );
        for meta in live.values_mut() {
            meta.waiting_on.clear();
        }
        assert!(order(&live).live_rows(&tree, None).is_empty());
    }

    #[test]
    fn a_collapsed_tree_with_nothing_running_shows_nothing() {
        let tree = node(
            "primary",
            SessionStatus::Running,
            vec![node(
                "worker",
                SessionStatus::Completed,
                vec![node("helper", SessionStatus::Idle, Vec::new())],
            )],
        );
        assert!(
            TreeOrder::default().live_rows(&tree, None).is_empty(),
            "the root's run does not count"
        );
        assert!(
            TreeOrder::default()
                .live_rows(&tree, Some(tree.session.session_id))
                .is_empty()
        );
        assert!(
            TreeOrder::default()
                .live_rows(&node("primary", SessionStatus::Idle, Vec::new()), None)
                .is_empty()
        );
    }

    #[test]
    fn an_expanded_tree_folds_idle_and_archived_subagents_behind_their_counts() {
        // primary ─ old (completed)
        //         ├ packed (archived)
        //         ├ worker (running)
        //         └ lead (completed) ─ helper (running)
        let mut packed = node("packed", SessionStatus::Completed, Vec::new());
        packed.session.archived_at = Some(packed.session.last_activity);
        let tree = node(
            "primary",
            SessionStatus::Idle,
            vec![
                node("old", SessionStatus::Completed, Vec::new()),
                packed,
                node("worker", SessionStatus::Running, Vec::new()),
                node(
                    "lead",
                    SessionStatus::Completed,
                    vec![node("helper", SessionStatus::Running, Vec::new())],
                ),
            ],
        );
        let root = tree.session.session_id;
        let none = HashSet::new();
        let items = TreeOrder::default().tree_rows(&tree, folds(&none, &none));
        let agents = |items: &[TreeItem]| {
            items
                .iter()
                .map(|item| match item {
                    TreeItem::Session(row) => row.agent.clone(),
                    TreeItem::Folded(fold) => format!("fold {}+{}", fold.idle, fold.archived),
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(
            agents(&items),
            ["primary", "worker", "lead", "helper", "fold 1+1"],
            "a running subagent below an idle one keeps it in view"
        );
        assert_eq!(
            items.last(),
            Some(&TreeItem::Folded(FoldLine {
                parent: root,
                depth: 1,
                idle: 1,
                archived: 1,
                open: false,
            }))
        );
        let unfolded = HashSet::from([root]);
        let items = TreeOrder::default().tree_rows(&tree, folds(&none, &unfolded));
        assert_eq!(
            agents(&items),
            [
                "primary", "worker", "lead", "helper", "fold 1+1", "old", "packed"
            ],
            "idle, then archived"
        );
        assert!(
            sessions(items)
                .iter()
                .any(|row| row.agent == "packed" && row.archived)
        );

        // The viewed session's group shows without being unfolded.
        let old = tree.children[0].session.session_id;
        let items = TreeOrder::default().tree_rows(
            &tree,
            Folds {
                collapsed: &none,
                unfolded: &none,
                viewed: Some(old),
            },
        );
        assert!(matches!(items.last(), Some(TreeItem::Session(row)) if row.agent == "packed"));
    }

    /// root ─ asker (asks the user)
    ///      ├ lead (idle) ─ helper (running)
    ///      ├ done (completed, newer than old)
    ///      ├ old (completed)
    ///      └ packed (archived)
    fn crowd() -> SessionTree {
        let at = |seconds| jiff::Timestamp::from_second(seconds).unwrap();
        let mut asker = node("asker", SessionStatus::Running, Vec::new());
        asker.session.needs_you = vec![cookie_agent_protocol::NeedsYou::Approval];
        let mut done = node("done", SessionStatus::Completed, Vec::new());
        done.session.last_activity = at(50);
        let mut old = node("old", SessionStatus::Completed, Vec::new());
        old.session.last_activity = at(10);
        let mut packed = node("packed", SessionStatus::Completed, Vec::new());
        packed.session.archived_at = Some(at(60));
        node(
            "primary",
            SessionStatus::Completed,
            vec![
                asker,
                node(
                    "lead",
                    SessionStatus::Completed,
                    vec![node("helper", SessionStatus::Running, Vec::new())],
                ),
                old,
                done,
                packed,
            ],
        )
    }

    #[test]
    fn an_expanded_rows_subagents_are_flat_active_first_with_who_delegated_them() {
        let tree = crowd();
        let lines = |items: &[TreeItem]| {
            items
                .iter()
                .map(|item| match item {
                    TreeItem::Session(row) => {
                        assert_eq!(row.depth, 1, "every line is flat");
                        match &row.parent_agent {
                            Some(parent) => format!("{parent} › {}", row.agent),
                            None => row.agent.clone(),
                        }
                    }
                    TreeItem::Folded(fold) => format!("fold {}+{}", fold.idle, fold.archived),
                })
                .collect::<Vec<_>>()
        };
        let folded = TreeOrder::default().flat_rows(&tree, false);
        assert_eq!(lines(&folded), ["asker", "lead › helper", "fold 3+1"]);
        let open = TreeOrder::default().flat_rows(&tree, true);
        assert_eq!(
            lines(&open),
            [
                "asker",
                "lead › helper",
                "fold 3+1",
                "lead",
                "done",
                "old",
                "packed"
            ],
            "idle newest first, then archived"
        );
        assert!(matches!(
            folded.last(),
            Some(TreeItem::Folded(FoldLine { open: false, .. }))
        ));
    }

    #[test]
    fn the_chips_count_the_active_and_open_the_one_waiting() {
        let tree = crowd();
        let asker = tree.children[0].session.session_id;
        let chips = RowChips::of(&tree).expect("active subagents");
        assert_eq!(chips.waiting.len(), 1);
        assert_eq!(chips.running.len(), 1);
        assert_eq!(
            chips.total, 6,
            "nested and archived ones count in the total"
        );
        assert_eq!(chips.target, Some(asker), "the one waiting opens");
        assert_eq!(
            chips.waiting[0].1,
            subagent_label(&tree.children[0].session)
        );

        // Two wait: the chip expands the root instead.
        let mut two = tree.clone();
        two.children[1].children[0].session.needs_you =
            vec![cookie_agent_protocol::NeedsYou::Question];
        let chips = RowChips::of(&two).expect("active subagents");
        assert_eq!((chips.waiting.len(), chips.target), (2, None));

        // Nothing active: no chips.
        let mut quiet = tree;
        quiet.children.clear();
        assert_eq!(RowChips::of(&quiet), None);
    }

    #[test]
    fn a_tree_starts_collapsed_until_expanded_is_stored() {
        assert!(expanded_from_storage(Some("expanded")));
        assert!(!expanded_from_storage(Some("collapsed")));
        assert!(!expanded_from_storage(None));
        let session_id = SessionId::new_v7();
        assert_eq!(
            expanded_key(session_id),
            format!("cookie.tree:{session_id}")
        );
    }

    /// `child` as delegated by `parent`'s call `call`.
    fn delegated(mut child: SessionTree, parent: &SessionTree, call: &str) -> SessionTree {
        child.session.origin = serde_json::from_value(serde_json::json!({
            "type": "delegated",
            "root_session_id": parent.session.session_id,
            "parent_session_id": parent.session.session_id,
            "parent_run_id": uuid::Uuid::now_v7(),
            "parent_tool_call_id": call,
            "invocation_id": uuid::Uuid::now_v7(),
            "depth": 1,
        }))
        .expect("a delegated origin");
        child
    }

    #[test]
    fn the_path_leads_from_the_root_to_a_subagent() {
        let mut tree = node("primary", SessionStatus::Idle, Vec::new());
        let mut worker = node("worker", SessionStatus::Running, Vec::new());
        worker.session.title =
            Some(cookie_agent_protocol::SessionTitle::new("check tests").expect("a title"));
        let helper = node("helper", SessionStatus::Idle, Vec::new());
        let helper_id = helper.session.session_id;
        worker.children.push(helper);
        tree.children.push(worker);
        let labels = path(&tree, helper_id)
            .into_iter()
            .map(|session| session.creation_selection.agent.to_string())
            .collect::<Vec<_>>();
        assert_eq!(labels, ["primary", "worker", "helper"]);
        assert_eq!(
            subagent_label(&tree.children[0].session),
            "worker: check tests"
        );
        assert_eq!(path(&tree, tree.session.session_id).len(), 1);
        assert!(path(&tree, SessionId::new_v7()).is_empty());
    }

    #[test]
    fn a_delegate_call_finds_the_subagent_it_started() {
        let (call_7, call_9) = (
            uuid::Uuid::now_v7().to_string(),
            uuid::Uuid::now_v7().to_string(),
        );
        let mut tree = node("primary", SessionStatus::Idle, Vec::new());
        let child = delegated(
            node("worker", SessionStatus::Running, Vec::new()),
            &tree,
            &call_7,
        );
        let grandchild = delegated(
            node("helper", SessionStatus::Idle, Vec::new()),
            &child,
            &call_9,
        );
        let mut child = child;
        child.children.push(grandchild);
        let child_id = child.session.session_id;
        tree.children.push(child);
        let found = delegates_of(&tree, tree.session.session_id);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].0.to_string(), call_7);
        assert_eq!(found[0].1.session_id, child_id);
        assert_eq!(delegates_of(&tree, child_id)[0].0.to_string(), call_9);
    }

    #[test]
    fn a_question_outranks_an_approval_which_outranks_a_tool_and_thinking() {
        assert_eq!(
            Activity::of(true, true, true, true),
            Some(Activity::WaitingForAnswer)
        );
        assert_eq!(
            Activity::WaitingForAnswer.label(),
            "waiting for your answer"
        );
        assert_eq!(
            Activity::of(true, true, true, false),
            Some(Activity::WaitingForApproval)
        );
        assert_eq!(
            Activity::of(true, true, false, false),
            Some(Activity::RunningTool)
        );
        assert_eq!(
            Activity::of(true, false, false, false),
            Some(Activity::Thinking)
        );
        assert_eq!(Activity::of(false, false, false, false), None);
    }
}

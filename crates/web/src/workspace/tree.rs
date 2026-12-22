//! The subagent tree: which tree the viewed session belongs to, reading it
//! (`session.tree`) when delegations change it, and following its live
//! sessions so their status stays current, as the TUI does. The trees of
//! the other listed roots are read only while their rows show them:
//! expanded, or with subagents running or waiting on background work.

use cookie_agent_client_state::{
    activity::session_has_live_work, rows::is_unread_finished, subscriptions::SubscribeIntent,
};
use cookie_agent_protocol::{
    SessionGetParams, SessionId, SessionMeta, SessionOrigin, SessionStatus, SessionTree,
    SessionTreeParams, WaitingOn,
};
use leptos::{prelude::*, task::spawn_local};

use super::Workspace;
use crate::{
    browser,
    tree::{
        Folds, RowChips, TreeItem, TreeOrder, TreeRow, contains, expanded_from_storage,
        expanded_key,
    },
};

/// A `session.get` locating the opened session's tree. A repeat open of
/// the same transcript uses this attempt until it answers.
#[derive(Clone, Copy)]
pub(super) struct OpeningTree {
    generation: u64,
    pub(super) capture_unread: bool,
}

/// The tree read in flight ([`Workspace::refresh_tree`]).
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct TreeRefresh {
    /// The root of the read in flight.
    in_flight: Option<SessionId>,
    /// Whether the tree changed since that read was sent.
    again: bool,
}

/// The root metadata that tells a row when it might have subagents to
/// show. A waiting subagent is not in the running count, but it keeps
/// its ancestors waiting on `Subagent`. Read the tree to tell which rows
/// to show; a child announcement also invalidates that read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RowTreeHint {
    total: u32,
    running: u32,
    waits_on_subagent: bool,
    /// Something in the tree waits for the user: a subagent's approval or
    /// question counts on its collapsed root's chips.
    needs_you: bool,
}

impl RowTreeHint {
    fn of(session: &SessionMeta) -> Self {
        Self {
            total: session.subagents,
            running: session.running_subagents,
            waits_on_subagent: session.waiting_on.contains(&WaitingOn::Subagent),
            needs_you: !session.needs_you.is_empty(),
        }
    }

    fn shows_tree(self, expanded: bool) -> bool {
        (expanded && self.total > 0)
            || self.running > 0
            || self.waits_on_subagent
            || (self.needs_you && self.total > 0)
    }
}

/// The reads of the tree of a root whose row is not open
/// ([`Workspace::read_row_tree`]).
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct RowTreeRead {
    in_flight: bool,
    /// Whether the tree changed since the read in flight was sent.
    again: bool,
    /// The hint the tree shown was read for; `None` when it may be out
    /// of date.
    read_for: Option<RowTreeHint>,
}

impl Workspace {
    /// Whether `session_id` is in the tree of the viewed session.
    pub(super) fn in_viewed_tree(self, session_id: SessionId) -> bool {
        self.tree_root.get_untracked() == Some(session_id)
            || self
                .tree
                .with_untracked(|tree| tree.as_ref().is_some_and(|tree| contains(tree, session_id)))
    }

    /// The root of the tree a row that is not open shows, when it holds
    /// `session_id`.
    fn row_tree_holding(self, session_id: SessionId) -> Option<SessionId> {
        self.row_trees.with_untracked(|trees| {
            trees
                .iter()
                .find(|(_, tree)| contains(tree, session_id))
                .map(|(root, _)| *root)
        })
    }

    /// The root of `session_id`'s tree: the shown tree's root when it holds
    /// the session, else that of a row's tree that holds it, else the root
    /// its origin in the session list names, else the session itself.
    pub(crate) fn root_of(self, session_id: SessionId) -> SessionId {
        let shown = self.tree.with_untracked(|tree| {
            tree.as_ref()
                .filter(|tree| contains(tree, session_id))
                .map(|tree| tree.session.session_id)
        });
        shown
            .or_else(|| self.row_tree_holding(session_id))
            .unwrap_or_else(|| {
                self.sessions.with_untracked(|sessions| {
                    match sessions
                        .iter()
                        .find(|session| session.session_id == session_id)
                        .map(|session| &session.origin)
                    {
                        Some(SessionOrigin::Delegated {
                            root_session_id, ..
                        }) => *root_session_id,
                        _ => session_id,
                    }
                })
            })
    }

    /// Makes `session_id` the root of the tree the page shows. The tree
    /// its row showed already shows until the daemon answers, and the tree
    /// shown so far goes to its root's row.
    pub(super) fn reroot_tree(self, session_id: SessionId) {
        let previous = self.tree_root.get_untracked();
        if previous != Some(session_id) {
            self.tree_expanded.set(expanded_from_storage(
                browser::load(&expanded_key(session_id)).as_deref(),
            ));
            self.collapsed.set(Default::default());
        }
        let shown = self.tree.get_untracked();
        let from_row = self
            .row_trees
            .with_untracked(|trees| trees.get(&session_id).cloned());
        if let (Some(previous), Some(mut tree)) = (previous, shown)
            && previous != session_id
            && tree.session.session_id == previous
        {
            self.live_metas.with_untracked(|metas| {
                if !metas.is_empty() {
                    TreeOrder {
                        held_unread: None,
                        live_metas: Some(metas),
                    }
                    .retain_live_metas(&mut tree);
                }
            });
            let hint = self.listed(previous).as_ref().map(RowTreeHint::of);
            self.row_tree_reads.update_value(|reads| {
                reads.entry(previous).or_default().read_for = hint;
            });
            self.row_trees.update(|trees| {
                trees.insert(previous, tree);
            });
        }
        self.tree_root.set(Some(session_id));
        // Another tree's subagents' metadata is of no use here.
        self.live_metas.set(std::collections::HashMap::new());
        if let Some(tree) = &from_row {
            self.note_tree(tree);
        }
        self.tree.set(from_row);
        self.refresh_tree();
    }

    /// Finds the tree `session_id` belongs to: the one shown, one a row
    /// shows, a root of the session list, or the root its origin names.
    /// Returns that root, or
    /// `None` while the daemon is asked for it, which records the tree as
    /// viewed once it answers.
    pub(super) fn locate_tree(
        self,
        session_id: SessionId,
        generation: u64,
        capture_unread: bool,
    ) -> Option<SessionId> {
        if self.opening_tree.with_value(Option::is_some) {
            return None;
        }
        if !capture_unread && self.in_viewed_tree(session_id) {
            self.refresh_tree();
            return self.tree_root.get_untracked();
        }
        if let Some(root) = self.row_tree_holding(session_id) {
            self.reroot_tree(root);
            return Some(root);
        }
        let known = self.sessions.with_untracked(|sessions| {
            sessions
                .iter()
                .find(|session| session.session_id == session_id)
                .map(|session| session.origin.clone())
        });
        match known {
            Some(SessionOrigin::Delegated {
                root_session_id, ..
            }) => {
                self.reroot_tree(root_session_id);
                Some(root_session_id)
            }
            Some(_) => {
                self.reroot_tree(session_id);
                Some(session_id)
            }
            None => {
                let Some(client) = self.client() else {
                    return Some(session_id);
                };
                self.opening_tree.set_value(Some(OpeningTree {
                    generation,
                    capture_unread,
                }));
                spawn_local(async move {
                    let answer = client
                        .get_session(SessionGetParams {
                            session: session_id,
                        })
                        .await
                        .ok();
                    let Some(open) = self
                        .opening_tree
                        .try_update_value(|open| {
                            if open.is_some_and(|open| open.generation == generation) {
                                open.take()
                            } else {
                                None
                            }
                        })
                        .flatten()
                    else {
                        return;
                    };
                    let meta = answer.as_ref().map(|result| &result.session);
                    if open.capture_unread && meta.is_some_and(is_unread_finished) {
                        self.held_unread.set(Some(session_id));
                    }
                    let root = match meta.map(|session| &session.origin) {
                        Some(SessionOrigin::Delegated {
                            root_session_id, ..
                        }) => *root_session_id,
                        _ => session_id,
                    };
                    self.reroot_tree(root);
                    self.note_viewed(root);
                    // Read for the session itself while its root was
                    // unknown: the tree's are its root's.
                    if root != session_id {
                        self.refresh_approvals(root);
                        self.load_permission_mode(root);
                    }
                    self.report_presence();
                });
                None
            }
        }
    }

    /// Reads the shown tree again. One read is in flight at a time: a
    /// change meanwhile asks for one more read once it answers, so a burst
    /// of changes costs two reads, and the answer each brings is shown. A
    /// read begun for another root is left to answer for nothing.
    pub(super) fn refresh_tree(self) {
        let (Some(client), Some(root)) = (self.client(), self.tree_root.get_untracked()) else {
            return;
        };
        let in_flight = self
            .tree_refresh
            .try_update_value(|refresh| {
                if refresh.in_flight == Some(root) {
                    refresh.again = true;
                    true
                } else {
                    *refresh = TreeRefresh {
                        in_flight: Some(root),
                        again: false,
                    };
                    false
                }
            })
            .unwrap_or(false);
        if in_flight {
            return;
        }
        spawn_local(async move {
            let result = client
                .session_tree(SessionTreeParams { session: root })
                .await;
            let again = self
                .tree_refresh
                .try_update_value(|refresh| {
                    (refresh.in_flight == Some(root)).then(|| {
                        refresh.in_flight = None;
                        std::mem::take(&mut refresh.again)
                    })
                })
                .flatten();
            let Some(again) = again else {
                return;
            };
            if self.tree_root.get_untracked() != Some(root) {
                return;
            }
            match result {
                Ok(result) => {
                    self.follow_live_sessions(&result.tree);
                    self.note_tree(&result.tree);
                    self.tree.set(Some(result.tree));
                }
                Err(error) => self.status.set(format!(
                    "session tree unavailable: {}",
                    crate::errors::describe(&error)
                )),
            }
            if again {
                self.refresh_tree();
            }
        });
    }

    /// Subscribes the tree's live sessions (idle, running, or waiting on
    /// background work), so their status and titles stay current. The
    /// remaining finished sessions are replayed only when opened. They
    /// share the root's ownership.
    fn follow_live_sessions(self, tree: &SessionTree) {
        let owned = self.owned(tree.session.session_id);
        let mut live = Vec::new();
        collect_live(tree, &mut live);
        for session_id in live {
            if owned {
                self.owned.update_value(|owned| {
                    owned.insert(session_id);
                });
            }
            let classifying = self
                .ownership_classifications
                .with_value(|classifications| classifications.contains_key(&session_id));
            if classifying {
                continue;
            }
            if let Some(subscribe) = self
                .subscriptions
                .try_update_value(|subscriptions| {
                    subscriptions.subscribe(session_id, owned, SubscribeIntent::Follow)
                })
                .flatten()
            {
                self.send_subscribe(subscribe);
            }
        }
    }

    /// Switches the open session's tree between collapsed (only the viewed
    /// subagent; the chips count the rest) and expanded (all of them),
    /// remembered in the browser.
    pub fn toggle_tree(self) {
        let Some(root) = self.tree_root.get_untracked() else {
            return;
        };
        let expanded = !self.tree_expanded.get_untracked();
        if expanded {
            browser::store(&expanded_key(root), "expanded");
        } else {
            browser::forget(&expanded_key(root));
        }
        self.tree_expanded.set(expanded);
    }

    /// Expands the open session's tree; an expanded one stays so.
    pub fn expand_tree(self) {
        if !self.tree_expanded.get_untracked() {
            self.toggle_tree();
        }
    }

    /// The chips of the open session's row: its tree's active subagents,
    /// with their live metadata; `None` with none.
    pub fn open_tree_chips(self) -> Option<RowChips> {
        let mut tree = self.tree.get()?;
        self.with_live_tree_order(|order| order.retain_live_metas(&mut tree));
        RowChips::of(&tree)
    }

    /// The listed session `session_id`, if the list holds it.
    fn listed(self, session_id: SessionId) -> Option<SessionMeta> {
        self.sessions.with_untracked(|sessions| {
            sessions
                .iter()
                .find(|session| session.session_id == session_id)
                .cloned()
        })
    }

    /// Whether the row of `root`, when it is not open, shows its whole
    /// tree, not only the live subagents; the browser remembers it.
    pub fn row_tree_expanded(self, root: SessionId) -> bool {
        self.row_tree_toggled.track();
        expanded_from_storage(browser::load(&expanded_key(root)).as_deref())
    }

    /// Expands or collapses the tree of `root`'s row, when it is not open.
    pub fn toggle_row_tree(self, root: SessionId) {
        if expanded_from_storage(browser::load(&expanded_key(root)).as_deref()) {
            browser::forget(&expanded_key(root));
        } else {
            browser::store(&expanded_key(root), "expanded");
        }
        self.row_tree_toggled.notify();
    }

    /// The row needs a place to show its children even when the root's
    /// wait notification arrives before its updated count.
    pub fn row_may_have_subagents(session: &SessionMeta) -> bool {
        RowTreeHint::of(session).shows_tree(true)
    }

    /// Whether `session`'s row, which is not open, shows subagents:
    /// expanded with any, or if some might be running or waiting.
    fn row_shows_tree(self, session: &SessionMeta, expanded: bool) -> bool {
        self.tree_root.get_untracked() != Some(session.session_id)
            && RowTreeHint::of(session).shows_tree(expanded)
    }

    /// The subagent lines under `session`'s row when it is not open: none
    /// while it is collapsed (its chips count the active ones), else every
    /// subagent on one line, the idle and archived ones behind their
    /// counts ([`TreeOrder::flat_rows`]); none before its tree is read.
    pub fn row_subagent_rows(self, session: &SessionMeta, expanded: bool) -> Vec<TreeItem> {
        // A memo first evaluated while this was the viewed tree must wake
        // when it becomes an ordinary row again, even if no metadata changed.
        self.tree_root.track();
        if !expanded || !self.row_shows_tree(session, expanded) {
            return Vec::new();
        }
        let root = session.session_id;
        let open = self
            .unfolded_groups
            .with(|unfolded| unfolded.contains(&root));
        self.row_trees
            .with(|trees| {
                trees
                    .get(&root)
                    .map(|tree| TreeOrder::default().flat_rows(tree, open))
            })
            .unwrap_or_default()
    }

    /// The chips of `session`'s row when it is not open and its tree has
    /// active subagents, expanded or not; `None` before its tree is read.
    /// [`Self::open_tree_chips`] are the open one's.
    pub fn row_chips(self, session: &SessionMeta, expanded: bool) -> Option<RowChips> {
        self.tree_root.track();
        if !self.row_shows_tree(session, expanded) {
            return None;
        }
        self.row_trees
            .with(|trees| trees.get(&session.session_id).and_then(RowChips::of))
    }

    /// Expands the tree of `root`'s row, which is not open; an expanded
    /// one stays so.
    pub fn expand_row_tree(self, root: SessionId) {
        if !expanded_from_storage(browser::load(&expanded_key(root)).as_deref()) {
            self.toggle_row_tree(root);
        }
    }

    /// Shows or hides `parent`'s idle and archived subagents.
    pub fn toggle_unfolded(self, parent: SessionId) {
        self.unfolded_groups.update(|unfolded| {
            if !unfolded.remove(&parent) {
                unfolded.insert(parent);
            }
        });
    }

    /// Whether `session`'s expanded row shows subagents whose tree is not
    /// read yet; a collapsed one's chips wait for it quietly.
    pub fn row_tree_loading(self, session: &SessionMeta, expanded: bool) -> bool {
        self.tree_root.track();
        expanded
            && self.row_shows_tree(session, expanded)
            && !self
                .row_trees
                .with(|trees| trees.contains_key(&session.session_id))
    }

    /// Reads the tree of `session`'s row when the row shows it and the
    /// tree last read was read for a different hint.
    pub fn want_row_tree(self, session: &SessionMeta, expanded: bool) {
        if !self.row_shows_tree(session, expanded) {
            return;
        }
        let root = session.session_id;
        let current = self.row_tree_reads.with_value(|reads| {
            reads
                .get(&root)
                .is_some_and(|read| read.read_for == Some(RowTreeHint::of(session)))
        }) && self
            .row_trees
            .with_untracked(|trees| trees.contains_key(&root));
        if !current {
            self.read_row_tree(root);
        }
    }

    /// A subagent of `root` changed: its row reads its tree again when it
    /// shows it, else the tree it holds is out of date.
    pub(super) fn refresh_row_tree(self, root: SessionId) {
        if self.tree_root.get_untracked() == Some(root) {
            return;
        }
        let shows = self.listed(root).is_some_and(|session| {
            self.row_shows_tree(
                &session,
                expanded_from_storage(browser::load(&expanded_key(root)).as_deref()),
            )
        });
        if shows {
            self.read_row_tree(root);
        } else {
            self.row_tree_reads.update_value(|reads| {
                if let Some(read) = reads.get_mut(&root) {
                    read.read_for = None;
                }
            });
        }
    }

    /// [`Self::refresh_row_tree`] for every row tree read so far.
    pub(super) fn refresh_row_trees(self) {
        let roots = self
            .row_tree_reads
            .with_value(|reads| reads.keys().copied().collect::<Vec<_>>());
        for root in roots {
            self.refresh_row_tree(root);
        }
    }

    /// Forgets the tree read for a deleted root's row.
    pub(super) fn forget_row_tree(self, root: SessionId) {
        self.row_tree_reads.update_value(|reads| {
            reads.remove(&root);
        });
        if self
            .row_trees
            .with_untracked(|trees| trees.contains_key(&root))
        {
            self.row_trees.update(|trees| {
                trees.remove(&root);
            });
        }
    }

    /// Reads `root`'s tree for its row. One read is in flight per root: a
    /// change meanwhile asks for one more once it answers.
    fn read_row_tree(self, root: SessionId) {
        let Some(client) = self.client() else {
            return;
        };
        let in_flight = self
            .row_tree_reads
            .try_update_value(|reads| {
                let read = reads.entry(root).or_default();
                if read.in_flight {
                    read.again = true;
                    true
                } else {
                    read.in_flight = true;
                    read.again = false;
                    false
                }
            })
            .unwrap_or(true);
        if in_flight {
            return;
        }
        // The hint the read answers for: the root metadata as it is sent.
        let hint = self.listed(root).as_ref().map(RowTreeHint::of);
        spawn_local(async move {
            let result = client
                .session_tree(SessionTreeParams { session: root })
                .await;
            let again = self
                .row_tree_reads
                .try_update_value(|reads| {
                    reads.get_mut(&root).map(|read| {
                        read.in_flight = false;
                        if result.is_ok() {
                            read.read_for = hint;
                        }
                        std::mem::take(&mut read.again)
                    })
                })
                .flatten();
            // Forgotten meanwhile: the root was deleted.
            let Some(again) = again else {
                return;
            };
            match result {
                Ok(result) => {
                    self.row_trees.update(|trees| {
                        trees.insert(root, result.tree);
                    });
                }
                // A tree that cannot be read shows no subagents, rather than
                // loading for ever; the next change reads it again.
                Err(_) => {
                    if let Some(session) = self.listed(root)
                        && self
                            .row_trees
                            .with_untracked(|trees| !trees.contains_key(&root))
                    {
                        self.row_trees.update(|trees| {
                            trees.insert(
                                root,
                                SessionTree {
                                    session,
                                    children: Vec::new(),
                                },
                            );
                        });
                    }
                }
            }
            if again {
                self.read_row_tree(root);
            }
        });
    }

    /// Whether the open session's tree has any subagent: only then does its
    /// root's row offer to fold and unfold the tree.
    pub fn tree_has_subagents(self) -> bool {
        self.tree
            .with(|tree| tree.as_ref().is_some_and(|tree| !tree.children.is_empty()))
    }

    /// Folds or unfolds `session_id`'s subagents.
    pub fn toggle_folded(self, session_id: SessionId) {
        self.collapsed.update(|collapsed| {
            if !collapsed.remove(&session_id) {
                collapsed.insert(session_id);
            }
        });
    }

    /// Reads the current subagent metadata of the viewed tree over its last
    /// snapshot, including waiting changes that carry no new log event.
    pub(crate) fn with_live_tree_order<T>(self, read: impl FnOnce(TreeOrder<'_>) -> T) -> T {
        let held_unread = self.held_unread.get();
        self.live_metas.with(|metas| {
            read(TreeOrder {
                held_unread,
                live_metas: Some(metas),
            })
        })
    }

    /// The subagent rows under the open session's row, its own row
    /// excluded: all of them when the tree is expanded, else only the
    /// viewed one, under its dimmed ancestors; the row's chips count the
    /// active ones.
    pub fn subagent_rows(self) -> Vec<TreeItem> {
        let expanded = self.tree_expanded.get();
        let viewed = self.selected.get();
        let collapsed = self.collapsed.get();
        let unfolded = self.unfolded_groups.get();
        self.tree
            .with(|tree| {
                tree.as_ref().map(|tree| {
                    self.with_live_tree_order(|order| {
                        if expanded {
                            order.tree_rows(
                                tree,
                                Folds {
                                    collapsed: &collapsed,
                                    unfolded: &unfolded,
                                    viewed,
                                },
                            )
                        } else {
                            sessions_of(order.viewed_rows(tree, viewed))
                        }
                    })
                })
            })
            .unwrap_or_default()
            .into_iter()
            .filter(|row| row.depth() > 0)
            .collect()
    }
}

fn sessions_of(rows: Vec<TreeRow>) -> Vec<TreeItem> {
    rows.into_iter().map(TreeItem::Session).collect()
}

/// The live sessions of `tree`; an archived one is never subscribed, and
/// nothing below it is live.
fn collect_live(tree: &SessionTree, sessions: &mut Vec<SessionId>) {
    if tree.session.archived_at.is_some() {
        return;
    }
    if tree.session.status == SessionStatus::Idle || session_has_live_work(&tree.session) {
        sessions.push(tree.session.session_id);
    }
    for child in &tree.children {
        collect_live(child, sessions);
    }
}

#[cfg(test)]
mod tests {
    use super::{RowTreeHint, SessionStatus, WaitingOn};
    use crate::tree::tests::meta;

    #[test]
    fn a_waiting_root_shows_its_collapsed_tree_before_its_count_arrives() {
        let mut root = meta("primary", SessionStatus::Completed);
        root.subagents = 0;
        assert!(!super::Workspace::row_may_have_subagents(&root));
        root.waiting_on.push(WaitingOn::Subagent);
        assert!(super::Workspace::row_may_have_subagents(&root));
        assert!(RowTreeHint::of(&root).shows_tree(false));
    }

    #[test]
    fn an_unopened_collapsed_root_reads_its_tree_when_a_subagent_keeps_it_waiting() {
        let mut root = meta("primary", SessionStatus::Completed);
        root.subagents = 2;
        root.waiting_on = vec![WaitingOn::BackgroundCall];
        let inactive = RowTreeHint::of(&root);
        assert!(!inactive.shows_tree(false));
        assert!(inactive.shows_tree(true));

        root.waiting_on.push(WaitingOn::Subagent);
        let waiting = RowTreeHint::of(&root);
        assert!(waiting.shows_tree(false));
        assert_ne!(
            waiting, inactive,
            "read again, even though the counts did not change"
        );

        root.waiting_on.clear();
        assert_eq!(RowTreeHint::of(&root), inactive);
        root.running_subagents = 1;
        assert!(RowTreeHint::of(&root).shows_tree(false));
    }
}

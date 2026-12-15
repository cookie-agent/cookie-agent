//! The session sidebar: on a screen at least [`SIDEBAR_MIN_WIDTH`] columns
//! wide, a column at the left lists the root sessions (pinned, waiting for
//! the user, then recent) with their marks: `✋` waits for you, `⏳` runs,
//! `●` is unread. A click or Alt+↑/↓ switches; Ctrl+B hides it and shows
//! it again. A root with active subagents gets a chips line under its row,
//! `▸ ✋ 1 waiting · ⠋ 4 running  of 23`, and its active subagents one line
//! each while it is expanded.

use std::collections::{HashMap, HashSet};

use cookie_agent_client_state::subagents::{ActiveSubagents, active_subagents};
use cookie_agent_protocol::{SessionOrigin, SessionTree, WaitingOn};

use super::*;
use crate::ui::pickers::{SessionSearchRow, group_heading, session_search_rows};

/// The narrowest screen that shows the sidebar.
pub(in crate::ui) const SIDEBAR_MIN_WIDTH: u16 = 140;
/// The sidebar's width, its border included.
const SIDEBAR_WIDTH: u16 = 30;
/// The sidebar's key hint, on its last row.
const SIDEBAR_HINT: &str = "alt+↑↓ switch · ctrl+b hide";

/// A chip on a collapsed root's chips line.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::ui) enum SidebarChip {
    /// `✋ N waiting`: opens the one waiting subagent, or expands the root.
    Waiting,
    /// `⠋ M running`: expands the root.
    Running,
}

/// The sidebar's subagent trees: read only for roots whose metadata says
/// subagents are active, never for every root.
#[derive(Default)]
pub(in crate::ui) struct SidebarTrees {
    trees: HashMap<SessionId, SidebarTree>,
    /// Roots whose active subagents the sidebar lists.
    pub(in crate::ui) expanded: HashSet<SessionId>,
}

#[derive(Default)]
struct SidebarTree {
    tree: Option<SessionTree>,
    /// The hint the tree was read for, or is being read for.
    read_for: Option<TreeHint>,
    in_flight: bool,
}

/// What a root's metadata says of its subagents: a change reads its tree
/// again.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::ui) struct TreeHint {
    total: u32,
    running: u32,
    waits_on_subagent: bool,
    needs_you: bool,
}

impl TreeHint {
    pub(in crate::ui) fn of(session: &SessionMeta) -> Self {
        Self {
            total: session.subagents,
            running: session.running_subagents,
            waits_on_subagent: session.waiting_on.contains(&WaitingOn::Subagent),
            needs_you: !session.needs_you.is_empty(),
        }
    }

    /// Whether a subagent runs or waits: a waiting one is not in the
    /// running count, but keeps its ancestors waiting on `Subagent`.
    fn active(self) -> bool {
        self.running > 0 || self.waits_on_subagent
    }
}

impl SidebarTrees {
    /// Installs a cached tree, as its read would (tests and previews).
    #[cfg(test)]
    pub(in crate::ui) fn install(&mut self, root: &SessionMeta, tree: SessionTree) {
        self.trees.insert(
            root.session_id,
            SidebarTree {
                tree: Some(tree),
                read_for: Some(TreeHint::of(root)),
                in_flight: false,
            },
        );
    }

    /// Puts `session` in place in every cached tree that holds it.
    pub(in crate::ui) fn upsert(&mut self, session: &SessionMeta) {
        for cached in self.trees.values_mut() {
            if let Some(node) = cached
                .tree
                .as_mut()
                .and_then(|tree| super::sessions::find_node_mut(tree, session.session_id))
            {
                node.session = session.clone();
            }
        }
    }
}

impl App {
    /// The sidebar's column on a screen of `screen`, while it shows.
    pub(super) fn sidebar_area(&self, screen: Rect) -> Option<Rect> {
        (screen.width >= SIDEBAR_MIN_WIDTH && !self.ux.sidebar_hidden && screen.height > 4).then(
            || {
                Rect::new(
                    screen.x,
                    screen.y,
                    SIDEBAR_WIDTH,
                    screen.height.saturating_sub(1),
                )
            },
        )
    }

    /// Ctrl+B: hides the sidebar, or shows it again.
    pub(super) fn toggle_sidebar(&mut self) {
        self.ux.sidebar_hidden = !self.ux.sidebar_hidden;
        self.status = if self.ux.sidebar_hidden {
            "Sidebar hidden; ctrl+b shows it.".into()
        } else if self.ux.sidebar_order.is_empty() && !self.ux.sidebar_shown {
            format!("The sidebar shows at {SIDEBAR_MIN_WIDTH} columns or more.")
        } else {
            String::new()
        };
    }

    /// Alt+↑/↓: opens the session above or below the viewed one in the
    /// sidebar.
    pub(super) fn switch_sidebar_session(&mut self, down: bool) {
        let order = &self.ux.sidebar_order;
        if order.is_empty() {
            return;
        }
        let viewed = self
            .selected
            .map(|session_id| self.permission_mode_root(session_id));
        let next = match viewed.and_then(|root| order.iter().position(|id| *id == root)) {
            Some(index) if down => (index + 1) % order.len(),
            Some(index) => index.checked_sub(1).unwrap_or(order.len() - 1),
            None => 0,
        };
        let session_id = order[next];
        self.open_session(session_id);
    }

    /// Draws the sidebar into `area`.
    pub(super) fn render_sidebar(&mut self, frame: &mut ratatui::Frame, area: Option<Rect>) {
        self.hit_map.ux.sidebar_rows.clear();
        self.ux.sidebar_shown = area.is_some();
        let Some(area) = area else {
            self.ux.sidebar_order.clear();
            return;
        };
        let theme = &self.theme;
        frame.render_widget(Block::default().style(theme.panel()), area);
        // The border at its right edge.
        let border = Rect::new(area.right().saturating_sub(1), area.y, 1, area.height);
        frame.render_widget(
            Paragraph::new((0..area.height).map(|_| Line::raw("│")).collect::<Vec<_>>())
                .style(theme.panel_border()),
            border,
        );
        let inner = Rect::new(
            area.x.saturating_add(1),
            area.y,
            area.width.saturating_sub(3),
            area.height,
        );
        let width = usize::from(inner.width);
        let now = jiff::Timestamp::now();
        let time_zone = jiff::tz::TimeZone::system();
        let roots = self.sessions.iter().filter(|session| {
            matches!(session.origin, SessionOrigin::Root) && session.archived_at.is_none()
        });
        let rows = session_search_rows(
            roots,
            self.held_unread(),
            "",
            now,
            &time_zone,
            None,
            &self.projects,
        );
        let viewed = self
            .selected
            .map(|session_id| self.permission_mode_root(session_id));
        let mut lines = vec![SidebarLine::Plain(Line::styled(
            "Sessions",
            theme.heading().add_modifier(Modifier::BOLD),
        ))];
        let mut group = None;
        let mut order = Vec::new();
        for row in &rows {
            match row {
                SessionSearchRow::Header { group: next, .. } => {
                    if group.replace(*next) != Some(*next) {
                        lines.push(SidebarLine::Plain(Line::default()));
                        let heading = match next {
                            cookie_agent_client_state::rows::SessionSortGroup::History => "Recent",
                            other => group_heading(*other),
                        };
                        lines.push(SidebarLine::Plain(Line::styled(heading, theme.muted())));
                    }
                }
                SessionSearchRow::Session { session_id, .. } => {
                    let Some(session) = self
                        .sessions
                        .iter()
                        .find(|session| session.session_id == *session_id)
                    else {
                        continue;
                    };
                    order.push(*session_id);
                    lines.push(SidebarLine::Session(
                        *session_id,
                        self.sidebar_row(session, Some(*session_id) == viewed, width, now),
                    ));
                    lines.extend(self.sidebar_subagent_lines(session, width));
                }
            }
        }
        self.want_sidebar_trees(&order);
        self.ux.sidebar_order = order;
        // The last row keeps the key hint.
        let room = usize::from(inner.height.saturating_sub(1));
        for (index, line) in lines.into_iter().take(room).enumerate() {
            let row = Rect::new(
                inner.x,
                inner.y + u16::try_from(index).unwrap_or(u16::MAX),
                inner.width,
                1,
            );
            let hits = &mut self.hit_map.ux;
            let line = match line {
                SidebarLine::Plain(line) => line,
                SidebarLine::Session(session_id, line) => {
                    hits.sidebar_rows.push((row, session_id));
                    line
                }
                SidebarLine::Chips {
                    root,
                    line,
                    targets,
                } => {
                    for (offset, target_width, chip) in targets {
                        let rect =
                            Rect::new(row.x + offset, row.y, target_width, 1).intersection(row);
                        match chip {
                            Some(chip) => hits.sidebar_chips.push((rect, root, chip)),
                            None => hits.sidebar_chevrons.push((rect, root)),
                        }
                    }
                    line
                }
                SidebarLine::Subagent {
                    root,
                    session,
                    line,
                } => {
                    hits.sidebar_subagents.push((row, root, session));
                    line
                }
            };
            frame.render_widget(Paragraph::new(line), row);
        }
        frame.render_widget(
            Paragraph::new(truncate_with_ellipsis(SIDEBAR_HINT, width))
                .style(self.theme.internal()),
            Rect::new(inner.x, inner.bottom().saturating_sub(1), inner.width, 1),
        );
    }

    /// The chips line under `root`'s row while its subagents are active,
    /// and, expanded, one line for each active subagent (waiting ones
    /// first).
    fn sidebar_subagent_lines(&self, root: &SessionMeta, width: usize) -> Vec<SidebarLine> {
        let Some(tree) = self
            .ux
            .sidebar_trees
            .trees
            .get(&root.session_id)
            .and_then(|cached| cached.tree.as_ref())
        else {
            return Vec::new();
        };
        let counts = active_subagents(tree);
        if counts.is_empty() {
            return Vec::new();
        }
        let expanded = self.ux.sidebar_trees.expanded.contains(&root.session_id);
        let mut lines = vec![self.sidebar_chips_line(root.session_id, &counts, expanded, width)];
        if expanded {
            let theme = &self.theme;
            for (session_id, waiting) in counts
                .waiting
                .iter()
                .map(|id| (*id, true))
                .chain(counts.running.iter().map(|id| (*id, false)))
            {
                let Some(node) = super::sessions::find_node(tree, session_id) else {
                    continue;
                };
                let session = &node.session;
                // A subagent another subagent delegated says who did.
                let by = match &session.origin {
                    SessionOrigin::Delegated {
                        parent_session_id, ..
                    } if *parent_session_id != root.session_id => {
                        super::sessions::find_node(tree, *parent_session_id)
                            .map(|parent| format!("{} › ", parent.session.creation_selection.agent))
                            .unwrap_or_default()
                    }
                    _ => String::new(),
                };
                let title = session
                    .title
                    .as_ref()
                    .map_or_else(|| "untitled".to_owned(), ToString::to_string);
                // ✋ takes two columns, the spinner one: pad it to line up.
                let (mark, mark_style, gap) = if waiting {
                    ("✋", theme.warning(), " ")
                } else {
                    (self.sidebar_spinner(), theme.accent(), "  ")
                };
                let text = truncate_with_ellipsis(
                    &format!("{by}{}:{title}", session.creation_selection.agent),
                    width.saturating_sub(5),
                );
                lines.push(SidebarLine::Subagent {
                    root: root.session_id,
                    session: session_id,
                    line: Line::from(vec![
                        Span::raw("  "),
                        Span::styled(mark, mark_style),
                        Span::raw(gap),
                        Span::styled(text, theme.body()),
                    ]),
                });
            }
        }
        lines
    }

    /// The braille spinner frame of the running chip.
    fn sidebar_spinner(&self) -> &'static str {
        ["⠋", "⠙", "⠸", "⠴"][usize::from(self.clock_bucket())]
    }

    /// `▸ ✋ 1 waiting · ⠋ 4 running  of 23`, with as much of it as fits in
    /// `width`: the total goes first, then the chips' words.
    fn sidebar_chips_line(
        &self,
        root: SessionId,
        counts: &ActiveSubagents,
        expanded: bool,
        width: usize,
    ) -> SidebarLine {
        let theme = &self.theme;
        let (waiting, running) = (counts.waiting.len(), counts.running.len());
        let spinner = self.sidebar_spinner();
        let chip = |words: bool| {
            let mut chips = Vec::new();
            if waiting > 0 {
                chips.push((
                    SidebarChip::Waiting,
                    "✋",
                    if words {
                        format!(" {waiting} waiting")
                    } else {
                        format!(" {waiting}")
                    },
                ));
            }
            if running > 0 {
                chips.push((
                    SidebarChip::Running,
                    spinner,
                    if words {
                        format!(" {running} running")
                    } else {
                        format!(" {running}")
                    },
                ));
            }
            chips
        };
        let total = format!("of {}", counts.total);
        let chips_width = |chips: &[(SidebarChip, &str, String)]| {
            chips
                .iter()
                .map(|(_, mark, text)| {
                    UnicodeWidthStr::width(*mark) + UnicodeWidthStr::width(text.as_str())
                })
                .sum::<usize>()
                + 3 * chips.len().saturating_sub(1)
        };
        // The chevron and its space lead.
        let lead = 2;
        let (chips, with_total) = [(true, true), (true, false), (false, true), (false, false)]
            .into_iter()
            .map(|(words, with_total)| (chip(words), with_total))
            .find(|(chips, with_total)| {
                lead + chips_width(chips)
                    + if *with_total {
                        2 + UnicodeWidthStr::width(total.as_str())
                    } else {
                        0
                    }
                    <= width
            })
            .unwrap_or_else(|| (chip(false), false));
        let mut spans = vec![Span::styled(
            if expanded { "▾ " } else { "▸ " },
            theme.muted(),
        )];
        let mut targets = vec![(0u16, 1u16, None)];
        let mut x = lead;
        for (index, (kind, mark, text)) in chips.iter().enumerate() {
            if index > 0 {
                spans.push(Span::styled(" · ", theme.muted()));
                x += 3;
            }
            let style = match kind {
                SidebarChip::Waiting => theme.warning(),
                SidebarChip::Running => theme.accent(),
            };
            let chip_width = UnicodeWidthStr::width(*mark) + UnicodeWidthStr::width(text.as_str());
            spans.push(Span::styled(*mark, style));
            spans.push(Span::styled(text.clone(), style));
            targets.push((
                u16::try_from(x).unwrap_or(u16::MAX),
                u16::try_from(chip_width).unwrap_or(u16::MAX),
                Some(*kind),
            ));
            x += chip_width;
        }
        if with_total {
            let pad = width.saturating_sub(x + UnicodeWidthStr::width(total.as_str()));
            spans.push(Span::raw(" ".repeat(pad)));
            spans.push(Span::styled(total, theme.internal()));
        }
        SidebarLine::Chips {
            root,
            line: Line::from(spans),
            targets,
        }
    }

    /// Reads the trees of the listed roots whose metadata says subagents
    /// are active, or that are expanded, when the metadata changed since
    /// the last read; forgets the trees of the others.
    fn want_sidebar_trees(&mut self, roots: &[SessionId]) {
        let wanted = roots
            .iter()
            .filter_map(|root| {
                let session = self
                    .sessions
                    .iter()
                    .find(|session| session.session_id == *root)?;
                let hint = TreeHint::of(session);
                (hint.active() || self.ux.sidebar_trees.expanded.contains(root))
                    .then_some((*root, hint))
            })
            .collect::<Vec<_>>();
        let trees = &mut self.ux.sidebar_trees;
        trees
            .trees
            .retain(|root, _| wanted.iter().any(|(wanted, _)| wanted == root));
        trees
            .expanded
            .retain(|root| wanted.iter().any(|(wanted, _)| wanted == root));
        let mut reads = Vec::new();
        for (root, hint) in wanted {
            let cached = trees.trees.entry(root).or_default();
            if cached.read_for != Some(hint) && !cached.in_flight {
                cached.in_flight = true;
                cached.read_for = Some(hint);
                reads.push(root);
            }
        }
        for root in reads {
            let client = self.client.clone();
            let updates = self.rpc_updates_tx.clone();
            self.spawn_rpc(async move {
                let tree = client
                    .session_tree(cookie_agent_protocol::SessionTreeParams { session: root })
                    .await
                    .ok()
                    .map(|result| Box::new(result.tree));
                let _ = updates.send(RpcUpdate::SidebarTree { root, tree });
            });
        }
    }

    /// Takes in a root's tree for its chips. A read that failed keeps what
    /// was shown; the next change of the root's metadata reads it again.
    pub(super) fn finish_sidebar_tree(&mut self, root: SessionId, tree: Option<Box<SessionTree>>) {
        let Some(cached) = self.ux.sidebar_trees.trees.get_mut(&root) else {
            return;
        };
        cached.in_flight = false;
        if let Some(tree) = tree {
            cached.tree = Some(*tree);
        }
        // The metadata may have changed while it was read.
        let current = self
            .sessions
            .iter()
            .find(|session| session.session_id == root)
            .map(TreeHint::of);
        if current != cached.read_for {
            cached.read_for = None;
        }
    }

    /// A click on a chip: the waiting chip opens the one waiting subagent,
    /// with several it expands the root (waiting ones first), as the
    /// running chip does.
    pub(super) fn activate_sidebar_chip(&mut self, root: SessionId, chip: SidebarChip) {
        let target = self
            .ux
            .sidebar_trees
            .trees
            .get(&root)
            .and_then(|cached| cached.tree.as_ref())
            .map(active_subagents)
            .and_then(|counts| counts.waiting_target());
        match (chip, target) {
            (SidebarChip::Waiting, Some(session)) => self.open_sidebar_subagent(root, session),
            _ => {
                self.ux.sidebar_trees.expanded.insert(root);
            }
        }
    }

    /// The chevron: expands the root's active subagents, or folds them.
    pub(super) fn toggle_sidebar_root(&mut self, root: SessionId) {
        let expanded = &mut self.ux.sidebar_trees.expanded;
        if !expanded.insert(root) {
            expanded.remove(&root);
        }
    }

    /// Opens `session`, a subagent of `root`, inside `root`'s tree.
    pub(super) fn open_sidebar_subagent(&mut self, root: SessionId, session: SessionId) {
        if self.tree_root != Some(root) {
            let cached = self
                .ux
                .sidebar_trees
                .trees
                .get(&root)
                .and_then(|cached| cached.tree.clone());
            self.open_session(root);
            // The cached tree stands in until the tree read lands.
            if self.tree_root == Some(root)
                && let Some(tree) = cached
            {
                self.tree = Some(tree);
            }
        }
        self.watch_session(session);
    }

    /// One session's row: its mark, title, and when it was last active.
    fn sidebar_row(
        &self,
        session: &SessionMeta,
        viewed: bool,
        width: usize,
        now: jiff::Timestamp,
    ) -> Line<'static> {
        use cookie_agent_client_state::activity::{SessionActivity, session_activity};
        let theme = &self.theme;
        let (mark, mark_style) = match session_activity(session) {
            SessionActivity::NeedsYou(_) => ("✋", theme.warning()),
            SessionActivity::Running => ("⏳", theme.muted()),
            _ if session.unread => ("● ", theme.accent()),
            _ => ("  ", theme.muted()),
        };
        let when =
            cookie_agent_client_state::format::short_relative_time(now, session.last_activity);
        let title_width = width.saturating_sub(2 + 1 + UnicodeWidthStr::width(when.as_str()));
        let title = session
            .title
            .as_ref()
            .map_or_else(|| "untitled".to_owned(), ToString::to_string);
        let title = truncate_with_ellipsis(&title, title_width);
        let pad = title_width.saturating_sub(UnicodeWidthStr::width(title.as_str()));
        let title_style = if viewed {
            theme.selected().add_modifier(Modifier::BOLD)
        } else {
            theme.body()
        };
        let line = Line::from(vec![
            Span::styled(mark, mark_style),
            Span::styled(format!("{title}{} ", " ".repeat(pad)), title_style),
            Span::styled(when, theme.muted()),
        ]);
        if viewed {
            line.style(theme.selected())
        } else {
            line
        }
    }
}

/// One line of the sidebar, with what it makes clickable.
enum SidebarLine {
    Plain(Line<'static>),
    /// A root's row.
    Session(SessionId, Line<'static>),
    /// A root's chips line: the chevron (`None`) and each chip, by their
    /// columns from the line's start.
    Chips {
        root: SessionId,
        line: Line<'static>,
        targets: Vec<(u16, u16, Option<SidebarChip>)>,
    },
    /// An expanded root's active subagent.
    Subagent {
        root: SessionId,
        session: SessionId,
        line: Line<'static>,
    },
}

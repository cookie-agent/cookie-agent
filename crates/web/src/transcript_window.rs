//! Which of a long transcript's rows the page mounts
//! (`docs/site/specs/web-transcript-virtualization.md`).
//!
//! A session of up to [`MOUNTED_ROWS`] rows mounts them all: its last
//! [`FIRST_ROWS`] as it opens, the older ones [`MORE_ROWS`] at a time after.
//! A longer one mounts a window of at most that many rows around the view,
//! and stands in for the rows above and below it with spacers as tall as
//! they were when last mounted (an estimate for rows never mounted). The
//! window moves with the view: it mounts rows ahead of a scroll before they
//! come into sight, and lets go of rows far behind it. While the view
//! follows the end, the window reaches the end.
//!
//! The window is kept by its first and last rows' IDs, so rows arriving
//! above it (a page of older history) or below it (a new reply) leave it
//! where it is.

use std::ops::Range;

/// The most rows mounted at once; a session with no more mounts every row.
pub const MOUNTED_ROWS: usize = 240;

/// How many of a session's last rows mount as it opens: a screen or two.
pub const FIRST_ROWS: usize = 30;

/// How many more rows mount at a time.
pub const MORE_ROWS: usize = 25;

/// How far beyond the view, in screens, the window reaches before it
/// mounts more: rows are ready before a scroll gets to them.
pub const AHEAD_SCREENS: f64 = 2.0;

/// How far beyond the view, in screens, a row must be before the window
/// lets go of it.
pub const BEHIND_SCREENS: f64 = 4.0;

/// The height, in pixels, a row never mounted is taken to have, until
/// rows have been measured.
pub const ROW_ESTIMATE: f64 = 96.0;

/// A row a link or a control brings into view, which the window mounts
/// first: the row of a tool call, by its ID, or the newest row that shows
/// an asset, by its handle.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RowTarget {
    Call(String),
    Asset(String),
}

/// The rows to mount to show row `at` of `len`: a few before it and a
/// screen or two after.
#[must_use]
pub fn near(at: usize, len: usize) -> Range<usize> {
    at.saturating_sub(MORE_ROWS / 2)..(at + FIRST_ROWS).min(len)
}

/// The rows mounted, by the IDs of the first and the last.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Window {
    /// The first row mounted; `None` before the session's rows came, when
    /// the window starts [`FIRST_ROWS`] from the end.
    pub first: Option<u64>,
    /// The last row mounted; `None` when the window reaches the end.
    pub last: Option<u64>,
    /// Where the first and last rows stood when the window was last found,
    /// for when one of them is no longer shown (a fold closed over it).
    pub at: (usize, usize),
}

impl Window {
    /// The window over the last [`FIRST_ROWS`] of `order`.
    #[must_use]
    pub fn at_end(order: &[u64]) -> Self {
        let start = order.len().saturating_sub(FIRST_ROWS);
        Self::over(order, start..order.len(), true)
    }

    /// The window over `range` of `order`; `to_end` keeps it reaching the
    /// end as rows are added.
    #[must_use]
    pub fn over(order: &[u64], range: Range<usize>, to_end: bool) -> Self {
        let end = range.end.min(order.len());
        let start = range.start.min(end);
        Self {
            first: order.get(start).copied(),
            last: if to_end || end == order.len() {
                None
            } else {
                end.checked_sub(1).and_then(|last| order.get(last)).copied()
            },
            at: (start, end),
        }
    }

    /// The rows of `order` the window mounts.
    #[must_use]
    pub fn range(&self, order: &[u64]) -> Range<usize> {
        let len = order.len();
        let find = |id: Option<u64>| id.and_then(|id| order.iter().position(|row| *row == id));
        let start = match self.first {
            None => len.saturating_sub(FIRST_ROWS),
            Some(_) => find(self.first).unwrap_or_else(|| {
                let start = self.at.0.min(len);
                if self.to_end() {
                    // The first row may have gone with every row before it
                    // (`StateStore::trim_history`): as many as were mounted
                    // stay so.
                    start.min(len.saturating_sub(self.at.1 - self.at.0))
                } else {
                    start
                }
            }),
        };
        let end = match self.last {
            None => len,
            Some(_) => find(self.last).map_or(self.at.1.min(len), |last| last + 1),
        };
        start.min(end)..end.max(start)
    }

    /// Whether the window reaches the end however many rows come.
    #[must_use]
    pub fn to_end(&self) -> bool {
        self.last.is_none()
    }
}

/// The heights of rows when last mounted, by row ID, for the spacers.
#[derive(Clone, Debug, Default)]
pub struct Heights {
    known: std::collections::HashMap<u64, f64>,
    total: f64,
}

impl Heights {
    /// Notes that row `id` took `height` pixels, its gap to the next row
    /// included.
    pub fn note(&mut self, id: u64, height: f64) {
        if !(height.is_finite() && height >= 0.0) {
            return;
        }
        if let Some(old) = self.known.insert(id, height) {
            self.total -= old;
        }
        self.total += height;
    }

    /// The height a row is taken to have: its own when it was measured,
    /// else the mean of those measured.
    #[must_use]
    pub fn of(&self, id: u64) -> f64 {
        self.known
            .get(&id)
            .copied()
            .unwrap_or_else(|| self.estimate())
    }

    /// The height of a row never measured.
    #[must_use]
    pub fn estimate(&self) -> f64 {
        if self.known.is_empty() {
            ROW_ESTIMATE
        } else {
            self.total / self.known.len() as f64
        }
    }

    /// The height `rows` take together.
    #[must_use]
    pub fn sum(&self, rows: &[u64]) -> f64 {
        rows.iter().map(|id| self.of(*id)).sum()
    }

    /// Forgets every height, as when the column's width changed.
    pub fn clear(&mut self) {
        self.known.clear();
        self.total = 0.0;
    }
}

/// Where the mounted rows stand against the view, in pixels down from the
/// view's top. Rows are measured as the step needs them: the first and the
/// last always, others only when the window lets go of rows.
pub struct Placed<'a> {
    /// The view's height.
    pub view: f64,
    /// The first and the last mounted rows' tops and bottoms; `None` while
    /// the mounted rows are not all on the page yet.
    pub edges: Option<((f64, f64), (f64, f64))>,
    /// The top and bottom of row `index` (of the whole order), which is
    /// mounted.
    pub row: &'a mut dyn FnMut(usize) -> (f64, f64),
}

/// What the window does next, given where it stands.
#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    /// Nothing: the window covers the view and what is near it.
    Stay,
    /// Mount `range` instead.
    Move(Range<usize>),
}

/// The next step for a window over `range` of `len` rows placed as
/// `placed`. `following` keeps the end mounted. `keep` holds rows that must
/// stay mounted (where the selection or the focus is). `fill` mounts more
/// rows above while the window is under [`MOUNTED_ROWS`], as the page does
/// when idle after opening.
#[must_use]
pub fn step(
    len: usize,
    range: Range<usize>,
    placed: &mut Placed<'_>,
    following: bool,
    keep: Option<Range<usize>>,
    fill: bool,
) -> Step {
    let Range { mut start, mut end } = range.clone();
    let view = placed.view.max(1.0);
    let ahead = view * AHEAD_SCREENS;
    let behind = view * BEHIND_SCREENS;
    if following {
        end = len;
    }
    let mounted = placed.edges.filter(|_| !range.is_empty());
    if let Some(((top, _), (_, bottom))) = mounted {
        if top > -ahead && start > 0 {
            start = start.saturating_sub(MORE_ROWS);
        }
        if bottom < view + ahead && end < len && !following {
            end = (end + MORE_ROWS).min(len);
        }
    }
    if fill && start > 0 && end - start < MOUNTED_ROWS {
        start = start.saturating_sub(MORE_ROWS.min(MOUNTED_ROWS - (end - start)));
    }
    // Let go of what is far behind the view, beyond the most mounted: on
    // the side the window does not grow toward.
    if mounted.is_some() && end - start > MOUNTED_ROWS {
        if start >= range.start {
            while end - start > MOUNTED_ROWS
                && start + 1 < range.end
                && keep.as_ref().is_none_or(|keep| start < keep.start)
                && (placed.row)(start).1 < -behind
            {
                start += 1;
            }
        }
        if end <= range.end && !following {
            while end - start > MOUNTED_ROWS
                && end > start + 1
                && end > range.start + 1
                && keep.as_ref().is_none_or(|keep| end > keep.end)
                && (placed.row)(end - 1).0 > view + behind
            {
                end -= 1;
            }
        }
    }
    let next = start.min(end)..end;
    if next == range {
        Step::Stay
    } else {
        Step::Move(next)
    }
}

/// Where a jump that left the view `from_top` pixels below the content's
/// top, nowhere near the mounted rows, landed: the row there, found from
/// `heights`, and how far its top is below the view's top (zero or less).
#[must_use]
pub fn landed(order: &[u64], heights: &Heights, from_top: f64) -> (usize, f64) {
    let mut at = 0.0;
    for (row, id) in order.iter().enumerate() {
        let height = heights.of(*id);
        if at + height > from_top {
            return (row, at - from_top);
        }
        at += height;
    }
    (order.len().saturating_sub(1), 0.0)
}

/// The rows to mount after such a jump: the row it landed on, a few rows
/// before it, and enough after to fill the view twice over.
#[must_use]
pub fn around(order: &[u64], heights: &Heights, from_top: f64, view: f64) -> Range<usize> {
    let (index, _) = landed(order, heights, from_top);
    let start = index.saturating_sub(MORE_ROWS / 2);
    let mut end = index;
    let mut filled = 0.0;
    while end < order.len() && (filled < view * 2.0 || end - start < FIRST_ROWS) {
        filled += heights.of(order[end]);
        end += 1;
    }
    start..end.max((start + 1).min(order.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn order(len: u64) -> Vec<u64> {
        (100..100 + len).collect()
    }

    /// Steps a window over `range` of `len` rows of 100 px each, the first
    /// `top` px from the view's top.
    fn step_at(
        len: usize,
        range: Range<usize>,
        top: f64,
        view: f64,
        following: bool,
        keep: Option<Range<usize>>,
        fill: bool,
    ) -> Step {
        let first = range.start;
        let at = move |index: usize| {
            let row_top = top + (index - first) as f64 * 100.0;
            (row_top, row_top + 100.0)
        };
        let edges = (!range.is_empty()).then(|| (at(range.start), at(range.end - 1)));
        let mut row = at;
        let mut placed = Placed {
            view,
            edges,
            row: &mut row,
        };
        step(len, range, &mut placed, following, keep, fill)
    }

    #[test]
    fn a_window_keeps_its_rows_when_rows_come_above_and_below() {
        let rows = order(100);
        let window = Window::over(&rows, 40..60, false);
        assert_eq!(window.range(&rows), 40..60);
        // A page of older history above, a new reply below.
        let mut more: Vec<u64> = (0..30).collect();
        more.extend(&rows);
        more.extend(1000..1010);
        assert_eq!(window.range(&more), 70..90);
    }

    #[test]
    fn a_window_at_the_end_takes_the_rows_that_come() {
        let rows = order(100);
        let window = Window::at_end(&rows);
        assert_eq!(window.range(&rows), 70..100);
        let mut more = rows.clone();
        more.extend(1000..1005);
        assert_eq!(window.range(&more), 70..105);
        assert!(window.to_end());
    }

    #[test]
    fn a_row_gone_from_the_order_leaves_the_window_where_it_stood() {
        let rows = order(100);
        let window = Window::over(&rows, 40..60, false);
        let fewer: Vec<u64> = rows.iter().copied().filter(|id| *id != 140).collect();
        assert_eq!(window.range(&fewer), 40..59);
    }

    #[test]
    fn a_window_at_the_end_stays_as_long_when_the_rows_above_it_go() {
        let rows = order(100);
        let window = Window::over(&rows, 40..100, true);
        assert_eq!(window.range(&rows[30..]), 10..70);
        assert_eq!(window.range(&rows[60..]), 0..40);
    }

    #[test]
    fn nearing_the_mounted_rows_top_mounts_more_above() {
        // 20 rows mounted, their top one screen above the view.
        assert_eq!(
            step_at(60, 40..60, -900.0, 900.0, false, None, false),
            Step::Move(15..60)
        );
        // Far enough either way: nothing.
        assert_eq!(
            step_at(100, 40..90, -2000.0, 900.0, false, None, false),
            Step::Stay
        );
    }

    #[test]
    fn nearing_the_mounted_rows_bottom_mounts_more_below_unless_at_the_end() {
        assert_eq!(
            step_at(100, 40..60, -2000.0, 900.0, false, None, false),
            Step::Move(40..85)
        );
        assert_eq!(
            step_at(60, 40..60, -2000.0, 900.0, false, None, false),
            Step::Stay
        );
    }

    #[test]
    fn following_keeps_the_end_mounted() {
        assert_eq!(
            step_at(100, 40..60, -2000.0, 900.0, true, None, false),
            Step::Move(40..100)
        );
    }

    #[test]
    fn filling_mounts_older_rows_up_to_the_most() {
        assert_eq!(
            step_at(100, 70..100, -2900.0, 900.0, true, None, true),
            Step::Move(45..100)
        );
        // A long session fills only up to the most mounted.
        let range = 1000 - (MOUNTED_ROWS - 10)..1000;
        assert_eq!(
            step_at(1000, range.clone(), -40000.0, 900.0, true, None, true),
            Step::Move(range.start - 10..1000)
        );
        assert_eq!(
            step_at(
                1000,
                1000 - MOUNTED_ROWS..1000,
                -40000.0,
                900.0,
                true,
                None,
                true
            ),
            Step::Stay
        );
    }

    #[test]
    fn beyond_the_most_the_window_lets_go_of_rows_far_from_the_view() {
        // The most mounted, the view near their top: mounting above lets go
        // of rows far below.
        let len = 2000;
        let range = 1000..1000 + MOUNTED_ROWS;
        let Step::Move(next) = step_at(len, range.clone(), -500.0, 900.0, false, None, false)
        else {
            panic!("the window moves");
        };
        assert_eq!(next.start, 1000 - MORE_ROWS);
        assert!(next.len() <= MOUNTED_ROWS, "{next:?}");
        // While following, nothing below is let go of.
        let Step::Move(next) = step_at(len, 1000..2000, -500.0, 900.0, true, None, false) else {
            panic!("the window moves");
        };
        assert_eq!(next.end, 2000);
    }

    #[test]
    fn rows_holding_the_selection_stay_mounted() {
        let len = 2000;
        let range = 1000..1000 + MOUNTED_ROWS;
        let keep = Some(1000 + MOUNTED_ROWS - 5..1000 + MOUNTED_ROWS - 4);
        let Step::Move(next) = step_at(len, range, -500.0, 900.0, false, keep, false) else {
            panic!("the window moves");
        };
        assert!(next.end >= 1000 + MOUNTED_ROWS - 4, "{next:?}");
    }

    #[test]
    fn heights_estimate_from_the_rows_measured() {
        let mut heights = Heights::default();
        assert_eq!(heights.of(1), ROW_ESTIMATE);
        heights.note(1, 50.0);
        heights.note(2, 150.0);
        assert_eq!(heights.of(3), 100.0);
        heights.note(2, 250.0);
        assert_eq!(heights.estimate(), 150.0);
        assert_eq!(heights.sum(&[1, 2, 3]), 450.0);
    }

    #[test]
    fn a_jump_mounts_the_rows_where_the_view_went() {
        let rows = order(1000);
        let heights = Heights::default();
        let range = around(&rows, &heights, 50.0 * ROW_ESTIMATE + 10.0, 900.0);
        assert!(range.contains(&50), "{range:?}");
        assert!(
            range.end - 50 >= 900 * 2 / ROW_ESTIMATE as usize,
            "{range:?}"
        );
        // The row it landed on, and how far above the view's top its top is.
        let (at, offset) = landed(&rows, &heights, 50.0 * ROW_ESTIMATE + 10.0);
        assert_eq!((at, offset), (50, -10.0));
        // The very top, and past the end.
        assert_eq!(around(&rows, &heights, 0.0, 900.0).start, 0);
        assert_eq!(around(&rows, &heights, 1e9, 900.0).end, 1000);
    }
}

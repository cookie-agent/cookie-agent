# The web transcript mounts only the rows near the view

Status: **implemented** (2026-12-14; no protocol change). The design is
item R7 of the UX review of 2026-12-12 (`web-ui.md`, with the session-log
review of large sessions), approved by the user on 2026-12-13 with its
previews.

## 1. Problem

The web page's transcript did work in proportion to the history it had
loaded, not to what was on screen:

- every store change (each streamed delta, at most once a frame) projected
  every loaded item again: its content key hashed, its row looked up in the
  render cache, and the order, the row slots, the keyed list, and the
  fill-in check walked over all of them;
- every loaded row stayed mounted: a session opened with its last 30 rows,
  then mounted the rest 25 a frame until all were on the page, so the DOM,
  the page's memory, and every per-frame walk grew with each page of
  history read;
- each page of older history folded every held event again and drew every
  row again (a fold gives each call a new revision, which is in its row's
  key), so reading a long session to its start cost the square of its
  pages.

Phones felt it first: on a multi-thousand-row session a streamed delta and
a page of history both took longer than a frame.

## 2. Design

### 2.1 A window of mounted rows

The transcript keeps a window of mounted rows (`transcript_window.rs`),
named by its first and last rows' IDs so that rows arriving above it (a
page of history) or below it (a new reply) leave it where it is. The rows
above and below it are two spacers, each as tall as the rows it stands for
were when last mounted (the mean of the measured rows for rows never
mounted). Rows keep their place in the DOM's order, so selection, tabbing,
and reading order are as before within the window.

- **Opening:** the last 30 rows mount, then 25 more above each frame, as
  before, but only up to **240 rows**. A session of up to 240 rows mounts
  them all, as it did.
- **Scrolling:** when the view comes within two screens of the window's
  top or bottom, 25 more rows mount on that side; past 240 rows, rows more
  than four screens behind the view on the other side are let go of
  (measured first, so their spacer keeps their height). Rows mounted above
  the view turn the browser's scroll anchoring off for their frames, as a
  page of history does (`web-newest-first.md`), since rows arriving above a
  reversed scroller move nothing by themselves; rows mounted below are
  kept in place by the browser's anchoring.
- **Jumps** (the scrollbar dragged, Home, End): when the view lands where no
  row is mounted, the window moves to the rows the heights place there.
- **Following:** while the view follows the end, the window reaches the
  end; *Latest* and sending a message move the window to the last rows
  first.
- **Kept rows:** the rows holding the selection or the focus are never let
  go of, so a selection being made or copied survives scrolling.

### 2.2 Work in proportion to the window

The projection (`window_rows`) walks every item only to place it: whether
it shows and its row ID, no hashing of its content. Content keys, the
render cache, the HTML, the row slots, the keyed list, and the fill-in
check cover the mounted rows only. A streamed delta therefore costs the
mounted rows, not the session; so does a page of history, whose new rows
are not drawn until the user scrolls to them.

The fold of held history on each page stays; what it no longer does is
redraw every row the page did not change. A fold used to give every call
a new revision, which is part of its row's content key, so each page drew
every mounted row again; a call that shows the same as before the fold
now keeps its revision (`ToolCallState::shows_as`).

### 2.3 What else holds

- **Deep links and *Show call*:** a link to an asset (`#…&asset=`) and the
  media viewer's *Show call* name the row they want (`Workspace::reveal_row`);
  the transcript mounts the rows around it first, then the existing code
  scrolls to it.
- **Each session opens where it was left:** the page keeps a mark of
  where a session was left scrolled up (`scroll_mark.rs`: the row at the
  top of the view and its offset). Reopening it mounts the rows around
  the mark's row first, when the loaded history holds it, and the mark is
  restored once that row draws; a row not loaded within 5 s opens the
  session at its end.
- **A jump past the mounted rows** (the scrollbar dragged, Home, End)
  mounts the rows where the view landed, from the measured and estimated
  heights, and puts the row it landed on back where the jump put it.
- **The fold anchor** (a fold opened or closed in place keeps its toggle
  under the pointer) and the pinned work row work on the mounted rows, as
  before.
- **Find in page (Ctrl+F):** finds text in the mounted rows only: in a
  session of up to 240 rows, all of them; in a longer one, the 240 rows
  around the view, which after opening are the last 240. Scrolling up
  mounts more, as loading history did before. The page has no find of its
  own.
- **Printing** prints the mounted rows. **Copying** a selection copies what
  it spans, which stays mounted while it exists.
- **Accessibility:** the spacers are `aria-hidden`; the rows keep their
  order and roles; live announcements are unchanged.

## 3. Decisions

Approved by the user on 2026-12-13 via the UX review (R7: update only the
rows a change touches, make paging incremental, virtualize). Details
chosen while implementing:

- Rows are the unit of the window, not reply parts: a single reply of
  hundreds of calls stays one mounted row, whose parts the browser lays out
  only near the screen (`content-visibility: auto`), as before.
- 240 mounted rows: enough that find in page and printing cover most
  sessions whole, few enough that the DOM stays bounded.
- A page of history still folds all held events (no fold checkpoints): the
  measured cost is in §4, and a fold that prepends would have to merge
  every field of the session's projection.

## 4. Measurements

A synthetic session of 1011 runs (2024 rows; each run reads two files and
answers with a heading, a list, math, and a code block: the
`history turn <i>` mode of `scripts/web-e2e/mock-model.py`; a 24.6 MB log),
served by a release build with that scripted model and measured in headless
Chrome 156 on a shared, noisy machine (`webvirt-bench`, outside the
repository). *Paging* scrolls from the end to the first row, loading every
page of history; *streaming* is a run streaming into the end of the
session after that, with Chrome's CPU throttled 1× and 6×.

| | Before (reduced / full) | After (reduced / full) |
|---|---|---|
| Open, first rows shown | 485 / 512 ms | 275 / 245 ms |
| Open, DOM nodes | 3742 / 4222 | 3796 / 4308 |
| Paging all history | 72 / 87 s | 28 / 31 s |
| Paging: blocking time (long tasks) | 54.7 / 69.2 s | 19.8 / 22.4 s |
| Paging: layout | 18.1 / 25.9 s | 5.3 / 6.4 s |
| Rows mounted after paging | 2024 / 2024 | 239 / 81 |
| DOM nodes after paging | 320 114 / 374 847 | 40 447 / 16 975 |
| Renderer memory after paging | — / 882 MB | 432 / 405 MB |
| Streaming at 1×: mean frame | 28.0 / 24.7 ms | 16.6 / 16.6 ms |
| Streaming at 1×: script per second | 586 / 540 ms | 299 / 172 ms |
| Streaming at 6×: mean / worst frame | 188 / 617 ms, 199 / 500 ms | 60 / 83 ms, 78 / 117 ms |

What paging still costs is mostly the fold of all held events per page
and the walk of every item to place it (§2.2), both linear in the
session; a page no longer costs drawing or layout of rows off screen.

## 5. Implementation notes

- `crates/web/src/transcript_window.rs`: the window, the heights, and the
  pure step that moves the window, with unit tests.
- `render/transcript.rs`: `window_rows` and `Rows::mounted`; `to_fill_in`
  and the slots walk the mounted rows only.
- `views.rs`: the window signal, the spacers, `plan_window` once a frame
  after a scroll or a drawing, mounting a scroll mark's row and a jump's
  landing row, and the reveal of a row a link asks for; the old drawing of
  held rows is gone.
- `client_state/src/history.rs`: `refold` keeps the revision of a call
  that shows as before (`ToolCallState::shows_as`).
- `scripts/web-e2e/scenarios.py`: `long_session` checks the window stays
  bounded, scrolling up mounts the oldest rows, find in page reaches them,
  a session reopens where it was left, and *Latest* returns to the end.

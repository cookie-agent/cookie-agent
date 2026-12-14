//! Where each session's transcript was left, so that coming back to a
//! session shows what the user was reading. A mark names the row at the top of the view and how
//! far below the view's top that row started; a session followed at its end
//! has no mark and opens at its end, as before.

use wasm_bindgen::JsCast as _;

/// The row at the top of a transcript's view: its DOM ID and how far, in CSS
/// pixels, its top sat below the view's top (negative: above it, cut off).
#[derive(Clone, Debug, PartialEq)]
pub struct ScrollMark {
    pub row: String,
    pub offset: f64,
}

/// The rows of `column` in page order, the transcript's rows only.
fn rows(column: &web_sys::Element) -> Vec<web_sys::Element> {
    let children = column.children();
    (0..children.length())
        .filter_map(|index| children.item(index))
        .filter(|child| child.class_list().contains("transcript-item") && !child.id().is_empty())
        .collect()
}

/// The mark of `scroller`'s view over the rows of `column`: the first row
/// whose bottom is below the view's top, found by bisection, so a long
/// transcript costs a few layout reads.
pub fn read(scroller: &web_sys::Element, column: &web_sys::Element) -> Option<ScrollMark> {
    let top = scroller.get_bounding_client_rect().top();
    let rows = rows(column);
    let index = rows.partition_point(|row| row.get_bounding_client_rect().bottom() <= top);
    let row = rows.get(index)?;
    Some(ScrollMark {
        row: row.id(),
        offset: row.get_bounding_client_rect().top() - top,
    })
}

/// Scrolls `scroller` to `mark`, once its row is on the page; whether it
/// was.
pub fn restore(scroller: &web_sys::Element, mark: &ScrollMark) -> bool {
    let Some(row) = web_sys::window()
        .and_then(|window| window.document())
        .and_then(|document| document.get_element_by_id(&mark.row))
        .filter(|row| scroller.contains(Some(row.unchecked_ref())))
    else {
        return false;
    };
    let top = scroller.get_bounding_client_rect().top();
    let moved = row.get_bounding_client_rect().top() - top - mark.offset;
    #[allow(clippy::cast_possible_truncation)]
    scroller.set_scroll_top(scroller.scroll_top() + moved.round() as i32);
    true
}

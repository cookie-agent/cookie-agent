//! Where the keyboard's focus goes while a dialog is open. A modal dialog
//! (`use:modal`: a sheet, or a dialog over a scrim) takes the focus when it
//! opens, keeps Tab and Shift+Tab inside itself, and gives the focus back
//! to what had it (the button that opened it) when it closes. A popover
//! (`use:popover`) takes and gives back the focus the same way, but Tab
//! may leave it.

use std::{cell::RefCell, collections::HashMap};

use leptos::prelude::*;
use wasm_bindgen::{JsCast as _, closure::Closure};

/// A dialog on the page: itself, what had the focus before it opened, and
/// its Tab listener.
struct Held {
    dialog: web_sys::Element,
    trigger: Option<web_sys::HtmlElement>,
    tab: Option<Closure<dyn Fn(web_sys::KeyboardEvent)>>,
}

thread_local! {
    /// The dialogs on the page, by a number their cleanup knows them by.
    static HELD: RefCell<(u64, HashMap<u64, Held>)> = RefCell::new((0, HashMap::new()));
}

/// What Tab stops at.
const FOCUSABLE: &str = "a[href], button:not([disabled]), input:not([disabled]):not([type=hidden]), select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex=\"-1\"]), [contenteditable=true]";

/// A field to type in, which a dialog focuses first.
const FIELD: &str = "input:not([disabled]):not([type=hidden]):not([type=checkbox]):not([type=radio]):not([type=button]):not([type=submit]), textarea:not([disabled])";

/// Makes `dialog` modal while it is on the page.
pub fn modal(dialog: web_sys::Element) {
    hold(dialog, true);
}

/// Makes `dialog` a popover while it is on the page: it takes the focus
/// and gives it back, without keeping Tab inside.
pub fn popover(dialog: web_sys::Element) {
    hold(dialog, false);
}

fn hold(dialog: web_sys::Element, trap: bool) {
    let Some(document) = web_sys::window().and_then(|window| window.document()) else {
        return;
    };
    let trigger = document
        .active_element()
        .and_then(|element| element.dyn_into::<web_sys::HtmlElement>().ok());
    if trap {
        let _ = dialog.set_attribute("aria-modal", "true");
    }
    // Once it is on the page and laid out.
    {
        let dialog = dialog.clone();
        request_animation_frame(move || take_focus(&dialog));
    }
    let tab = trap.then(|| {
        let watched = dialog.clone();
        let tab =
            Closure::<dyn Fn(web_sys::KeyboardEvent)>::new(move |event: web_sys::KeyboardEvent| {
                if event.key() == "Tab" && !event.default_prevented() {
                    keep_tab_inside(&watched, &event);
                }
            });
        let _ = dialog.add_event_listener_with_callback("keydown", tab.as_ref().unchecked_ref());
        tab
    });
    let number = HELD.with_borrow_mut(|(next, held)| {
        *next += 1;
        held.insert(
            *next,
            Held {
                dialog,
                trigger,
                tab,
            },
        );
        *next
    });
    on_cleanup(move || {
        let Some(Held {
            dialog,
            trigger,
            tab,
        }) = HELD.with_borrow_mut(|(_, held)| held.remove(&number))
        else {
            return;
        };
        if let Some(tab) = tab {
            let _ =
                dialog.remove_event_listener_with_callback("keydown", tab.as_ref().unchecked_ref());
        }
        let Some(trigger) = trigger else {
            return;
        };
        // After the dialog is gone: the focus goes back to what opened it,
        // unless it went somewhere else meanwhile (a chip's menu gives it
        // to its chip; a link it followed opened another view).
        request_animation_frame(move || {
            let Some(document) = web_sys::window().and_then(|window| window.document()) else {
                return;
            };
            let lost = document.active_element().is_none_or(|active| {
                document.body().is_some_and(|body| *body == active) || !active.is_connected()
            });
            if lost && trigger.is_connected() {
                let _ = trigger.focus();
            }
        });
    });
}

fn shown(element: &web_sys::Element) -> bool {
    let frame = element.get_bounding_client_rect();
    frame.width() > 0.0 || frame.height() > 0.0
}

fn first_shown(dialog: &web_sys::Element, selector: &str) -> Option<web_sys::HtmlElement> {
    let found = dialog.query_selector_all(selector).ok()?;
    (0..found.length())
        .filter_map(|index| found.item(index))
        .filter_map(|node| node.dyn_into::<web_sys::HtmlElement>().ok())
        .find(|element| shown(element))
}

/// Focuses `dialog`'s first field, else its heading, else itself, unless
/// something in it took the focus already. A phone's width or a touch
/// screen focuses the heading rather than a field, which would raise the
/// keyboard over the dialog.
fn take_focus(dialog: &web_sys::Element) {
    let Some(document) = web_sys::window().and_then(|window| window.document()) else {
        return;
    };
    if !dialog.is_connected() {
        return;
    }
    if document
        .active_element()
        .is_some_and(|active| dialog.contains(Some(active.as_ref())))
    {
        return;
    }
    let keyboard_covers = crate::browser::matches(crate::browser::PHONE_QUERY)
        || crate::browser::matches("(pointer: coarse)");
    let field = (!keyboard_covers)
        .then(|| first_shown(dialog, FIELD))
        .flatten();
    let target = field
        .or_else(|| first_shown(dialog, "h1, h2, h3, [role=heading]"))
        .or_else(|| dialog.clone().dyn_into::<web_sys::HtmlElement>().ok());
    if let Some(target) = target {
        // A heading, or the dialog, holds the focus only as where Tab
        // starts from: it takes no ring, as nothing there acts on a key.
        if !target.has_attribute("tabindex") && !target.matches(FOCUSABLE).unwrap_or(false) {
            let _ = target.set_attribute("tabindex", "-1");
            let _ = target.style().set_property("outline", "none");
        }
        let _ = target.focus();
    }
}

/// Moves the focus to the dialog's other end when Tab would leave it.
fn keep_tab_inside(dialog: &web_sys::Element, event: &web_sys::KeyboardEvent) {
    let Ok(found) = dialog.query_selector_all(FOCUSABLE) else {
        return;
    };
    let stops: Vec<web_sys::HtmlElement> = (0..found.length())
        .filter_map(|index| found.item(index))
        .filter_map(|node| node.dyn_into::<web_sys::HtmlElement>().ok())
        .filter(|element| shown(element))
        .collect();
    let (Some(first), Some(last)) = (stops.first(), stops.last()) else {
        event.prevent_default();
        return;
    };
    let active = web_sys::window()
        .and_then(|window| window.document())
        .and_then(|document| document.active_element());
    let at = active.as_ref().and_then(|active| {
        stops
            .iter()
            .position(|stop| AsRef::<web_sys::Element>::as_ref(stop) == active)
    });
    let wrap_to = match (event.shift_key(), at) {
        // From the heading, or anything else Tab does not stop at.
        (true, None) => Some(last),
        (false, None) => Some(first),
        (true, Some(0)) => Some(last),
        (false, Some(at)) if at + 1 == stops.len() => Some(first),
        _ => None,
    };
    if let Some(target) = wrap_to {
        event.prevent_default();
        let _ = target.focus();
    }
}

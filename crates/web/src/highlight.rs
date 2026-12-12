//! Code highlighting with highlight.js, shipped in the bundle
//! (`highlight.min.js`, no CDN) and loaded the first time a code block that
//! names its language is on the page, and again after a failed load
//! (`crate::lazy_load`).

use std::cell::{Cell, RefCell};

use wasm_bindgen::{JsCast as _, JsValue, closure::Closure};

use crate::lazy_load::{Retry, Settled};

thread_local! {
    static LOAD: Cell<Retry> = Cell::new(Retry::default());
    /// The code to highlight again once [`AGAIN_MS`] are up.
    static DUE: RefCell<Vec<web_sys::Element>> = const { RefCell::new(Vec::new()) };
}

/// How long code that changed waits to be highlighted again. Highlighting
/// takes time in proportion to the block, and a block that streams changes
/// every frame: highlighted at every change, a long one stalled the page.
const AGAIN_MS: i32 = 500;

const PENDING: &str = "pre code[class*=\"language-\"]:not([data-highlighted])";

fn highlighter() -> Option<js_sys::Function> {
    let window = web_sys::window()?;
    let hljs = js_sys::Reflect::get(&window, &JsValue::from_str("hljs")).ok()?;
    if hljs.is_undefined() {
        return None;
    }
    js_sys::Reflect::get(&hljs, &JsValue::from_str("highlightElement"))
        .ok()?
        .dyn_into()
        .ok()
}

/// Highlights the code blocks under `root` that name a language and are not
/// highlighted yet, loading the highlighter first when it is not.
pub fn highlight_within(root: &web_sys::Element) {
    let Ok(pending) = root.query_selector_all(PENDING) else {
        return;
    };
    let is_pending = root.matches(PENDING).unwrap_or(false);
    if pending.length() == 0 && !is_pending {
        return;
    }
    let Some(highlight) = highlighter() else {
        load();
        return;
    };
    if is_pending {
        let _ = highlight.call1(&JsValue::NULL, root);
    }
    for index in 0..pending.length() {
        if let Some(element) = pending.item(index) {
            let _ = highlight.call1(&JsValue::NULL, &element);
        }
    }
}

/// Highlights the code element `code`, which changed, within [`AGAIN_MS`]:
/// once in that time however often it changes, its newest text plain
/// until then. Code the highlighter went over already is gone over again.
pub fn highlight_later(code: &web_sys::Element) {
    let due = DUE.with(|due| {
        let mut due = due.borrow_mut();
        if due.contains(code) {
            return false;
        }
        due.push(code.clone());
        true
    });
    let Some(window) = web_sys::window().filter(|_| due) else {
        return;
    };
    let code = code.clone();
    let again = Closure::once_into_js(move || {
        DUE.with(|due| due.borrow_mut().retain(|due| *due != code));
        if !code.is_connected() {
            return;
        }
        if code.has_attribute("data-highlighted") {
            // Its highlighting and the text added after it, as one text
            // again for the highlighter.
            let text = code.text_content().unwrap_or_default();
            code.set_text_content(Some(&text));
            let _ = code.remove_attribute("data-highlighted");
        }
        highlight_within(&code);
    });
    let _ = window
        .set_timeout_with_callback_and_timeout_and_arguments_0(again.unchecked_ref(), AGAIN_MS);
}

/// [`highlight_later`] for each code block under `root`, or `root` itself,
/// that names a language and is not highlighted.
pub fn highlight_later_within(root: &web_sys::Element) {
    if root.matches(PENDING).unwrap_or(false) {
        highlight_later(root);
    }
    let Ok(pending) = root.query_selector_all(PENDING) else {
        return;
    };
    for index in 0..pending.length() {
        if let Some(code) = pending
            .item(index)
            .and_then(|node| node.dyn_into::<web_sys::Element>().ok())
        {
            highlight_later(&code);
        }
    }
}

/// What waited for the highlighter to load: blocks of the transcript as they
/// near the view, as their rows would have been, and any others now.
fn highlight_pending() {
    let Some(pending) = web_sys::window()
        .and_then(|window| window.document())
        .and_then(|document| document.query_selector_all(PENDING).ok())
    else {
        return;
    };
    let Some(highlight) = highlighter() else {
        return;
    };
    for index in 0..pending.length() {
        let Some(block) = pending
            .item(index)
            .and_then(|node| node.dyn_into::<web_sys::Element>().ok())
        else {
            continue;
        };
        if !crate::near_view::watch(&block) {
            let _ = highlight.call1(&JsValue::NULL, &block);
        }
    }
}

/// Adds the highlighter's script, unless it is loading or loaded, or a
/// failed load's wait has not passed; when it has loaded, the page's pending
/// blocks are highlighted. A failed load removes its script, so the next
/// block to need it after the wait adds it again.
fn load() {
    let now = crate::browser::now_ms();
    if !LOAD.with(|load| {
        let mut retry = load.get();
        let started = retry.start(now, 1);
        load.set(retry);
        started
    }) {
        return;
    }
    let Some(document) = web_sys::window().and_then(|window| window.document()) else {
        return;
    };
    let Ok(script) = document.create_element("script") else {
        return;
    };
    let _ = script.set_attribute("src", "highlight.min.js");
    let settle = |ok: bool| {
        LOAD.with(|load| {
            let mut retry = load.get();
            let settled = retry.settle(ok, crate::browser::now_ms());
            load.set(retry);
            settled
        })
    };
    let loaded = Closure::<dyn Fn()>::new(move || {
        if settle(true) == Settled::Loaded {
            highlight_pending();
        }
    });
    let failed = {
        let script = script.clone();
        Closure::<dyn Fn()>::new(move || {
            settle(false);
            script.remove();
        })
    };
    let _ = script.add_event_listener_with_callback("load", loaded.as_ref().unchecked_ref());
    let _ = script.add_event_listener_with_callback("error", failed.as_ref().unchecked_ref());
    // One of them fires, once per script added.
    loaded.forget();
    failed.forget();
    if let Some(head) = document.head() {
        let _ = head.append_child(&script);
    }
}

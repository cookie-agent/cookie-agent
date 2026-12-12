//! Math typesetting with KaTeX, shipped in the bundle (`katex/`, no CDN)
//! and loaded the first time a formula is on the page. Markdown draws each
//! formula as its TeX source in an element marked `data-math` (`inline` or
//! `display`), which reads as written until KaTeX sets it; a formula KaTeX
//! cannot read shows as its source, in the error colour. A file that
//! fails to load is fetched again by the next formula that needs it, after
//! a wait (`crate::lazy_load`); until then the formulas read as source.

use std::cell::Cell;

use wasm_bindgen::{JsCast as _, JsValue, closure::Closure};

use crate::lazy_load::{Retry, Settled};

thread_local! {
    static LOAD: Cell<Retry> = Cell::new(Retry::default());
    /// Which of KaTeX's files have loaded, by [`STYLESHEET`] and [`SCRIPT`].
    static ARRIVED: Cell<u8> = const { Cell::new(0) };
}

/// KaTeX's stylesheet and script, as bits of [`ARRIVED`].
const STYLESHEET: u8 = 1;
const SCRIPT: u8 = 2;
const BOTH: u8 = STYLESHEET | SCRIPT;

const PENDING: &str = "[data-math]:not([data-typeset])";

/// The most a formula may ask to be sized, in ems, so `\rule` or `\Huge`
/// cannot cover the page.
const MAX_SIZE_EM: f64 = 20.0;

/// The most macro expansions one formula may take, so a recursive macro
/// cannot stall the page.
const MAX_EXPAND: f64 = 500.0;

fn renderer() -> Option<js_sys::Function> {
    if ARRIVED.with(Cell::get) != BOTH {
        return None;
    }
    let window = web_sys::window()?;
    let katex = js_sys::Reflect::get(&window, &JsValue::from_str("katex")).ok()?;
    if katex.is_undefined() {
        return None;
    }
    js_sys::Reflect::get(&katex, &JsValue::from_str("render"))
        .ok()?
        .dyn_into()
        .ok()
}

/// Typesets the formulas under `root` that are not set yet, loading KaTeX
/// first when it is not.
pub fn typeset_within(root: &web_sys::Element) {
    let Ok(pending) = root.query_selector_all(PENDING) else {
        return;
    };
    let is_pending = root.matches(PENDING).unwrap_or(false);
    if pending.length() == 0 && !is_pending {
        return;
    }
    let Some(render) = renderer() else {
        load();
        return;
    };
    if is_pending {
        typeset(&render, root);
    }
    for index in 0..pending.length() {
        if let Some(element) = pending
            .item(index)
            .and_then(|node| node.dyn_into::<web_sys::Element>().ok())
        {
            typeset(&render, &element);
        }
    }
}

/// Sets `element`'s TeX in its place. KaTeX builds the formula's nodes
/// itself, so their inline sizes are style properties, which the page's
/// Content-Security-Policy allows, rather than style attributes in HTML.
fn typeset(render: &js_sys::Function, element: &web_sys::Element) {
    let tex = element.text_content().unwrap_or_default();
    let display = element.get_attribute("data-math").as_deref() == Some("display");
    let options = js_sys::Object::new();
    for (key, value) in [
        ("displayMode", JsValue::from_bool(display)),
        ("throwOnError", JsValue::FALSE),
        ("strict", JsValue::from_str("ignore")),
        ("trust", JsValue::FALSE),
        ("maxSize", JsValue::from_f64(MAX_SIZE_EM)),
        ("maxExpand", JsValue::from_f64(MAX_EXPAND)),
    ] {
        let _ = js_sys::Reflect::set(&options, &JsValue::from_str(key), &value);
    }
    // The TeX it set, so a redraw of the same formula keeps it
    // ([`crate::morph`]).
    let _ = element.set_attribute("data-typeset", &tex);
    if render
        .call3(&JsValue::NULL, &JsValue::from_str(&tex), element, &options)
        .is_err()
    {
        // KaTeX gave up on it: the source stays, as written.
        element.set_text_content(Some(&tex));
    }
}

/// What waited for KaTeX to load: formulas of the transcript as they near
/// the view, as their rows would have been, and any others now.
fn typeset_pending() {
    let Some(pending) = web_sys::window()
        .and_then(|window| window.document())
        .and_then(|document| document.query_selector_all(PENDING).ok())
    else {
        return;
    };
    let Some(render) = renderer() else {
        return;
    };
    for index in 0..pending.length() {
        let Some(element) = pending
            .item(index)
            .and_then(|node| node.dyn_into::<web_sys::Element>().ok())
        else {
            continue;
        };
        if !crate::near_view::watch(&element) {
            typeset(&render, &element);
        }
    }
}

/// Adds KaTeX's stylesheet and script that have not loaded, unless they
/// are loading or a failed load's wait has not passed, and its copy handler
/// (a copied formula is its TeX) the first time; when both have arrived,
/// the page's pending formulas are typeset. A file that fails is removed,
/// for the next attempt to add again.
fn load() {
    let missing = BOTH & !ARRIVED.with(Cell::get);
    let now = crate::browser::now_ms();
    if !LOAD.with(|load| {
        let mut retry = load.get();
        let started = retry.start(now, missing.count_ones() as u8);
        load.set(retry);
        started
    }) {
        return;
    }
    let first = missing == BOTH;
    let Some(document) = web_sys::window().and_then(|window| window.document()) else {
        return;
    };
    let Some(head) = document.head() else {
        return;
    };
    let settle = |ok: bool| {
        LOAD.with(|load| {
            let mut retry = load.get();
            let settled = retry.settle(ok, crate::browser::now_ms());
            load.set(retry);
            settled
        })
    };
    let add = |tag: &str, attributes: &[(&str, &str)], file: Option<u8>| {
        let Ok(element) = document.create_element(tag) else {
            return;
        };
        for (name, value) in attributes {
            let _ = element.set_attribute(name, value);
        }
        if let Some(file) = file {
            let loaded = Closure::<dyn Fn()>::new(move || {
                ARRIVED.with(|arrived| arrived.set(arrived.get() | file));
                if settle(true) == Settled::Loaded {
                    typeset_pending();
                }
            });
            let failed = {
                let element = element.clone();
                Closure::<dyn Fn()>::new(move || {
                    settle(false);
                    element.remove();
                })
            };
            let _ =
                element.add_event_listener_with_callback("load", loaded.as_ref().unchecked_ref());
            let _ =
                element.add_event_listener_with_callback("error", failed.as_ref().unchecked_ref());
            // One of them fires, once per file added.
            loaded.forget();
            failed.forget();
        }
        let _ = head.append_child(&element);
    };
    if missing & STYLESHEET != 0 {
        add(
            "link",
            &[("rel", "stylesheet"), ("href", "katex/katex.min.css")],
            Some(STYLESHEET),
        );
    }
    if missing & SCRIPT != 0 {
        add("script", &[("src", "katex/katex.min.js")], Some(SCRIPT));
    }
    if first {
        add("script", &[("src", "katex/copy-tex.min.js")], None);
    }
}

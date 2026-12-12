//! Math typesetting with KaTeX, shipped in the bundle (`katex/`, no CDN)
//! and loaded the first time a formula is on the page. Markdown draws each
//! formula as its TeX source in an element marked `data-math` (`inline` or
//! `display`), which reads as written until KaTeX sets it; a formula KaTeX
//! cannot read shows as its source, in the error colour.

use std::cell::Cell;

use wasm_bindgen::{JsCast as _, JsValue, closure::Closure};

thread_local! {
    static LOADING: Cell<bool> = const { Cell::new(false) };
    /// How many of KaTeX's script and stylesheet have loaded (or failed).
    static ARRIVED: Cell<u8> = const { Cell::new(0) };
}

const PENDING: &str = "[data-math]:not([data-typeset])";

/// The most a formula may ask to be sized, in ems, so `\rule` or `\Huge`
/// cannot cover the page.
const MAX_SIZE_EM: f64 = 20.0;

/// The most macro expansions one formula may take, so a recursive macro
/// cannot stall the page.
const MAX_EXPAND: f64 = 500.0;

fn renderer() -> Option<js_sys::Function> {
    if ARRIVED.with(Cell::get) < 2 {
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
    let _ = element.set_attribute("data-typeset", "");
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

/// Adds KaTeX's stylesheet and script, and its copy handler (a copied
/// formula is its TeX), once; when both have arrived, the page's pending
/// formulas are typeset.
fn load() {
    if LOADING.with(|loading| loading.replace(true)) {
        return;
    }
    let Some(document) = web_sys::window().and_then(|window| window.document()) else {
        return;
    };
    let Some(head) = document.head() else {
        return;
    };
    // A failed file counts as arrived too: the formulas then stay as source
    // or set without their fonts, rather than waiting for ever.
    let arrived = Closure::<dyn Fn()>::new(|| {
        if ARRIVED.with(|arrived| {
            arrived.set(arrived.get().saturating_add(1));
            arrived.get() == 2
        }) {
            typeset_pending();
        }
    });
    let add = |tag: &str, attributes: &[(&str, &str)], counts: bool| {
        let Ok(element) = document.create_element(tag) else {
            return;
        };
        for (name, value) in attributes {
            let _ = element.set_attribute(name, value);
        }
        if counts {
            for event in ["load", "error"] {
                let _ = element
                    .add_event_listener_with_callback(event, arrived.as_ref().unchecked_ref());
            }
        }
        let _ = head.append_child(&element);
    };
    add(
        "link",
        &[("rel", "stylesheet"), ("href", "katex/katex.min.css")],
        true,
    );
    add("script", &[("src", "katex/katex.min.js")], true);
    add("script", &[("src", "katex/copy-tex.min.js")], false);
    // Fires once per file, and the page never unloads them.
    arrived.forget();
}

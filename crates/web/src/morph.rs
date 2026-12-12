//! Brings a node's children in step with new HTML by changing only what
//! differs: an element whose tag stays keeps its node, its attributes and
//! children brought up to date, and text keeps its node with the new text.
//! A block that streams keeps its header button under the pointer, so the
//! hover stays and a click that starts on it ends on it. An element with a
//! `data-key` keeps its node only while the key stays; one also marked
//! `data-keep` is then left exactly as the page made it. What the page
//! filled in stays while its source does: a formula KaTeX set
//! (`data-typeset`, its TeX the value) and highlighted code, whose text
//! that only grows is added after the highlighting, for
//! [`crate::highlight::highlight_later`] to go over. Text that only grows
//! is appended, so a selection in it stays.

use wasm_bindgen::JsCast;

/// Makes `element`'s children what `html` parses to.
pub fn patch(element: &web_sys::Element, html: &str) {
    match parse(element, html) {
        Some(parsed) => patch_children(element, &parsed),
        None => element.set_inner_html(html),
    }
}

/// Makes the `count` children of `element` from child `from` on what
/// `html` parses to, and returns how many children those are now.
pub fn patch_range(element: &web_sys::Element, from: u32, count: u32, html: &str) -> u32 {
    let Some(parsed) = parse(element, html) else {
        return count;
    };
    let all = element.child_nodes();
    let olds = (from..from + count)
        .filter_map(|at| all.item(at))
        .collect::<Vec<_>>();
    let after = all.item(from + count);
    let news = children(&parsed);
    for (at, new) in news.iter().enumerate() {
        match olds.get(at) {
            Some(kept) if patch_node(kept, new) => {}
            Some(replaced) => {
                let _ = element.replace_child(new, replaced);
            }
            None => {
                let _ = element.insert_before(new, after.as_ref());
            }
        }
    }
    for stale in olds.iter().skip(news.len()) {
        let _ = element.remove_child(stale);
    }
    u32::try_from(news.len()).unwrap_or(u32::MAX)
}

/// `html` parsed inert, for `element`'s document: nothing in it loads or
/// runs until it moves to the page.
fn parse(element: &web_sys::Element, html: &str) -> Option<web_sys::DocumentFragment> {
    let template = element
        .owner_document()?
        .create_element("template")
        .ok()?
        .dyn_into::<web_sys::HtmlTemplateElement>()
        .ok()?;
    template.set_inner_html(html);
    Some(template.content())
}

fn children(node: &web_sys::Node) -> Vec<web_sys::Node> {
    let nodes = node.child_nodes();
    (0..nodes.length())
        .filter_map(|at| nodes.item(at))
        .collect()
}

/// Patches `old`'s children into `new`'s, pairing them by position; the
/// new nodes `old` cannot keep move from `new` to the page.
fn patch_children(old: &web_sys::Node, new: &web_sys::Node) {
    let olds = children(old);
    let news = children(new);
    for (at, new) in news.iter().enumerate() {
        match olds.get(at) {
            Some(kept) if patch_node(kept, new) => {}
            Some(replaced) => {
                let _ = old.replace_child(new, replaced);
            }
            None => {
                let _ = old.append_child(new);
            }
        }
    }
    for stale in olds.iter().skip(news.len()) {
        let _ = old.remove_child(stale);
    }
}

/// Patches `old` into `new` in place: whether it could, which needs the
/// same kind of node and, for an element, the same tag.
fn patch_node(old: &web_sys::Node, new: &web_sys::Node) -> bool {
    // The same already, as most of a long block that grows is: one call
    // rather than a walk through its nodes.
    if old.is_equal_node(Some(new)) {
        return true;
    }
    if old.node_type() != new.node_type() {
        return false;
    }
    match old.node_type() {
        web_sys::Node::ELEMENT_NODE => {
            let (Some(old), Some(new)) = (
                old.dyn_ref::<web_sys::Element>(),
                new.dyn_ref::<web_sys::Element>(),
            ) else {
                return false;
            };
            if old.tag_name() != new.tag_name() || old.namespace_uri() != new.namespace_uri() {
                return false;
            }
            // A keyed element (`data-key`) is the same node only under the
            // same key: under another it is new, and plays its entry
            // animation as it arrives.
            if old.get_attribute("data-key") != new.get_attribute("data-key") {
                return false;
            }
            // A keyed element the page fills in itself (`data-keep`, such
            // as a work row's thumbnail) stays as it is while its key does.
            if old.has_attribute("data-key") && new.has_attribute("data-keep") {
                return true;
            }
            if kept_filled_in(old, new) {
                return true;
            }
            patch_attributes(old, new);
            patch_children(old, new);
            true
        }
        web_sys::Node::TEXT_NODE | web_sys::Node::COMMENT_NODE => {
            let (text, was) = (new.node_value(), old.node_value());
            match (&text, &was) {
                (text, was) if text == was => {}
                // Text that grew keeps what it held, and a selection in it.
                (Some(text), Some(was)) if text.starts_with(was.as_str()) => {
                    if let Some(old) = old.dyn_ref::<web_sys::CharacterData>() {
                        let _ = old.append_data(&text[was.len()..]);
                    }
                }
                _ => old.set_node_value(text.as_deref()),
            }
            true
        }
        _ => false,
    }
}

/// Whether `old`, which the page filled in, stays as it is for `new`, the
/// same before it was filled in: a typeset formula whose TeX stays, or
/// highlighted code whose text stays or grows. Grown code gets the new
/// text after its highlighting, and is highlighted again soon.
fn kept_filled_in(old: &web_sys::Element, new: &web_sys::Element) -> bool {
    if let Some(tex) = old.get_attribute("data-typeset") {
        return old.get_attribute("data-math") == new.get_attribute("data-math")
            && new.text_content().is_some_and(|text| text == tex);
    }
    if !old.has_attribute("data-highlighted") || old.tag_name() != "CODE" {
        return false;
    }
    // The highlighter adds its own class.
    let classes = |element: &web_sys::Element| {
        element
            .get_attribute("class")
            .unwrap_or_default()
            .split_whitespace()
            .filter(|class| *class != "hljs")
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    if classes(old) != classes(new) {
        return false;
    }
    let (Some(was), Some(text)) = (old.text_content(), new.text_content()) else {
        return false;
    };
    let Some(added) = text.strip_prefix(was.as_str()) else {
        return false;
    };
    if !added.is_empty() {
        if let Some(document) = old.owner_document() {
            let _ = old.append_child(&document.create_text_node(added));
        }
        crate::highlight::highlight_later(old);
    }
    true
}

fn attribute_names(element: &web_sys::Element) -> Vec<String> {
    element
        .get_attribute_names()
        .iter()
        .filter_map(|name| name.as_string())
        .collect()
}

/// Gives `old` exactly `new`'s attributes, setting only those that differ.
fn patch_attributes(old: &web_sys::Element, new: &web_sys::Element) {
    for name in attribute_names(old) {
        if !new.has_attribute(&name) {
            let _ = old.remove_attribute(&name);
        }
    }
    for name in attribute_names(new) {
        let value = new.get_attribute(&name);
        if old.get_attribute(&name) != value {
            let _ = old.set_attribute(&name, value.as_deref().unwrap_or_default());
        }
    }
}

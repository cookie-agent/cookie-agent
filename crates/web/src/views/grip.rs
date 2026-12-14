//! A phone sheet's grip, and the drag that moves the sheet by it: the grip
//! strip (and, for the session's sheet, its heading) follows a finger,
//! mouse, or pen down and up. Let go past a third of the sheet, or flick it
//! down, and the sheet closes; drag it up, or tap the grip, and a sheet with
//! a full height goes there and back; let go earlier and it springs back
//! ([`crate::layout::grip_release`]). With reduced motion the sheet does
//! not follow, and only the release acts. The keyboard has the same: Enter
//! or Space on the grip changes the height, Down steps down (closing a
//! sheet at its own height), Up goes to full height, and Escape closes
//! every sheet already.

use leptos::{ev, prelude::*};
use wasm_bindgen::JsCast as _;

use crate::layout::{GRIP_TAP_SLOP, GripRelease, grip_release};

/// How long a closing or springing sheet takes, in ms.
const SETTLE_MS: u64 = 180;

/// One drag of a sheet by its grip, the moving sheet being the
/// `[data-drag-sheet]` around the element pressed, and its backdrop every
/// `[data-drag-scrim]`.
#[derive(Clone, Copy)]
pub(super) struct SheetDrag {
    close: Callback<()>,
    /// The sheet's full height, if it has one.
    full: Option<RwSignal<bool>>,
    /// The press: where it started, when, and on which sheet; `moving` once
    /// it went past a tap.
    press: StoredValue<Option<Drag>, LocalStorage>,
}

struct Drag {
    pointer: i32,
    y: f64,
    at: f64,
    sheet: web_sys::HtmlElement,
    moving: bool,
    /// It started on the grip, whose tap changes the height; a tap
    /// elsewhere on the heading does nothing.
    on_grip: bool,
}

/// Whether the page asks for reduced motion.
fn still() -> bool {
    crate::browser::matches("(prefers-reduced-motion: reduce)")
}

fn style(element: &web_sys::HtmlElement, property: &str, value: &str) {
    let _ = element.style().set_property(property, value);
}

fn scrims(opacity: Option<f64>) {
    let Ok(list) = document().query_selector_all("[data-drag-scrim]") else {
        return;
    };
    for index in 0..list.length() {
        if let Some(scrim) = list
            .item(index)
            .and_then(|node| node.dyn_into::<web_sys::HtmlElement>().ok())
        {
            match opacity {
                // Its fade in keeps its end state (`both`), which would
                // hold the opacity.
                Some(opacity) => {
                    style(&scrim, "animation", "none");
                    style(&scrim, "opacity", &format!("{opacity:.3}"));
                }
                // Its fade in stays off: back on, it would play again.
                None => {
                    let _ = scrim.style().remove_property("opacity");
                }
            }
        }
    }
}

/// Lets the sheet's own styles back in, after `delay` ms.
fn release_styles(sheet: web_sys::HtmlElement, delay: u64) {
    let clear = move || {
        // The sheet's rise stays off: back on, it would play again.
        for property in ["transform", "transition"] {
            let _ = sheet.style().remove_property(property);
        }
        scrims(None);
    };
    if delay == 0 {
        clear();
    } else {
        set_timeout(clear, std::time::Duration::from_millis(delay));
    }
}

impl SheetDrag {
    pub(super) fn new(close: Callback<()>, full: Option<RwSignal<bool>>) -> Self {
        Self {
            close,
            full,
            press: StoredValue::new_local(None),
        }
    }

    /// A press on the grip or the heading: a drag starts, unless it is on a
    /// control there, which keeps its own press.
    pub(super) fn down(self, event: &ev::PointerEvent) {
        if event.button() != 0 {
            return;
        }
        let Some(target) = event
            .target()
            .and_then(|target| target.dyn_into::<web_sys::Element>().ok())
        else {
            return;
        };
        let on_control = target
            .closest("button:not([data-sheet-grip]), a, input, select, textarea, [role=tab]")
            .ok()
            .flatten()
            .is_some();
        let Some(sheet) = target
            .closest("[data-drag-sheet]")
            .ok()
            .flatten()
            .and_then(|sheet| sheet.dyn_into::<web_sys::HtmlElement>().ok())
        else {
            return;
        };
        if on_control {
            return;
        }
        let on_grip = target.closest("[data-sheet-grip]").ok().flatten().is_some();
        self.press.set_value(Some(Drag {
            on_grip,
            pointer: event.pointer_id(),
            y: f64::from(event.client_y()),
            at: event.time_stamp(),
            sheet,
            moving: false,
        }));
    }

    pub(super) fn moved(self, event: &ev::PointerEvent) {
        let y = f64::from(event.client_y());
        let start = self.press.with_value(|press| {
            press
                .as_ref()
                .filter(|press| press.pointer == event.pointer_id())
                .map(|press| (press.y, press.moving, press.sheet.clone()))
        });
        let Some((from, moving, sheet)) = start else {
            return;
        };
        let dy = y - from;
        if !moving {
            if dy.abs() < GRIP_TAP_SLOP {
                return;
            }
            // Past a tap: the drag is the sheet's, wherever the pointer goes.
            if let Some(element) = event
                .current_target()
                .and_then(|target| target.dyn_into::<web_sys::Element>().ok())
            {
                let _ = element.set_pointer_capture(event.pointer_id());
            }
            self.press.update_value(|press| {
                if let Some(press) = press {
                    press.moving = true;
                }
            });
            // The sheet's rise keeps its end state (`both`), which would
            // hold it in place over the drag.
            style(&sheet, "animation", "none");
            style(&sheet, "transition", "none");
        }
        event.prevent_default();
        if still() {
            return;
        }
        // Down follows the pointer; up gives a little, a hint of the full
        // height to come.
        let shift = if dy > 0.0 { dy } else { (dy / 4.0).max(-24.0) };
        style(&sheet, "transform", &format!("translateY({shift:.1}px)"));
        let height = sheet.get_bounding_client_rect().height().max(1.0);
        scrims(Some(1.0 - (dy.max(0.0) / height).min(1.0) * 0.6));
    }

    pub(super) fn up(self, event: &ev::PointerEvent) {
        let Some(press) = self
            .press
            .try_update_value(Option::take)
            .flatten()
            .filter(|press| press.pointer == event.pointer_id())
        else {
            return;
        };
        let dy = f64::from(event.client_y()) - press.y;
        let ms = event.time_stamp() - press.at;
        let height = press.sheet.get_bounding_client_rect().height();
        let full = self.full.map(|full| full.get_untracked());
        let outcome = match grip_release(dy, ms, height, full) {
            GripRelease::Full(_) if !press.moving && !press.on_grip => GripRelease::Back,
            outcome => outcome,
        };
        self.settle(&press.sheet, outcome);
    }

    /// The browser took the gesture over: the sheet springs back.
    pub(super) fn cancel(self) {
        if let Some(press) = self.press.try_update_value(Option::take).flatten() {
            self.settle(&press.sheet, GripRelease::Back);
        }
    }

    /// The pointer's capture was lost: when the element that took it lost
    /// it (not a child giving up a finger's own capture to it), without a
    /// release, the sheet springs back.
    pub(super) fn lost(self, event: &ev::PointerEvent) {
        if event.target() == event.current_target() {
            self.cancel();
        }
    }

    fn settle(self, sheet: &web_sys::HtmlElement, outcome: GripRelease) {
        // The click after the release would land on what moved under it.
        crate::browser::swallow_next_click(400);
        let animate = !still()
            && !sheet
                .style()
                .get_property_value("transform")
                .unwrap_or_default()
                .is_empty();
        match outcome {
            GripRelease::Close if animate => {
                style(
                    sheet,
                    "transition",
                    &format!("transform {SETTLE_MS}ms ease-in"),
                );
                style(sheet, "transform", "translateY(100%)");
                scrims(Some(0.0));
                let close = self.close;
                set_timeout(
                    move || close.run(()),
                    std::time::Duration::from_millis(SETTLE_MS),
                );
                release_styles(sheet.clone(), SETTLE_MS + 20);
            }
            GripRelease::Close => {
                release_styles(sheet.clone(), 0);
                self.close.run(());
            }
            GripRelease::Full(full) => {
                if let Some(signal) = self.full {
                    signal.set(full);
                }
                self.spring(sheet, animate);
            }
            GripRelease::Back => self.spring(sheet, animate),
        }
    }

    fn spring(self, sheet: &web_sys::HtmlElement, animate: bool) {
        if animate {
            style(
                sheet,
                "transition",
                &format!("transform {SETTLE_MS}ms ease-out"),
            );
            style(sheet, "transform", "translateY(0)");
            release_styles(sheet.clone(), SETTLE_MS + 20);
        } else {
            release_styles(sheet.clone(), 0);
        }
    }

    /// The grip's keys: Enter or Space changes the height, Up goes to full
    /// height, Down steps down or closes.
    fn key(self, event: &ev::KeyboardEvent) {
        let full = self.full.map(|full| full.get_untracked());
        let outcome = match (event.key().as_str(), full) {
            ("Enter" | " ", Some(full)) => GripRelease::Full(!full),
            ("ArrowUp", Some(false)) => GripRelease::Full(true),
            ("ArrowDown", Some(true)) => GripRelease::Full(false),
            ("ArrowDown", _) => GripRelease::Close,
            _ => return,
        };
        event.prevent_default();
        match outcome {
            GripRelease::Full(full) => {
                if let Some(signal) = self.full {
                    signal.set(full);
                }
            }
            GripRelease::Close => self.close.run(()),
            GripRelease::Back => {}
        }
    }

    /// The grip: a strip 22 px tall across the sheet's top, its bar in the
    /// middle, shown where `class` says. A sheet with a full height can
    /// take the keyboard's focus on it. `wired` gives it the drag's
    /// handlers; without, what holds it has them (the session sheet's
    /// heading, with the grip in it).
    pub(super) fn grip(self, class: &'static str, wired: bool) -> impl IntoView {
        let expandable = self.full.is_some();
        let full = self.full;
        view! {
            <div
                class=format!("flex h-[22px] w-full shrink-0 cursor-grab touch-none items-center justify-center rounded-t-2xl outline-none focus-visible:ring-2 focus-visible:ring-accent active:cursor-grabbing {class}")
                data-sheet-grip
                role=expandable.then_some("button")
                tabindex=expandable.then_some("0")
                aria-label=expandable.then_some("Sheet height: Enter switches between full and half")
                aria-expanded=move || full.map(|full| full.get().to_string())
                aria-hidden=(!expandable).then_some("true")
                on:pointerdown=move |event| if wired { self.down(&event) }
                on:pointermove=move |event| if wired { self.moved(&event) }
                on:pointerup=move |event| if wired { self.up(&event) }
                on:pointercancel=move |_| if wired { self.cancel() }
                on:lostpointercapture=move |event| if wired { self.lost(&event) }
                on:keydown=move |event| self.key(&event)
            >
                <span class="h-1 w-10 rounded-full bg-line-2" aria-hidden="true"></span>
            </div>
        }
    }
}

//! The few browser services the page uses: its address, storage, history,
//! the colour scheme, visibility, installing the page as an app, and push
//! notifications. Everything here is a thin call into
//! `web_sys`; it compiles on every target but only works in a browser.

use wasm_bindgen::{JsCast as _, closure::Closure};

fn window() -> Option<web_sys::Window> {
    web_sys::window()
}

/// The page's `location.href`.
pub fn page_href() -> Option<String> {
    window()?.location().href().ok()
}

/// The page's `location.origin`.
pub fn page_origin() -> Option<String> {
    window()?.location().origin().ok()
}

/// Whether the page's own address now answers 404: a conversation share's
/// guest page asks when its socket cannot open. No answer is not a 404.
pub async fn page_is_gone() -> bool {
    let Some(window) = window() else {
        return false;
    };
    let Ok(href) = window.location().href() else {
        return false;
    };
    let Ok(answer) = wasm_bindgen_futures::JsFuture::from(window.fetch_with_str(&href)).await
    else {
        return false;
    };
    answer
        .dyn_into::<web_sys::Response>()
        .is_ok_and(|response| response.status() == 404)
}

/// The page's `location.hash`, `#` included.
pub fn page_fragment() -> Option<String> {
    window()?.location().hash().ok()
}

/// Replaces the page's fragment in the address bar and history without
/// reloading; an empty `fragment` removes it.
pub fn replace_fragment(fragment: &str) {
    let Some(window) = window() else {
        return;
    };
    let location = window.location();
    let (Ok(path), Ok(search)) = (location.pathname(), location.search()) else {
        return;
    };
    if let Ok(history) = window.history() {
        // The entry keeps its state: the depth Back reads to know which of
        // the page's layers it closes.
        let state = history.state().unwrap_or(wasm_bindgen::JsValue::NULL);
        let _ =
            history.replace_state_with_url(&state, "", Some(&format!("{path}{search}{fragment}")));
    }
}

/// Replaces the page's address in the address bar and history without
/// reloading: `address` is its path, query, and fragment.
pub fn replace_address(address: &str) {
    if let Some(history) = window().and_then(|window| window.history().ok()) {
        let _ = history.replace_state_with_url(&wasm_bindgen::JsValue::NULL, "", Some(address));
    }
}

fn local_storage() -> Option<web_sys::Storage> {
    window()?.local_storage().ok().flatten()
}

fn session_storage() -> Option<web_sys::Storage> {
    window()?.session_storage().ok().flatten()
}

/// A value from `localStorage`.
pub fn load(key: &str) -> Option<String> {
    local_storage()?.get_item(key).ok().flatten()
}

/// Keeps a value in `localStorage`; a page without storage keeps nothing.
pub fn store(key: &str, value: &str) {
    if let Some(storage) = local_storage() {
        let _ = storage.set_item(key, value);
    }
}

/// Removes a value from `localStorage`.
pub fn forget(key: &str) {
    if let Some(storage) = local_storage() {
        let _ = storage.remove_item(key);
    }
}

/// Calls `changed` with the new value whenever another tab of this page
/// changes `key` in `localStorage`; `None` when it removed it.
pub fn on_stored_change(key: &'static str, changed: impl Fn(Option<String>) + 'static) {
    let Some(window) = window() else {
        return;
    };
    let listener = Listener::add(window.into(), "storage", move |event| {
        let Some(event) = event.dyn_ref::<web_sys::StorageEvent>() else {
            return;
        };
        if event.key().as_deref() == Some(key) {
            changed(event.new_value());
        }
    });
    if let Some(listener) = listener {
        listener.keep();
    }
}

/// A value from this tab's `sessionStorage`.
pub fn load_tab(key: &str) -> Option<String> {
    session_storage()?.get_item(key).ok().flatten()
}

/// Keeps a value in this tab's `sessionStorage`.
pub fn store_tab(key: &str, value: &str) {
    if let Some(storage) = session_storage() {
        let _ = storage.set_item(key, value);
    }
}

/// Removes a value from this tab's `sessionStorage`.
pub fn forget_tab(key: &str) {
    if let Some(storage) = session_storage() {
        let _ = storage.remove_item(key);
    }
}

/// An event listener added by this module; [`Listener::remove`] takes it
/// away, and [`Listener::keep`] leaves it for the life of the page.
pub struct Listener {
    target: web_sys::EventTarget,
    event: &'static str,
    callback: Closure<dyn Fn(web_sys::Event)>,
}

impl Listener {
    fn add(
        target: web_sys::EventTarget,
        event: &'static str,
        callback: impl Fn(web_sys::Event) + 'static,
    ) -> Option<Self> {
        let callback = Closure::<dyn Fn(web_sys::Event)>::new(callback);
        target
            .add_event_listener_with_callback(event, callback.as_ref().unchecked_ref())
            .ok()?;
        Some(Self {
            target,
            event,
            callback,
        })
    }

    /// Removes the listener.
    pub fn remove(self) {
        let _ = self.target.remove_event_listener_with_callback(
            self.event,
            self.callback.as_ref().unchecked_ref(),
        );
    }

    /// Leaves the listener on for as long as the page lives. Only for
    /// listeners the app registers once at startup.
    pub fn keep(self) {
        self.callback.forget();
    }
}

fn dark_query() -> Option<web_sys::MediaQueryList> {
    window()?
        .match_media("(prefers-color-scheme: dark)")
        .ok()
        .flatten()
}

/// Whether the system prefers a dark colour scheme.
pub fn system_prefers_dark() -> bool {
    dark_query().is_some_and(|query| query.matches())
}

/// Calls `changed` whenever the system's colour scheme changes, for as long
/// as the page lives. Called once, at startup.
pub fn on_system_scheme_change(changed: impl Fn() + 'static) {
    let Some(query) = dark_query() else {
        return;
    };
    if let Some(listener) = Listener::add(query.into(), "change", move |_| changed()) {
        listener.keep();
    }
}

/// Turns the dark palette on or off: the `dark` class on `<html>`, which
/// Tailwind's `dark:` variant follows.
pub fn set_dark(dark: bool) {
    let Some(root) = window()
        .and_then(|window| window.document())
        .and_then(|document| document.document_element())
    else {
        return;
    };
    let classes = root.class_list();
    let _ = if dark {
        classes.add_1("dark")
    } else {
        classes.remove_1("dark")
    };
    set_theme_color(if dark { THEME_DARK } else { THEME_LIGHT });
}

/// The browser's colour around the page (`theme-color`) in the light and
/// the dark theme: Quiet Ink's light and dark surface, as in `index.html` and
/// the manifest.
const THEME_LIGHT: &str = "#ffffff";
const THEME_DARK: &str = "#0e0e10";

/// Sets every `theme-color` of the page to `colour`, so the browser's bar,
/// or an installed app's title bar, follows the user's theme rather than
/// only the system's.
fn set_theme_color(colour: &str) {
    let Some(metas) = window()
        .and_then(|window| window.document())
        .and_then(|document| document.query_selector_all("meta[name=theme-color]").ok())
    else {
        return;
    };
    for index in 0..metas.length() {
        if let Some(meta) = metas
            .item(index)
            .and_then(|node| node.dyn_into::<web_sys::Element>().ok())
        {
            let _ = meta.set_attribute("content", colour);
        }
    }
}

/// `window[name]`, `undefined` outside a browser.
fn window_value(name: &str) -> wasm_bindgen::JsValue {
    window()
        .and_then(|window| js_sys::Reflect::get(&window, &name.into()).ok())
        .unwrap_or(wasm_bindgen::JsValue::UNDEFINED)
}

/// Keeps the daemon's page ticket in the `cookie_page_ticket` cookie, on
/// the page's own directory, so the plugin pages the daemon serves below
/// it open (`docs/site/specs/plugin-web-ui.md` section 4). `SameSite=Lax`
/// lets an OAuth provider's redirect back carry it.
pub fn set_page_ticket(ticket: &str) {
    let Some(window) = window() else {
        return;
    };
    let location = window.location();
    let path = location.pathname().unwrap_or_default();
    let directory = match path.rfind('/') {
        Some(slash) => &path[..=slash],
        None => "/",
    };
    let secure = location
        .protocol()
        .is_ok_and(|protocol| protocol == "https:");
    let cookie = format!(
        "{}={ticket}; Path={directory}; SameSite=Lax; Max-Age=34560000{}",
        cookie_agent_client_state::plugins::PAGE_TICKET_COOKIE,
        if secure { "; Secure" } else { "" },
    );
    if let Some(document) = window
        .document()
        .and_then(|document| document.dyn_into::<web_sys::HtmlDocument>().ok())
    {
        let _ = document.set_cookie(&cookie);
    }
}

/// Whether the page is a secure context (HTTPS, or `localhost` and
/// `127.0.0.1`), which installing it and its service worker need.
pub fn is_secure_context() -> bool {
    window().is_some_and(|window| window.is_secure_context())
}

/// The build this page is: the stamp `scripts/build-web.sh` writes into
/// its `<meta name="cookie-web-build">`; `None` for an unstamped page.
pub fn page_build() -> Option<String> {
    let content = window()?
        .document()?
        .query_selector(r#"meta[name="cookie-web-build"]"#)
        .ok()??
        .get_attribute("content")?;
    (!content.is_empty() && content != "source").then_some(content)
}

/// Reloads the page on its daemon's newer build: asks the service worker
/// to update, waits until the new worker takes over or two seconds have
/// passed, and reloads.
pub async fn update_and_reload() {
    let Some(window) = window() else {
        return;
    };
    let took_over = std::rc::Rc::new(std::cell::Cell::new(false));
    let listener = {
        let took_over = std::rc::Rc::clone(&took_over);
        Closure::<dyn FnMut()>::new(move || took_over.set(true))
    };
    let navigator = window.navigator();
    if property(&navigator, "serviceWorker").is_some() {
        let container = navigator.service_worker();
        let _ = container.add_event_listener_with_callback(
            "controllerchange",
            listener.as_ref().unchecked_ref(),
        );
        wasm_bindgen_futures::spawn_local(async move {
            if let Ok(registration) = settle(container.get_registration().into()).await
                && let Ok(update) = call_method(&registration, "update", &[])
            {
                let _ = settle(update).await;
            }
        });
    }
    for _ in 0..20 {
        if took_over.get() {
            break;
        }
        gloo_timers::future::sleep(std::time::Duration::from_millis(100)).await;
    }
    let _ = window.location().reload();
}

/// Registers the page's service worker, `sw.js` beside it, which keeps the
/// page's files for opening it offline and makes it installable
/// (`docs/site/specs/offline-web-app.md`). Only a secure page can; the
/// browser checks it for a new build on every load, past its HTTP cache.
pub fn register_service_worker() {
    let Some(window) = window().filter(web_sys::Window::is_secure_context) else {
        return;
    };
    let navigator = window.navigator();
    // A private window may have no service workers, and a sandboxed page
    // throws on reading them (the guest page).
    if property(&navigator, "serviceWorker").is_none() {
        return;
    }
    let options = web_sys::RegistrationOptions::new();
    options.set_update_via_cache(web_sys::ServiceWorkerUpdateViaCache::None);
    let registered = navigator
        .service_worker()
        .register_with_options("sw.js", &options);
    wasm_bindgen_futures::spawn_local(async move {
        let _ = wasm_bindgen_futures::JsFuture::from(registered).await;
    });
}

/// Whether the page runs as an installed app: in a standalone window, or
/// from an iOS home screen (`navigator.standalone`).
pub fn is_standalone() -> bool {
    matches(STANDALONE_QUERY)
        || window()
            .and_then(|window| js_sys::Reflect::get(&window.navigator(), &"standalone".into()).ok())
            .is_some_and(|standalone| standalone.is_truthy())
}

/// The media query an installed app's window matches.
pub const STANDALONE_QUERY: &str = "(display-mode: standalone)";

/// The browser's `navigator.userAgent` and `navigator.maxTouchPoints`.
pub fn user_agent() -> (String, i32) {
    window().map_or_else(Default::default, |window| {
        let navigator = window.navigator();
        (
            navigator.user_agent().unwrap_or_default(),
            navigator.max_touch_points(),
        )
    })
}

/// Whether the browser handed the page an install prompt it has not used
/// yet; `index.html` keeps it as `window.cookieInstallPrompt`.
pub fn install_prompt_ready() -> bool {
    window_value("cookieInstallPrompt").is_object()
}

/// Whether the browser said it installed the page during this visit.
pub fn app_installed() -> bool {
    window_value("cookieInstalled").is_truthy()
}

/// Calls `changed` whenever the browser offers to install the page or
/// installs it, for as long as the page lives. Called once, at startup.
pub fn on_install_change(changed: impl Fn() + 'static) {
    let Some(window) = window() else {
        return;
    };
    if let Some(listener) = Listener::add(window.into(), "cookie-install", move |_| changed()) {
        listener.keep();
    }
}

/// Opens the browser's install prompt, which it offers once: call it from
/// the click that asks for it. Resolves to whether the user installed the
/// page; `None` without a prompt.
pub fn prompt_install() -> Option<impl std::future::Future<Output = bool>> {
    let window = window()?;
    let event = window_value("cookieInstallPrompt");
    if !event.is_object() {
        return None;
    }
    let _ = js_sys::Reflect::set(
        &window,
        &"cookieInstallPrompt".into(),
        &wasm_bindgen::JsValue::NULL,
    );
    let prompt = js_sys::Reflect::get(&event, &"prompt".into())
        .ok()?
        .dyn_into::<js_sys::Function>()
        .ok()?;
    prompt.call0(&event).ok()?;
    let choice = js_sys::Reflect::get(&event, &"userChoice".into())
        .ok()
        .and_then(|choice| choice.dyn_into::<js_sys::Promise>().ok());
    Some(async move {
        let Some(choice) = choice else {
            return false;
        };
        wasm_bindgen_futures::JsFuture::from(choice)
            .await
            .ok()
            .and_then(|choice| js_sys::Reflect::get(&choice, &"outcome".into()).ok())
            .and_then(|outcome| outcome.as_string())
            .is_some_and(|outcome| outcome == "accepted")
    })
}

/// Calls `shown` whenever the page becomes visible again, as a phone's tab
/// does after it was suspended, for as long as the page lives, with how
/// long it was hidden in milliseconds. Called once, at startup.
pub fn on_visible(shown: impl Fn(f64) + 'static) {
    let Some(document) = window().and_then(|window| window.document()) else {
        return;
    };
    let watched = document.clone();
    let hidden_at = std::cell::Cell::new(None::<f64>);
    let listener = Listener::add(document.into(), "visibilitychange", move |_| {
        if watched.visibility_state() == web_sys::VisibilityState::Visible {
            let hidden_for = hidden_at.take().map_or(0.0, |at| (now_ms() - at).max(0.0));
            shown(hidden_for);
        } else if hidden_at.get().is_none() {
            hidden_at.set(Some(now_ms()));
        }
    });
    if let Some(listener) = listener {
        listener.keep();
    }
}

/// Calls `leaving` whenever the page is hidden or going away
/// (`visibilitychange` to hidden, `pagehide`): a phone may close a hidden
/// page without warning, so what is not saved yet is saved now. Called once,
/// at startup.
pub fn on_leaving(leaving: impl Fn() + 'static) {
    let (Some(window), Some(document)) = (window(), window().and_then(|window| window.document()))
    else {
        return;
    };
    let leaving = std::rc::Rc::new(leaving);
    let watched = document.clone();
    let hidden = std::rc::Rc::clone(&leaving);
    if let Some(listener) = Listener::add(document.into(), "visibilitychange", move |_| {
        if watched.visibility_state() == web_sys::VisibilityState::Hidden {
            hidden();
        }
    }) {
        listener.keep();
    }
    if let Some(listener) = Listener::add(window.into(), "pagehide", move |_| leaving()) {
        listener.keep();
    }
}

/// Reloads the page.
pub fn reload() {
    if let Some(window) = window() {
        let _ = window.location().reload();
    }
}

/// Calls `resumed` whenever the page may have lost its connection without
/// being told: the network came back, the page came back from the
/// back-forward cache, or the machine woke from sleep, which a desktop
/// app window that stayed in front sees no `visibilitychange` for. A
/// socket that died across any of them stays open to the page, and what
/// it sends goes unanswered. Called once, at startup.
pub fn on_resumed(resumed: impl Fn() + 'static) {
    /// How often the page notes the time, to see a sleep in.
    const TICK: std::time::Duration = std::time::Duration::from_secs(5);
    /// How far past its tick the page wakes before it counts as a sleep.
    /// A hidden tab's timers run as rarely as once a minute; one check a
    /// minute there costs a status request.
    const SLEPT_MS: f64 = 30_000.0;
    let Some(window) = window() else {
        return;
    };
    let resumed = std::rc::Rc::new(resumed);
    for event in ["online", "pageshow"] {
        let resumed = std::rc::Rc::clone(&resumed);
        if let Some(listener) = Listener::add(window.clone().into(), event, move |_| resumed()) {
            listener.keep();
        }
    }
    // Timers stop while the machine sleeps, so the first tick after it
    // comes late.
    wasm_bindgen_futures::spawn_local(async move {
        let mut last = now_ms();
        loop {
            gloo_timers::future::sleep(TICK).await;
            let now = now_ms();
            if now - last > SLEPT_MS {
                resumed();
            }
            last = now;
        }
    });
}

/// Copies `text` with `navigator.clipboard`, which browsers offer only on
/// a secure page (HTTPS or localhost); `false` when it did not copy.
pub async fn copy_text(text: &str) -> bool {
    let Some(window) = window().filter(web_sys::Window::is_secure_context) else {
        return false;
    };
    let promise = window.navigator().clipboard().write_text(text);
    wasm_bindgen_futures::JsFuture::from(promise).await.is_ok()
}

/// Whether the element `section` finds has come up into the upper half of
/// the scrolling element `scroller` finds, or `scroller` has reached its end.
#[must_use]
pub fn scrolled_to(scroller: &str, section: &str) -> bool {
    let Some(document) = window().and_then(|window| window.document()) else {
        return false;
    };
    let find = |selector: &str| document.query_selector(selector).ok().flatten();
    let (Some(scroller), Some(section)) = (find(scroller), find(section)) else {
        return false;
    };
    let view = scroller.get_bounding_client_rect();
    let at_end = scroller.scroll_top() > 0
        && scroller.scroll_top() + scroller.client_height() >= scroller.scroll_height() - 2;
    at_end || section.get_bounding_client_rect().top() - view.top() < view.height() / 2.0
}

/// Frames a page of older history takes to draw: its rows, then their mark
/// as drawn two frames on.
const PAGE_ARRIVAL_FRAMES: u32 = 4;

/// Turns the transcript's scroll anchoring off while the page of older history
/// before `before` draws. Rows arriving above a reversed scroller move nothing
/// by themselves, but Chrome's anchoring then moves the view with them, up to
/// the very top if it rested there, which reads the next page. Anchoring comes
/// back for what it is for: a reply growing below the view.
pub fn page_arriving(before: u64) {
    let Some(transcript) = window()
        .and_then(|window| window.document())
        .and_then(|document| document.get_element_by_id("transcript"))
    else {
        return;
    };
    let mark = before.to_string();
    let _ = transcript.set_attribute("data-page-arriving", &mark);
    after_frames(PAGE_ARRIVAL_FRAMES, move || {
        // A later page's own mark waits for its own frames.
        if transcript.get_attribute("data-page-arriving").as_deref() == Some(mark.as_str()) {
            let _ = transcript.remove_attribute("data-page-arriving");
        }
    });
}

/// Turns the transcript's scroll anchoring off while rows the window
/// mounts above the view draw, as [`page_arriving`] does for a page.
pub fn rows_arriving() {
    page_arriving(u64::MAX);
}

/// Runs `then` after `frames` animation frames.
fn after_frames(frames: u32, then: impl FnOnce() + 'static) {
    if frames == 0 {
        then();
    } else {
        leptos::prelude::request_animation_frame(move || after_frames(frames - 1, then));
    }
}

/// Scrolls to the top of the element `selector` finds, on the
/// next frame.
pub fn jump(selector: &str) {
    let selector = selector.to_owned();
    leptos::prelude::request_animation_frame(move || {
        if let Some(element) = window()
            .and_then(|window| window.document())
            .and_then(|document| document.query_selector(&selector).ok().flatten())
        {
            let options = web_sys::ScrollIntoViewOptions::new();
            options.set_block(web_sys::ScrollLogicalPosition::Start);
            element.scroll_into_view_with_scroll_into_view_options(&options);
        }
    });
}

/// Scrolls the element `selector` finds into view on the next frame, as
/// little as it takes.
pub fn reveal(selector: &str) {
    let selector = selector.to_owned();
    leptos::prelude::request_animation_frame(move || {
        if let Some(element) = window()
            .and_then(|window| window.document())
            .and_then(|document| document.query_selector(&selector).ok().flatten())
        {
            let options = web_sys::ScrollIntoViewOptions::new();
            options.set_block(web_sys::ScrollLogicalPosition::Nearest);
            element.scroll_into_view_with_scroll_into_view_options(&options);
        }
    });
}

/// Selects the text of the text field `id`, for the user to copy.
pub fn select_text(id: &str) {
    if let Some(field) = window()
        .and_then(|window| window.document())
        .and_then(|document| document.get_element_by_id(id))
        .and_then(|element| element.dyn_into::<web_sys::HtmlTextAreaElement>().ok())
    {
        let _ = field.focus();
        field.select();
    }
}

/// A `touchmove` listener on the window that keeps the page from
/// scrolling under a finger while it drags something; [`TouchHold::remove`]
/// takes it away.
pub struct TouchHold {
    listener: Closure<dyn Fn(web_sys::Event)>,
}

/// Holds the page still under a moving finger whenever `holds()` says so.
/// The listener is not passive, or the browser would scroll regardless;
/// the browser decides at a move's first event, so a finger that moves
/// before `holds()` turns true scrolls as usual.
pub fn hold_touch_scroll(holds: impl Fn() -> bool + 'static) -> Option<TouchHold> {
    let window = window()?;
    let listener = Closure::<dyn Fn(web_sys::Event)>::new(move |event: web_sys::Event| {
        if holds() && event.cancelable() {
            event.prevent_default();
        }
    });
    let options = web_sys::AddEventListenerOptions::new();
    options.set_passive(false);
    window
        .add_event_listener_with_callback_and_add_event_listener_options(
            "touchmove",
            listener.as_ref().unchecked_ref(),
            &options,
        )
        .ok()?;
    Some(TouchHold { listener })
}

impl TouchHold {
    pub fn remove(self) {
        if let Some(window) = window() {
            let _ = window.remove_event_listener_with_callback(
                "touchmove",
                self.listener.as_ref().unchecked_ref(),
            );
        }
    }
}

/// Swallows the click the browser sends after a gesture the page already
/// acted on (a sheet's grip, tapped or dragged): it lands where the
/// pointer let go, on whatever moved under it since (the backdrop of a
/// sheet that just shrank). The browser's clicks within `ms` ms.
pub fn swallow_next_click(ms: u64) {
    let Some(window) = window() else {
        return;
    };
    // Only the browser's own click, never one a script sends.
    let listener = Closure::<dyn Fn(web_sys::Event)>::new(move |event: web_sys::Event| {
        if event.is_trusted() {
            event.prevent_default();
            event.stop_immediate_propagation();
        }
    });
    let options = web_sys::AddEventListenerOptions::new();
    options.set_capture(true);
    if window
        .add_event_listener_with_callback_and_add_event_listener_options(
            "click",
            listener.as_ref().unchecked_ref(),
            &options,
        )
        .is_err()
    {
        return;
    }
    leptos::prelude::set_timeout(
        move || {
            if let Some(window) = self::window() {
                let _ = window.remove_event_listener_with_callback_and_bool(
                    "click",
                    listener.as_ref().unchecked_ref(),
                    true,
                );
            }
            drop(listener);
        },
        std::time::Duration::from_millis(ms),
    );
}

/// Marks the page as pressed, or not: while it is, nothing on the page can
/// be selected (`html.pressing` in the style sheet). A phone otherwise
/// selects the words under and around a finger held on a row, and extends
/// that selection as the finger drags. Pressing also clears what is
/// selected; letting go touches nothing else, since every pointer release
/// on the page lets go, and clearing the selection then would take the
/// focus from a field just clicked.
pub fn set_pressing(pressing: bool) {
    let Some(window) = window() else {
        return;
    };
    let Some(root) = window
        .document()
        .and_then(|document| document.document_element())
    else {
        return;
    };
    let classes = root.class_list();
    if !pressing {
        if classes.contains("pressing") {
            let _ = classes.remove_1("pressing");
        }
        return;
    }
    let _ = classes.add_1("pressing");
    if let Ok(Some(selection)) = window.get_selection() {
        let _ = selection.remove_all_ranges();
    }
}

/// Refuses every text selection that starts while `holds`, until removed.
pub fn hold_selection(holds: impl Fn() -> bool + 'static) -> Option<SelectionHold> {
    let document = window()?.document()?;
    let listener = Closure::<dyn Fn(web_sys::Event)>::new(move |event: web_sys::Event| {
        if holds() {
            event.prevent_default();
        }
    });
    document
        .add_event_listener_with_callback_and_bool(
            "selectstart",
            listener.as_ref().unchecked_ref(),
            true,
        )
        .ok()?;
    Some(SelectionHold { listener })
}

/// A listener [`hold_selection`] added.
pub struct SelectionHold {
    listener: Closure<dyn Fn(web_sys::Event)>,
}

impl SelectionHold {
    pub fn remove(self) {
        if let Some(document) = window().and_then(|window| window.document()) {
            let _ = document.remove_event_listener_with_callback_and_bool(
                "selectstart",
                self.listener.as_ref().unchecked_ref(),
                true,
            );
        }
    }
}

/// The `attribute` of the element `selector` matches that is at `x`, `y`
/// in the viewport or holds what is: what a drag is over.
pub fn attribute_at(x: f64, y: f64, selector: &str, attribute: &str) -> Option<String> {
    // A viewport coordinate is far inside `f32`.
    let element = window()?
        .document()?
        .element_from_point(x as f32, y as f32)?;
    element.closest(selector).ok()??.get_attribute(attribute)
}

/// Scrolls the element `selector` matches when `y` is near its top or
/// bottom edge, so a drag reaches what is out of view.
pub fn scroll_near_edge(selector: &str, y: f64) {
    if let Some(element) = window()
        .and_then(|window| window.document())
        .and_then(|document| document.query_selector(selector).ok().flatten())
    {
        scroll_element_near_edge(&element, y);
    }
}

/// Scrolls `element` when `y` is near its top or bottom edge, as
/// [`scroll_near_edge`] does.
pub fn scroll_element_near_edge(element: &web_sys::Element, y: f64) {
    const EDGE: f64 = 48.0;
    const STEP: f64 = 12.0;
    let frame = element.get_bounding_client_rect();
    if y < frame.top() + EDGE {
        element.scroll_by_with_x_and_y(0.0, -STEP);
    } else if y > frame.bottom() - EDGE {
        element.scroll_by_with_x_and_y(0.0, STEP);
    }
}

/// Keeps `--app-height` on `<html>` at the visual viewport's height, which a
/// phone's on-screen keyboard shrinks while the layout viewport (and
/// `100dvh`) may not, so the composer and an open sheet stay above the
/// keyboard. The page's frame and sheets size themselves from it. A pinch
/// zoom shrinks the visual viewport too, without the keyboard: the frame
/// keeps the height it had unzoomed, so the zoom magnifies the page rather
/// than laying it out again at a fraction of the screen. Called once, at
/// startup.
pub fn follow_visual_viewport() {
    let Some(window) = window() else {
        return;
    };
    let Some(viewport) = window.visual_viewport() else {
        return;
    };
    let update = {
        let viewport = viewport.clone();
        let window = window.clone();
        move || {
            if (viewport.scale() - 1.0).abs() > 0.01 {
                return;
            }
            let Some(root) = window
                .document()
                .and_then(|document| document.document_element())
                .and_then(|root| root.dyn_into::<web_sys::HtmlElement>().ok())
            else {
                return;
            };
            let _ = root
                .style()
                .set_property("--app-height", &format!("{}px", viewport.height()));
            // A browser that scrolled the page to show the focused field
            // leaves the frame where it was; bring it back.
            if viewport.offset_top() > 0.0 {
                window.scroll_to_with_x_and_y(0.0, 0.0);
            }
        }
    };
    update();
    if let Some(listener) = Listener::add(viewport.into(), "resize", move |_| update()) {
        listener.keep();
    }
}

/// The media query a phone matches: narrower than Tailwind's `sm`.
pub const PHONE_QUERY: &str = "(max-width: 39.99rem)";

/// The media query a desktop matches: Tailwind's `lg` and wider, where the
/// sessions sidebar is pinned beside the transcript.
pub const DESKTOP_QUERY: &str = "(min-width: 64rem)";

/// The media query a touch screen matches: its pointer is a finger, coarse
/// and unable to hover, and its keyboard is the one on the screen.
pub const TOUCH_QUERY: &str = "(pointer: coarse) and (hover: none)";

fn media_query(query: &str) -> Option<web_sys::MediaQueryList> {
    window()?.match_media(query).ok().flatten()
}

/// Whether the page matches the media `query` now.
pub fn matches(query: &str) -> bool {
    media_query(query).is_some_and(|list| list.matches())
}

/// Whether `event` (a `contextmenu`, say) came from a finger, whose long
/// press the page handles itself, rather than a mouse or a pen.
pub fn from_touch(event: &web_sys::MouseEvent) -> bool {
    js_sys::Reflect::get(event, &"pointerType".into())
        .ok()
        .and_then(|kind| kind.as_string())
        .is_some_and(|kind| kind == "touch")
}

/// Calls `changed` with whether the page matches `query` whenever that
/// changes, until the returned listener is removed.
pub fn on_media_change(query: &str, changed: impl Fn(bool) + 'static) -> Option<Listener> {
    let list = media_query(query)?;
    let watched = list.clone();
    Listener::add(list.into(), "change", move |_| changed(watched.matches()))
}

/// Adds a history entry for the page as it is, carrying `depth`: how many
/// of the page's layers are open with it. Browser Back then returns to the
/// entry below instead of leaving the page.
pub fn push_history(depth: usize) {
    if let Some(history) = window().and_then(|window| window.history().ok()) {
        let _ = history.push_state(&wasm_bindgen::JsValue::from(depth as f64), "");
    }
}

/// Goes `steps` entries back in the history.
pub fn history_back(steps: usize) {
    if let Some(history) = window().and_then(|window| window.history().ok()) {
        let _ = history.go_with_delta(-(steps as i32));
    }
}

/// Calls `arrived` with the depth of the history entry the browser moved
/// to (0 for one the page did not add), until the returned listener is
/// removed.
pub fn on_history_move(arrived: impl Fn(usize) + 'static) -> Option<Listener> {
    Listener::add(window()?.into(), "popstate", move |event| {
        let depth = event
            .unchecked_into::<web_sys::PopStateEvent>()
            .state()
            .as_f64()
            .map_or(0, |depth| depth as usize);
        arrived(depth);
    })
}

/// `target[name]`, `None` when it is undefined or null.
fn property(target: &wasm_bindgen::JsValue, name: &str) -> Option<wasm_bindgen::JsValue> {
    js_sys::Reflect::get(target, &name.into())
        .ok()
        .filter(|value| !value.is_undefined() && !value.is_null())
}

/// Calls `target[name](...arguments)`.
fn call_method(
    target: &wasm_bindgen::JsValue,
    name: &str,
    arguments: &[wasm_bindgen::JsValue],
) -> Result<wasm_bindgen::JsValue, wasm_bindgen::JsValue> {
    let function = property(target, name)
        .ok_or_else(|| wasm_bindgen::JsValue::from_str(&format!("no {name}")))?
        .dyn_into::<js_sys::Function>()?;
    let list = js_sys::Array::new();
    for argument in arguments {
        list.push(argument);
    }
    function.apply(target, &list)
}

/// Awaits `value` as a promise (a plain value resolves at once).
async fn settle(
    value: wasm_bindgen::JsValue,
) -> Result<wasm_bindgen::JsValue, wasm_bindgen::JsValue> {
    wasm_bindgen_futures::JsFuture::from(js_sys::Promise::resolve(&value)).await
}

/// Whether the browser can push to the page: a secure page with a service
/// worker, `PushManager`, and `Notification`.
pub fn push_supported() -> bool {
    let Some(window) = window().filter(web_sys::Window::is_secure_context) else {
        return false;
    };
    let navigator: wasm_bindgen::JsValue = window.navigator().into();
    let window: wasm_bindgen::JsValue = window.into();
    property(&navigator, "serviceWorker").is_some()
        && property(&window, "PushManager").is_some()
        && property(&window, "Notification").is_some()
}

/// `Notification.permission`: `default`, `granted`, or `denied`.
pub fn notification_permission() -> String {
    window()
        .and_then(|window| property(&window.into(), "Notification"))
        .and_then(|notification| property(&notification, "permission"))
        .and_then(|permission| permission.as_string())
        .unwrap_or_else(|| "default".to_owned())
}

/// Asks for notification permission; call it from a click. The answer is
/// what [`notification_permission`] then says.
pub async fn request_notification_permission() -> String {
    if let Some(notification) = window().and_then(|window| property(&window.into(), "Notification"))
        && let Ok(asked) = call_method(&notification, "requestPermission", &[])
        && let Ok(answer) = settle(asked).await
        && let Some(answer) = answer.as_string()
    {
        return answer;
    }
    notification_permission()
}

/// The page's service worker registration, once it is active.
async fn worker_registration() -> Option<wasm_bindgen::JsValue> {
    let window = window().filter(web_sys::Window::is_secure_context)?;
    let container = property(&window.navigator().into(), "serviceWorker")?;
    let ready = property(&container, "ready")?;
    let ready = std::pin::pin!(settle(ready));
    let timeout = std::pin::pin!(gloo_timers::future::sleep(std::time::Duration::from_secs(
        10
    )));
    match futures_util::future::select(ready, timeout).await {
        futures_util::future::Either::Left((Ok(registration), _)) => Some(registration),
        _ => None,
    }
}

/// This browser's push subscription for the page.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct BrowserPushSubscription {
    pub endpoint: String,
    pub p256dh: String,
    pub auth: String,
    /// The application server key it was made with, base64url.
    pub key: Option<String>,
}

fn read_subscription(subscription: &wasm_bindgen::JsValue) -> Option<BrowserPushSubscription> {
    use base64::Engine as _;
    let json = js_sys::JSON::stringify(subscription).ok()?.as_string()?;
    let json: serde_json::Value = serde_json::from_str(&json).ok()?;
    let key = property(subscription, "options")
        .and_then(|options| property(&options, "applicationServerKey"))
        .map(|key| js_sys::Uint8Array::new(&key).to_vec())
        .map(|bytes| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes));
    Some(BrowserPushSubscription {
        endpoint: json["endpoint"].as_str()?.to_owned(),
        p256dh: json["keys"]["p256dh"].as_str()?.to_owned(),
        auth: json["keys"]["auth"].as_str()?.to_owned(),
        key,
    })
}

/// This browser's push subscription, if it has one.
pub async fn push_subscription() -> Option<BrowserPushSubscription> {
    let registration = worker_registration().await?;
    let manager = property(&registration, "pushManager")?;
    let subscription = settle(call_method(&manager, "getSubscription", &[]).ok()?)
        .await
        .ok()?;
    if subscription.is_null() || subscription.is_undefined() {
        return None;
    }
    read_subscription(&subscription)
}

/// Subscribes this browser with the daemon's `key` (base64url), replacing a
/// subscription made with another key.
pub async fn push_subscribe(key: &str) -> Result<BrowserPushSubscription, String> {
    use base64::Engine as _;
    let describe = |error: wasm_bindgen::JsValue| {
        js_sys::Reflect::get(&error, &"message".into())
            .ok()
            .and_then(|message| message.as_string())
            .or_else(|| error.as_string())
            .unwrap_or_else(|| "the browser refused".to_owned())
    };
    let registration = worker_registration()
        .await
        .ok_or_else(|| "the page's service worker is not running".to_owned())?;
    let manager = property(&registration, "pushManager")
        .ok_or_else(|| "this browser has no push".to_owned())?;
    let existing = settle(call_method(&manager, "getSubscription", &[]).map_err(describe)?)
        .await
        .map_err(describe)?;
    if !existing.is_null() && !existing.is_undefined() {
        let same = read_subscription(&existing)
            .and_then(|subscription| subscription.key)
            .is_some_and(|existing| crate::push::same_key(&existing, key));
        if !same {
            let _ = settle(call_method(&existing, "unsubscribe", &[]).map_err(describe)?).await;
        }
    }
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(key.trim_end_matches('='))
        .map_err(|_| "the daemon's key is not base64url".to_owned())?;
    let options = js_sys::Object::new();
    let _ = js_sys::Reflect::set(&options, &"userVisibleOnly".into(), &true.into());
    let _ = js_sys::Reflect::set(
        &options,
        &"applicationServerKey".into(),
        &js_sys::Uint8Array::from(bytes.as_slice()).into(),
    );
    let subscription =
        settle(call_method(&manager, "subscribe", &[options.into()]).map_err(describe)?)
            .await
            .map_err(describe)?;
    read_subscription(&subscription)
        .ok_or_else(|| "the browser's subscription has no keys".to_owned())
}

/// Removes this browser's push subscription; `true` when there was one.
pub async fn push_unsubscribe() -> bool {
    let Some(registration) = worker_registration().await else {
        return false;
    };
    let Some(manager) = property(&registration, "pushManager") else {
        return false;
    };
    let Ok(asked) = call_method(&manager, "getSubscription", &[]) else {
        return false;
    };
    let Ok(existing) = settle(asked).await else {
        return false;
    };
    if existing.is_null() || existing.is_undefined() {
        return false;
    }
    match call_method(&existing, "unsubscribe", &[]) {
        Ok(done) => settle(done).await.is_ok_and(|done| done.is_truthy()),
        Err(_) => false,
    }
}

/// Closes the notifications shown with `tag`.
pub async fn close_notifications(tag: &str) {
    let Some(registration) = worker_registration().await else {
        return;
    };
    let filter = js_sys::Object::new();
    let _ = js_sys::Reflect::set(&filter, &"tag".into(), &tag.into());
    let Ok(shown) = call_method(&registration, "getNotifications", &[filter.into()]) else {
        return;
    };
    let Ok(shown) = settle(shown).await else {
        return;
    };
    for notification in js_sys::Array::from(&shown).iter() {
        let _ = call_method(&notification, "close", &[]);
    }
}

/// Calls `open` with the session of each `open-session` message the
/// service worker posts (a notification was clicked).
pub fn on_open_session_message(open: impl Fn(String) + 'static) {
    let Some(window) = window() else {
        return;
    };
    let Some(container) = property(&window.navigator().into(), "serviceWorker") else {
        return;
    };
    let Ok(target) = container.dyn_into::<web_sys::EventTarget>() else {
        return;
    };
    let listener = Listener::add(target, "message", move |event| {
        let Some(event) = event.dyn_ref::<web_sys::MessageEvent>() else {
            return;
        };
        let data = event.data();
        if property(&data, "type")
            .and_then(|kind| kind.as_string())
            .as_deref()
            == Some("open-session")
            && let Some(session) =
                property(&data, "session").and_then(|session| session.as_string())
        {
            open(session);
        }
    });
    if let Some(listener) = listener {
        listener.keep();
    }
}

/// Whether the page is visible and its window has focus.
pub fn page_attended() -> bool {
    let Some(document) = window().and_then(|window| window.document()) else {
        return false;
    };
    document.visibility_state() == web_sys::VisibilityState::Visible
        && document.has_focus().unwrap_or(false)
}

/// Calls `changed` when the page is shown, hidden, focused, or blurred.
pub fn on_attention_change(changed: impl Fn() + 'static) {
    let Some(window) = window() else {
        return;
    };
    let changed = std::rc::Rc::new(changed);
    if let Some(document) = window.document() {
        let changed = std::rc::Rc::clone(&changed);
        if let Some(listener) =
            Listener::add(document.into(), "visibilitychange", move |_| changed())
        {
            listener.keep();
        }
    }
    for event in ["focus", "blur"] {
        let changed = std::rc::Rc::clone(&changed);
        if let Some(listener) = Listener::add(window.clone().into(), event, move |_| changed()) {
            listener.keep();
        }
    }
}

/// Calls `used` on each pointer, key, touch, or wheel input in the page.
pub fn on_user_input(used: impl Fn() + 'static) {
    let Some(window) = window() else {
        return;
    };
    let used = std::rc::Rc::new(used);
    for event in ["pointerdown", "keydown", "touchstart", "wheel"] {
        let used = std::rc::Rc::clone(&used);
        if let Some(listener) = Listener::add(window.clone().into(), event, move |_| used()) {
            listener.keep();
        }
    }
}

/// Milliseconds since the Unix epoch.
pub fn now_ms() -> f64 {
    js_sys::Date::now()
}

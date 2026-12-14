//! Where the page is, independent of the browser: the sidebar's views, the
//! Settings sections, the history entries browser Back closes, and the
//! press that offers to delete a session row on a touch screen, and where
//! a row's ⋮ menu opens. The session's ⋮ menu is [`crate::commands`].

/// A full view the sidebar switches to.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum View {
    /// The sessions and the transcript.
    #[default]
    Chat,
    /// The agent documents and their presets.
    Agents,
    /// The skills the daemon offers, and the open session's
    /// (`skill.list`).
    Skills,
    /// Every runtime's MCP servers.
    Mcp,
    /// `config.toml`, providers, MCP servers, plugins, and this browser's
    /// preferences.
    Settings,
    /// The daemon's machines and its runtimes.
    Machines,
    Memory,
    /// The daemon's cron jobs (client protocol 1.15).
    Cron,
    /// The daemon's webhooks (client protocol 1.96.0).
    Webhooks,
    /// The daemon's forwards (client protocol 1.109.0).
    Forwards,
    /// A project's assets (client protocol 1.67.0).
    Assets,
    /// The live share links (client protocol 1.86.0).
    Sharing,
    /// A machine's files (client protocol 1.112.0).
    Files,
    /// The connected daemon’s cost, tokens, and caching across sessions.
    Usage,
}

impl View {
    /// The views in the sidebar's order: Chat is the session list itself,
    /// and Settings comes at the sidebar's foot, after every other view.
    pub const ALL: [Self; 14] = [
        Self::Chat,
        Self::Assets,
        Self::Files,
        Self::Usage,
        Self::Sharing,
        Self::Agents,
        Self::Skills,
        Self::Mcp,
        Self::Machines,
        Self::Memory,
        Self::Cron,
        Self::Webhooks,
        Self::Forwards,
        Self::Settings,
    ];

    /// The view's name, as its sidebar entry and title bar say it.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Chat => "Chat",
            Self::Agents => "Agents",
            Self::Skills => "Skills",
            Self::Mcp => "MCP servers",
            Self::Settings => "Settings",
            Self::Machines => "Machines",
            Self::Memory => "Memory",
            Self::Cron => "Schedules",
            Self::Webhooks => "Webhooks",
            Self::Forwards => "Forwards",
            Self::Assets => "Assets",
            Self::Sharing => "Sharing",
            Self::Files => "Files",
            Self::Usage => "Usage",
        }
    }

    /// Where a phone shows the view's list, its first level, which opening
    /// the view shows before any of its items: Chat's sessions in the
    /// sidebar, shown as the page; the agents, the Settings sections, the
    /// memories, and the cron jobs as the page itself until one opens.
    /// Skills, MCP servers, Machines, Assets, and Sharing have no list:
    /// each is one page.
    pub const fn phone_list(self) -> Option<PhoneList> {
        match self {
            Self::Chat => Some(PhoneList::Sidebar),
            Self::Agents
            | Self::Settings
            | Self::Memory
            | Self::Cron
            | Self::Webhooks
            | Self::Forwards => Some(PhoneList::Page),
            Self::Skills
            | Self::Mcp
            | Self::Machines
            | Self::Assets
            | Self::Sharing
            | Self::Files
            | Self::Usage => None,
        }
    }

    /// The `data-view` value of its sidebar entry and page.
    pub const fn id(self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::Agents => "agents",
            Self::Skills => "skills",
            Self::Mcp => "mcp",
            Self::Settings => "settings",
            Self::Machines => "machines",
            Self::Memory => "memory",
            Self::Cron => "cron",
            Self::Webhooks => "webhooks",
            Self::Forwards => "forwards",
            Self::Assets => "assets",
            Self::Sharing => "sharing",
            Self::Files => "files",
            Self::Usage => "usage",
        }
    }
}

/// Where a phone shows a view's list; see [`View::phone_list`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PhoneList {
    /// In the sidebar, which fills the page below desktop widths.
    Sidebar,
    /// As the page, until one of its items opens over it.
    Page,
}

/// A part of the Settings view.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum SettingsSection {
    /// `config.toml`.
    Configuration,
    /// The model providers (`/connect`).
    Providers,
    Plugins,
    /// Push notifications: this browser's, and every device the daemon
    /// pushes to.
    Notifications,
    /// How the transcript shows agent work and diagnostics, kept in this
    /// browser.
    Display,
    /// This browser: installing the page as an app, and the token it
    /// keeps.
    Browser,
    /// The client's and the daemon's versions, the connection, the
    /// licenses, and the credits.
    About,
}

impl SettingsSection {
    /// The order the section list shows.
    pub const ALL: [Self; 7] = [
        Self::Configuration,
        Self::Providers,
        Self::Plugins,
        Self::Notifications,
        Self::Display,
        Self::Browser,
        Self::About,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Configuration => "Configuration",
            Self::Providers => "Providers",
            Self::Plugins => "Plugins",
            Self::Notifications => "Notifications",
            Self::Display => "Display",
            Self::Browser => "This browser",
            Self::About => "About",
        }
    }

    /// What the section holds, under its name in the list.
    pub const fn note(self) -> &'static str {
        match self {
            Self::Configuration => "the daemon's config.toml",
            Self::Providers => "connect or disconnect a model provider",
            Self::Plugins => "plugin status and restarts",
            Self::Notifications => "push notifications on this browser and your devices",
            Self::Display => "how the transcript shows agent work and diagnostics",
            Self::Browser => "installing the app and forgetting this daemon",
            Self::About => "versions, the connection, links, licenses, and credits",
        }
    }

    /// The `data-section` value of its entry.
    pub const fn id(self) -> &'static str {
        match self {
            Self::Configuration => "configuration",
            Self::Providers => "providers",
            Self::Plugins => "plugins",
            Self::Notifications => "notifications",
            Self::Display => "display",
            Self::Browser => "browser",
            Self::About => "about",
        }
    }
}

/// Something open that browser Back closes, innermost last.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Layer {
    /// A view other than Chat: Back returns to the conversation.
    View,
    /// A phone's Settings section, opened from the section list.
    Section,
    /// An item open on a page of its own under its view's list, where its
    /// editor opens over it: an open webhook.
    Item,
    /// A document, memory, or cron job open in its editor.
    Editor,
    /// The sidebar shown as the page below desktop widths, in place of
    /// the view.
    Sidebar,
    /// A sheet (the session panel among them) over the view.
    Panel,
    /// A small overlay over everything: a row's or a context menu, the
    /// media viewer.
    Transient,
}

/// What the page does to the browser's history so that it holds one entry
/// per open layer.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum HistoryStep {
    /// Nothing: the history matches.
    Keep,
    /// Push an entry for each of these, in order.
    Push(Vec<Layer>),
    /// Go back this many entries: their layers closed by other means than
    /// Back. Whatever must be pushed after is reconciled once the browser
    /// arrives.
    Back(usize),
}

/// The step from the layers the history holds entries for (`pushed`) to
/// the layers open now (`open`).
pub fn reconcile(pushed: &[Layer], open: &[Layer]) -> HistoryStep {
    let common = pushed
        .iter()
        .zip(open)
        .take_while(|(pushed, open)| pushed == open)
        .count();
    if common < pushed.len() {
        HistoryStep::Back(pushed.len() - common)
    } else if common < open.len() {
        HistoryStep::Push(open[common..].to_vec())
    } else {
        HistoryStep::Keep
    }
}

/// How far a finger may move during a long press before it counts as a
/// scroll, in CSS pixels.
pub const PRESS_SLOP: f64 = 10.0;

/// A press on a session row: held long enough without moving, it reveals
/// the row's delete action instead of opening the session.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Press {
    start: Option<(f64, f64)>,
    /// The long press fired: the click that follows must not open.
    fired: bool,
}

impl Press {
    /// A finger went down at `x`, `y`.
    pub fn start(&mut self, x: f64, y: f64) {
        *self = Self {
            start: Some((x, y)),
            fired: false,
        };
    }

    /// The finger moved to `x`, `y`; `true` when that cancels the press,
    /// as a scroll does.
    pub fn moved(&mut self, x: f64, y: f64) -> bool {
        let Some((start_x, start_y)) = self.start else {
            return false;
        };
        if (x - start_x).hypot(y - start_y) > PRESS_SLOP {
            self.start = None;
            return true;
        }
        false
    }

    /// The finger lifted or the browser took the gesture over.
    pub fn cancel(&mut self) {
        self.start = None;
    }

    /// The hold timer ran out; `true` when the press is still down, so it
    /// is a long press.
    pub fn elapse(&mut self) -> bool {
        if self.start.take().is_some() {
            self.fired = true;
            return true;
        }
        false
    }

    /// The browser's own long press (its `contextmenu`) came first: the
    /// press fires now, unless it already did; `true` when it fires.
    pub fn fire(&mut self) -> bool {
        if self.fired {
            return false;
        }
        *self = Self {
            start: None,
            fired: true,
        };
        true
    }

    /// Whether the press fired as a long press, until the next one starts.
    pub fn fired(&self) -> bool {
        self.fired
    }

    /// The click the press ends with; `true` when it opens the session,
    /// which a long press never does.
    pub fn click(&mut self) -> bool {
        let opens = !self.fired;
        *self = Self::default();
        opens
    }
}

/// The gap between a row's ⋮ and the menu it opens, in CSS pixels.
pub const MENU_GAP: f64 = 4.0;

/// Where a row's menu stands in a wide window, in CSS pixels from the
/// viewport's edges: its right edge under the ⋮'s, and its top just
/// below the ⋮, or its bottom just above it when the menu would run past
/// the bottom of the screen there and there is more room above.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MenuPlace {
    /// From the viewport's top to the menu's, when it opens downwards.
    pub top: Option<f64>,
    /// From the viewport's bottom to the menu's, when it opens upwards.
    pub bottom: Option<f64>,
    /// From the viewport's right edge to the menu's.
    pub right: f64,
}

/// Places a menu `height` px tall for a ⋮ spanning `top` to `bottom` with
/// its right edge at `right`, in a viewport `width` by `viewport_height`.
pub fn menu_place(
    (top, bottom, right): (f64, f64, f64),
    (width, viewport_height): (f64, f64),
    height: f64,
) -> MenuPlace {
    let below = viewport_height - bottom - MENU_GAP;
    let above = top - MENU_GAP;
    let right = (width - right).max(0.0);
    if height <= below || below >= above {
        MenuPlace {
            top: Some(bottom + MENU_GAP),
            bottom: None,
            right,
        }
    } else {
        MenuPlace {
            top: None,
            bottom: Some(viewport_height - top + MENU_GAP),
            right,
        }
    }
}

/// The widest a context menu is drawn, for keeping it on the screen.
pub const CONTEXT_MENU_WIDTH: f64 = 224.0;

/// Places a context menu `height` px tall for a right-click at `x`, `y`:
/// its top left at the pointer, as a desktop's menus open, flipped left of
/// the pointer where it would run past the right edge and above it where
/// it would run past the bottom.
pub fn context_place(
    (x, y): (f64, f64),
    (width, viewport_height): (f64, f64),
    height: f64,
) -> MenuPlace {
    let right_edge = if x + CONTEXT_MENU_WIDTH + MENU_GAP <= width {
        x + CONTEXT_MENU_WIDTH
    } else {
        x
    };
    menu_place((y, y, right_edge), (width, viewport_height), height)
}

/// How far a finger may move and still tap a sheet's grip, in px.
pub const GRIP_TAP_SLOP: f64 = 8.0;
/// How long a tap on a sheet's grip may last, in ms.
pub const GRIP_TAP_MS: f64 = 500.0;
/// The speed of a flick on a sheet's grip, in px per ms.
pub const GRIP_FLICK_SPEED: f64 = 0.6;
/// How far a sheet's grip moves up, or a full sheet's down, to change its
/// height, in px.
pub const GRIP_STEP: f64 = 48.0;

/// What a sheet does when the finger, mouse, or pen dragging its grip lets
/// go.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GripRelease {
    /// It closes.
    Close,
    /// It goes to full height (`true`) or back to its own (`false`).
    Full(bool),
    /// It springs back to where it was.
    Back,
}

/// What a sheet `height` px tall does after its grip moved `dy` px down
/// (negative: up) in `ms` ms. `full` is whether it is at full height, or
/// `None` for a sheet that has no full height. Down past a third of the
/// sheet, or a flick down, closes it; up, or a tap, goes to full height and
/// back; anything less springs back.
pub fn grip_release(dy: f64, ms: f64, height: f64, full: Option<bool>) -> GripRelease {
    if dy.abs() < GRIP_TAP_SLOP && ms < GRIP_TAP_MS {
        return full.map_or(GripRelease::Back, |full| GripRelease::Full(!full));
    }
    let speed = dy / ms.max(1.0);
    if dy > height / 3.0 || (speed > GRIP_FLICK_SPEED && dy > 2.0 * GRIP_TAP_SLOP) {
        return GripRelease::Close;
    }
    match full {
        Some(false)
            if dy < -GRIP_STEP || (speed < -GRIP_FLICK_SPEED && dy < -2.0 * GRIP_TAP_SLOP) =>
        {
            GripRelease::Full(true)
        }
        Some(true) if dy > GRIP_STEP => GripRelease::Full(false),
        _ => GripRelease::Back,
    }
}

/// The `localStorage` key of the share of its row the side panel takes.
pub const ASSET_PANEL_SHARE_KEY: &str = "cookie.asset_panel_share";

/// The narrowest either side of the side panel's divider goes, in CSS
/// pixels. The panel's class holds the same bound, so a window narrowed after
/// the drag keeps both sides usable too.
pub const ASSET_PANEL_MIN_SIDE: f64 = 320.0;

/// The share of a row `row_width` wide that a side panel `panel_width` wide
/// takes, with both sides at least [`ASSET_PANEL_MIN_SIDE`]. `None` when the
/// row has no width to measure against, as when it is hidden.
pub fn asset_panel_share(row_width: f64, panel_width: f64) -> Option<f64> {
    if !row_width.is_finite() || !panel_width.is_finite() || row_width <= 0.0 {
        return None;
    }
    // A row too narrow for both sides splits evenly; the class's own bound
    // decides what shows.
    let narrowest = (ASSET_PANEL_MIN_SIDE / row_width).min(0.5);
    Some((panel_width / row_width).clamp(narrowest, 1.0 - narrowest))
}

/// A share as `localStorage` keeps it; anything else was not written by
/// [`asset_panel_share`] and reads as no choice.
pub fn parse_asset_panel_share(stored: &str) -> Option<f64> {
    stored
        .parse::<f64>()
        .ok()
        .filter(|share| *share > 0.0 && *share < 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asset_panel_share_is_the_panels_part_of_the_row() {
        assert_eq!(asset_panel_share(1000.0, 500.0), Some(0.5));
        assert_eq!(asset_panel_share(2000.0, 500.0), Some(0.25));
    }

    #[test]
    fn asset_panel_share_keeps_both_sides_usable() {
        let row = 2.0 * ASSET_PANEL_MIN_SIDE + 360.0;
        let narrow_panel = asset_panel_share(row, 1.0).unwrap();
        assert!((narrow_panel * row - ASSET_PANEL_MIN_SIDE).abs() < 1e-9);
        // Past the row's edge, as a drag beyond the window goes.
        let wide_panel = asset_panel_share(row, row + 500.0).unwrap();
        assert!((row - wide_panel * row - ASSET_PANEL_MIN_SIDE).abs() < 1e-9);
    }

    #[test]
    fn asset_panel_share_splits_a_row_too_narrow_for_both_sides() {
        let row = ASSET_PANEL_MIN_SIDE;
        assert_eq!(asset_panel_share(row, 10.0), Some(0.5));
        assert_eq!(asset_panel_share(row, row), Some(0.5));
    }

    #[test]
    fn asset_panel_share_needs_a_row_to_measure() {
        assert_eq!(asset_panel_share(0.0, 500.0), None);
        assert_eq!(asset_panel_share(f64::NAN, 500.0), None);
        assert_eq!(asset_panel_share(1000.0, f64::NAN), None);
    }

    #[test]
    fn a_stored_asset_panel_share_is_read_only_when_it_could_be_one() {
        assert_eq!(parse_asset_panel_share("0.4"), Some(0.4));
        for stored in ["", "wide", "0", "1", "-0.2", "1.5", "NaN", "inf"] {
            assert_eq!(parse_asset_panel_share(stored), None, "{stored}");
        }
    }

    #[test]
    fn settings_is_the_last_view() {
        assert_eq!(View::ALL.last(), Some(&View::Settings));
    }

    #[test]
    fn views_and_sections_have_distinct_ids() {
        let mut views = View::ALL.map(View::id).to_vec();
        views.sort_unstable();
        views.dedup();
        assert_eq!(views.len(), View::ALL.len());
        let mut sections = SettingsSection::ALL.map(SettingsSection::id).to_vec();
        sections.sort_unstable();
        sections.dedup();
        assert_eq!(sections.len(), SettingsSection::ALL.len());
        assert_eq!(View::default(), View::Chat);
    }

    #[test]
    fn the_history_gains_an_entry_per_opened_layer_and_gives_back_closed_ones() {
        use Layer::{Editor, Section, Sidebar};
        assert_eq!(reconcile(&[], &[]), HistoryStep::Keep);
        assert_eq!(reconcile(&[], &[Sidebar]), HistoryStep::Push(vec![Sidebar]));
        assert_eq!(
            reconcile(&[Section], &[Section, Editor]),
            HistoryStep::Push(vec![Editor])
        );
        assert_eq!(
            reconcile(&[Section, Editor], &[Section]),
            HistoryStep::Back(1)
        );
        assert_eq!(reconcile(&[Section, Editor], &[]), HistoryStep::Back(2));
        // Closing the sidebar by choosing a view that opens a section: back
        // first, the section's entry once the browser is there.
        assert_eq!(reconcile(&[Sidebar], &[Section]), HistoryStep::Back(1));
        assert_eq!(
            reconcile(&[Sidebar, Section], &[Sidebar, Section]),
            HistoryStep::Keep
        );
    }

    #[test]
    fn back_closes_the_innermost_layer_and_returns_to_the_conversation() {
        use Layer::{Editor, Item, Panel, Section, Sidebar, View as Away};
        // A sheet over a view's open item: Back closes the sheet, then the
        // item, then leaves the view for the conversation.
        let open = [Away, Editor, Panel];
        assert_eq!(reconcile(&[], &open), HistoryStep::Push(open.to_vec()));
        assert_eq!(reconcile(&open, &open[..2]), HistoryStep::Back(1));
        assert_eq!(reconcile(&open[..2], &open[..1]), HistoryStep::Back(1));
        assert_eq!(reconcile(&open[..1], &[]), HistoryStep::Back(1));
        // Choosing another view from the sidebar shown as the page keeps
        // one entry for being away from the conversation.
        assert_eq!(reconcile(&[Away, Sidebar], &[Away]), HistoryStep::Back(1));
        // An item's editor over its page: Back closes the editor, then the
        // page.
        assert_eq!(
            reconcile(&[Away, Item], &[Away, Item, Editor]),
            HistoryStep::Push(vec![Editor])
        );
        assert_eq!(
            reconcile(&[Away, Item, Editor], &[Away, Item]),
            HistoryStep::Back(1)
        );
        // Choosing an item of a page list opens a detail Back closes, back
        // to the list.
        for detail in [Section, Item, Editor] {
            assert_eq!(
                reconcile(&[Away], &[Away, detail]),
                HistoryStep::Push(vec![detail])
            );
            assert_eq!(reconcile(&[Away, detail], &[Away]), HistoryStep::Back(1));
        }
        for view in [
            View::Skills,
            View::Mcp,
            View::Machines,
            View::Assets,
            View::Sharing,
        ] {
            assert_eq!(view.phone_list(), None, "{view:?}");
        }
        assert_eq!(View::Chat.phone_list(), Some(PhoneList::Sidebar));
        assert_eq!(View::Agents.phone_list(), Some(PhoneList::Page));
    }

    #[test]
    fn a_context_menu_opens_at_the_pointer_and_stays_on_the_screen() {
        let viewport = (1280.0, 800.0);
        // Room to the right and below: its left edge at the pointer.
        let place = context_place((100.0, 100.0), viewport, 200.0);
        assert_eq!(place.right, 1280.0 - 100.0 - CONTEXT_MENU_WIDTH);
        assert_eq!(place.top, Some(100.0 + MENU_GAP));
        // Near the right edge: its right edge at the pointer.
        let place = context_place((1200.0, 100.0), viewport, 200.0);
        assert_eq!(place.right, 80.0);
        // Near the bottom: above the pointer.
        let place = context_place((100.0, 750.0), viewport, 200.0);
        assert_eq!(place.top, None);
        assert_eq!(place.bottom, Some(800.0 - 750.0 + MENU_GAP));
    }

    #[test]
    fn a_long_press_reveals_instead_of_opening_and_a_move_cancels_it() {
        let mut press = Press::default();
        press.start(100.0, 200.0);
        assert!(!press.moved(104.0, 203.0), "a tremble is not a scroll");
        assert!(press.elapse());
        assert!(!press.click(), "a long press never opens the session");
        assert!(press.click(), "the next tap opens it");

        press.start(100.0, 200.0);
        assert!(press.moved(100.0, 200.0 + PRESS_SLOP + 1.0));
        assert!(!press.elapse(), "a scroll cancels the long press");
        assert!(press.click());

        press.start(0.0, 0.0);
        press.cancel();
        assert!(!press.elapse(), "lifting early is a tap");
        assert!(press.click());
    }

    #[test]
    fn a_long_press_stays_fired_after_the_finger_lifts_until_the_next_press() {
        let mut press = Press::default();
        press.start(10.0, 10.0);
        assert!(!press.fired());
        assert!(press.elapse());
        press.cancel();
        assert!(press.fired(), "the lift ends a long press");
        press.start(10.0, 10.0);
        assert!(!press.fired(), "a new press starts unfired");
    }

    #[test]
    fn the_browser_s_long_press_fires_a_press_once_even_after_it_was_cancelled() {
        let mut press = Press::default();
        press.start(0.0, 0.0);
        // Android's own long press may come after the browser cancelled
        // the pointer, before the page's timer ran out.
        press.cancel();
        assert!(press.fire());
        assert!(press.fired());
        assert!(!press.fire(), "it fired twice");
        assert!(!press.elapse(), "the timer fired it again");
        press.start(0.0, 0.0);
        assert!(press.elapse());
        assert!(!press.fire(), "the timer fired it already");
    }

    #[test]
    fn a_row_menu_opens_below_its_button_unless_the_screen_ends_first() {
        // Room below: under the ⋮, right edges level.
        assert_eq!(
            menu_place((100.0, 144.0, 280.0), (1280.0, 800.0), 60.0),
            MenuPlace {
                top: Some(148.0),
                bottom: None,
                right: 1000.0,
            }
        );
        // Exactly enough room below still opens downwards.
        assert_eq!(
            menu_place((700.0, 744.0, 280.0), (1280.0, 800.0), 52.0).top,
            Some(748.0)
        );
        // Too little room below and more above: over the ⋮.
        assert_eq!(
            menu_place((700.0, 744.0, 280.0), (1280.0, 800.0), 53.0),
            MenuPlace {
                top: None,
                bottom: Some(104.0),
                right: 1000.0,
            }
        );
        // Too little room either way: wherever there is more.
        assert_eq!(
            menu_place((20.0, 64.0, 280.0), (1280.0, 100.0), 90.0).top,
            Some(68.0)
        );
        // A ⋮ past the right edge keeps the menu on the screen.
        assert_eq!(
            menu_place((100.0, 144.0, 1300.0), (1280.0, 800.0), 60.0).right,
            0.0
        );
    }

    #[test]
    fn a_grip_closes_past_a_third_or_on_a_flick_and_springs_back_short_of_it() {
        // Slowly, 200 px over 2 s: a third of a 600 px sheet is 200 px.
        assert_eq!(grip_release(201.0, 2000.0, 600.0, None), GripRelease::Close);
        assert_eq!(grip_release(199.0, 2000.0, 600.0, None), GripRelease::Back);
        // A flick: 60 px in 50 ms.
        assert_eq!(
            grip_release(60.0, 50.0, 600.0, Some(false)),
            GripRelease::Close
        );
        // Too short to be a flick, however fast.
        assert_eq!(
            grip_release(10.0, 5.0, 600.0, Some(false)),
            GripRelease::Back
        );
    }

    #[test]
    fn a_grip_tap_or_a_drag_up_changes_the_height_of_a_sheet_that_has_two() {
        assert_eq!(
            grip_release(2.0, 100.0, 600.0, Some(false)),
            GripRelease::Full(true)
        );
        assert_eq!(
            grip_release(-2.0, 100.0, 600.0, Some(true)),
            GripRelease::Full(false)
        );
        // A held press is no tap.
        assert_eq!(
            grip_release(2.0, 900.0, 600.0, Some(false)),
            GripRelease::Back
        );
        // A sheet of one height ignores a tap and a drag up.
        assert_eq!(grip_release(2.0, 100.0, 600.0, None), GripRelease::Back);
        assert_eq!(grip_release(-200.0, 2000.0, 600.0, None), GripRelease::Back);
        // Up a step, slowly, or a flick up.
        assert_eq!(
            grip_release(-49.0, 2000.0, 600.0, Some(false)),
            GripRelease::Full(true)
        );
        assert_eq!(
            grip_release(-47.0, 2000.0, 600.0, Some(false)),
            GripRelease::Back
        );
        assert_eq!(
            grip_release(-30.0, 20.0, 600.0, Some(false)),
            GripRelease::Full(true)
        );
        // A full sheet steps down before it closes.
        assert_eq!(
            grip_release(49.0, 2000.0, 600.0, Some(true)),
            GripRelease::Full(false)
        );
        assert_eq!(
            grip_release(-200.0, 2000.0, 600.0, Some(true)),
            GripRelease::Back
        );
    }
}

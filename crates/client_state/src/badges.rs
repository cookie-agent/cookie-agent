//! Where a session runs, as the badges a session row shows
//! (`docs/site/specs/projects.md` section 9), and the stable colour of a
//! machine. Badges show machines, never runtime IDs, and the `global`
//! attachment never counts. A session with no other attachment has no
//! badge; one machine shows its badge and the workspaces' folder names;
//! several machines show each machine, in attachment order. A machine's
//! badge shows its short name ([`short_machine_name`]). A root's badges count
//! its own attachments followed by the ones its subagents brought
//! (`SessionMeta::delegated_attachments`, client protocol 1.10.0;
//! `docs/site/specs/runtime-delegation.md` section 5.3). The machine comes
//! from `runtime.list`; a runtime of no known machine stands for its own
//! machine, under its runtime ID.

use cookie_agent_protocol::{
    CapabilityName, ProjectDefaults, ProjectRuntime, RuntimeAttachment, RuntimeId,
    RuntimesListResult, SessionMeta,
};

use crate::paths::RuntimeHomes;

/// How many hues badges take.
pub const BADGE_HUES: u8 = 8;

/// The hue (`0..BADGE_HUES`) of the machine named `key`: a 64-bit FNV-1a
/// hash of its bytes, so every client and every run picks the same one.
#[must_use]
pub fn badge_hue(key: &str) -> u8 {
    let hash = key.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    });
    u8::try_from(hash % u64::from(BADGE_HUES)).expect("a hue below eight")
}

/// What the colour of `runtime_id` is keyed on: its machine's name, or its
/// own ID when `runtime.list` knows no machine for it, so a runtime takes
/// its machine's colour everywhere (badges, cards, the bottom bar).
#[must_use]
pub fn hue_key(listing: Option<&RuntimesListResult>, runtime_id: &str) -> String {
    listing
        .and_then(|listing| {
            listing
                .runtimes
                .iter()
                .find(|runtime| runtime.runtime_id.as_str() == runtime_id)
        })
        .and_then(|runtime| runtime.machine.as_ref())
        .map_or_else(
            || runtime_id.to_owned(),
            |machine| machine.as_str().to_owned(),
        )
}

/// One badge of a session row.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SessionBadge {
    /// A machine, with the operating system its runtimes report; a runtime
    /// of no known machine is one under its runtime ID. `short` is what the
    /// badge says ([`short_machine_name`]); `name` names it in full, and
    /// keys its hue.
    Machine {
        name: String,
        short: String,
        platform: Option<String>,
    },
    /// The folder names of the workspaces on the one machine (the last part
    /// of each path; the row's tooltip has them whole), comma-joined. From a
    /// daemon that lists no attachments, the session's directory's.
    Workspace(String),
}

impl SessionBadge {
    /// The badge's hue: a machine's by its name. A workspace has none.
    #[must_use]
    pub fn hue(&self) -> Option<u8> {
        match self {
            Self::Machine { name, .. } => Some(badge_hue(name)),
            Self::Workspace(_) => None,
        }
    }

    /// What the badge says.
    #[must_use]
    pub fn label(&self) -> String {
        match self {
            Self::Machine { short, .. } => short.clone(),
            Self::Workspace(path) => path.clone(),
        }
    }
}

/// The last part of `path`, as a session row names a workspace:
/// `~/Documents/cookie_code` is `cookie_code`; `~` and `/` stay whole.
#[must_use]
pub fn folder_name(path: &str) -> &str {
    let trimmed = path.trim_end_matches(['/', '\\']);
    if trimmed.is_empty() {
        return path;
    }
    trimmed
        .rsplit(['/', '\\'])
        .next()
        .filter(|name| !name.is_empty())
        .unwrap_or(trimmed)
}

/// The name a session row shows for `machine`: without the `<prefix>-` it
/// shares with another machine `listing` knows, so `yunhao-labserver`
/// beside `yunhao-labpc` reads `labserver`. A name no other machine shares
/// a prefix with stays whole, and so does one whose short form another
/// machine's name or short form already is.
#[must_use]
pub fn short_machine_name(listing: Option<&RuntimesListResult>, machine: &str) -> String {
    let mut machines = vec![machine];
    for name in listing
        .into_iter()
        .flat_map(|listing| &listing.runtimes)
        .filter_map(|runtime| runtime.machine.as_ref())
        .map(|name| name.as_str())
    {
        if !machines.contains(&name) {
            machines.push(name);
        }
    }
    let shortened = |name: &str| -> Option<String> {
        let (prefix, rest) = name
            .split_once('-')
            .filter(|(prefix, rest)| !prefix.is_empty() && !rest.is_empty())?;
        machines
            .iter()
            .any(|other| {
                *other != name
                    && other
                        .split_once('-')
                        .is_some_and(|(theirs, rest)| theirs == prefix && !rest.is_empty())
            })
            .then(|| rest.to_owned())
    };
    let Some(short) = shortened(machine) else {
        return machine.to_owned();
    };
    let taken = machines.iter().any(|other| {
        *other != machine
            && (*other == short || shortened(other).as_deref() == Some(short.as_str()))
    });
    if taken { machine.to_owned() } else { short }
}

/// What `runtime.list` says of the runtime `runtime_id`.
fn listing_of<'a>(
    listing: Option<&'a RuntimesListResult>,
    runtime_id: &RuntimeId,
) -> Option<&'a cookie_agent_protocol::RuntimeListing> {
    listing?
        .runtimes
        .iter()
        .find(|runtime| runtime.runtime_id == *runtime_id)
}

/// The machine `runtime_id` runs on, if `runtime.list` knows it.
#[must_use]
pub fn runtime_machine(
    listing: Option<&RuntimesListResult>,
    runtime_id: &RuntimeId,
) -> Option<String> {
    listing_of(listing, runtime_id)?
        .machine
        .as_ref()
        .map(|machine| machine.as_str().to_owned())
}

/// The machines `session` works on, each once in the order its badges
/// name them: a runtime's machine when `runtime.list` knows it, else the
/// runtime itself. `global` counts for none.
#[must_use]
pub fn session_machines(
    session: &SessionMeta,
    listing: Option<&RuntimesListResult>,
) -> Vec<String> {
    let mut machines = Vec::<String>::new();
    for placed in counted(session) {
        let name = match placed.place(listing) {
            Place::Machine(name) => name,
            Place::Runtime(runtime_id) => runtime_id.to_string(),
        };
        if !machines.contains(&name) {
            machines.push(name);
        }
    }
    machines
}

/// The operating system of `machine`: the first of its runtimes that
/// reported one.
fn machine_platform(listing: Option<&RuntimesListResult>, machine: &str) -> Option<String> {
    listing?
        .runtimes
        .iter()
        .filter(|runtime| {
            runtime
                .machine
                .as_ref()
                .is_some_and(|name| name.as_str() == machine)
        })
        .find_map(|runtime| runtime.platform.clone())
}

/// What the badges read of an attachment, whether a session has it or a
/// project's defaults name it: the runtime, the capability when known, and
/// the workspace.
#[derive(Clone, Copy, Debug)]
struct Placed<'a> {
    runtime_id: &'a RuntimeId,
    capability: Option<&'a CapabilityName>,
    workspace: Option<&'a str>,
}

/// Where an attachment runs: its machine, or the runtime itself when the
/// machine is not known.
#[derive(Clone, Debug, Eq, PartialEq)]
enum Place {
    Machine(String),
    Runtime(RuntimeId),
}

impl<'a> Placed<'a> {
    fn of_attachment(attachment: &'a RuntimeAttachment) -> Self {
        Self {
            runtime_id: &attachment.runtime_id,
            capability: Some(&attachment.capability),
            workspace: attachment.workspace.as_deref(),
        }
    }

    fn of_default(runtime: &'a ProjectRuntime) -> Self {
        Self {
            runtime_id: &runtime.runtime_id,
            capability: runtime.capability.as_ref(),
            workspace: runtime.workspace.as_deref(),
        }
    }

    /// Whether `other` names the same runtime, capability, and workspace.
    fn same_place(self, other: Self) -> bool {
        self.runtime_id == other.runtime_id
            && self.capability == other.capability
            && self.workspace == other.workspace
    }

    /// The runtime as the tooltip names it: its ID, with the capability
    /// when the runtime offers several (`alt·notes`).
    fn runtime_label(self, listing: Option<&RuntimesListResult>) -> String {
        let several = listing_of(listing, self.runtime_id)
            .is_some_and(|runtime| runtime.capabilities.len() > 1);
        match self.capability.filter(|_| several) {
            Some(capability) => format!("{}·{capability}", self.runtime_id),
            None => self.runtime_id.to_string(),
        }
    }

    fn place(self, listing: Option<&RuntimesListResult>) -> Place {
        runtime_machine(listing, self.runtime_id)
            .map_or_else(|| Place::Runtime(self.runtime_id.clone()), Place::Machine)
    }
}

impl Place {
    fn badge(&self, listing: Option<&RuntimesListResult>) -> SessionBadge {
        match self {
            Self::Machine(name) => SessionBadge::Machine {
                platform: machine_platform(listing, name),
                short: short_machine_name(listing, name),
                name: name.clone(),
            },
            Self::Runtime(runtime_id) => SessionBadge::Machine {
                name: runtime_id.to_string(),
                short: runtime_id.to_string(),
                platform: listing_of(listing, runtime_id)
                    .and_then(|runtime| runtime.platform.clone()),
            },
        }
    }
}

/// The attachments that count for badges: the session's own, then the ones
/// its subagents brought, all but `global`, each place once.
fn counted(session: &SessionMeta) -> Vec<Placed<'_>> {
    let mut counted = Vec::<Placed<'_>>::new();
    for attachment in session
        .attachments
        .iter()
        .chain(&session.delegated_attachments)
        .filter(|attachment| attachment.runtime_id.as_str() != RuntimeId::GLOBAL)
    {
        let placed = Placed::of_attachment(attachment);
        if !counted.iter().any(|known| known.same_place(placed)) {
            counted.push(placed);
        }
    }
    counted
}

/// The default attachments that count for badges: all but `global`.
fn counted_defaults(defaults: Option<&ProjectDefaults>) -> Vec<Placed<'_>> {
    defaults
        .map(|defaults| {
            defaults
                .runtimes
                .iter()
                .filter(|runtime| runtime.runtime_id.as_str() != RuntimeId::GLOBAL)
                .map(Placed::of_default)
                .collect()
        })
        .unwrap_or_default()
}

/// The badges of `session`'s row, in order; none for a session that
/// attaches nothing besides `global`. `listed` says whether the daemon
/// lists attachments (client protocol 1.7): from an older one the row shows
/// the session's directory alone.
#[must_use]
pub fn session_badges(
    session: &SessionMeta,
    listing: Option<&RuntimesListResult>,
    homes: &RuntimeHomes,
    listed: bool,
) -> Vec<SessionBadge> {
    if session.attachments.is_empty() && !listed {
        return vec![SessionBadge::Workspace(
            folder_name(&homes.session_directory(session)).to_owned(),
        )];
    }
    placed_badges(&counted(session), listing, homes)
}

/// The badges of a project header: where its default attachments run, by
/// the session rows' rules; none when the defaults name no runtime besides
/// `global`, so the header has no second line.
#[must_use]
pub fn project_badges(
    defaults: Option<&ProjectDefaults>,
    listing: Option<&RuntimesListResult>,
    homes: &RuntimeHomes,
) -> Vec<SessionBadge> {
    placed_badges(&counted_defaults(defaults), listing, homes)
}

fn placed_badges(
    attachments: &[Placed<'_>],
    listing: Option<&RuntimesListResult>,
    homes: &RuntimeHomes,
) -> Vec<SessionBadge> {
    let mut places = Vec::<Place>::new();
    for attachment in attachments {
        let place = attachment.place(listing);
        if !places.contains(&place) {
            places.push(place);
        }
    }
    match places.as_slice() {
        [] => Vec::new(),
        // One machine: its badge, then its workspaces.
        [only] => {
            let mut workspaces = Vec::<String>::new();
            for attachment in attachments {
                if let Some(workspace) = attachment.workspace {
                    let shown =
                        folder_name(&homes.display(attachment.runtime_id, workspace)).to_owned();
                    if !workspaces.contains(&shown) {
                        workspaces.push(shown);
                    }
                }
            }
            let mut badges = vec![only.badge(listing)];
            if !workspaces.is_empty() {
                badges.push(SessionBadge::Workspace(workspaces.join(", ")));
            }
            badges
        }
        several => several.iter().map(|place| place.badge(listing)).collect(),
    }
}

/// The row's tooltip: every attachment but `global`, one a line, as
/// `machine · runtime · ~/workspace`, the machine left out when it is not
/// known.
#[must_use]
pub fn badges_tooltip(
    session: &SessionMeta,
    listing: Option<&RuntimesListResult>,
    homes: &RuntimeHomes,
    listed: bool,
) -> String {
    if session.attachments.is_empty() && !listed {
        return homes.session_directory(session);
    }
    placed_tooltip(&counted(session), listing, homes)
}

/// A project header's tooltip: its default attachments, as
/// [`badges_tooltip`] lists a session's.
#[must_use]
pub fn project_badges_tooltip(
    defaults: &ProjectDefaults,
    listing: Option<&RuntimesListResult>,
    homes: &RuntimeHomes,
) -> String {
    placed_tooltip(&counted_defaults(Some(defaults)), listing, homes)
}

fn placed_tooltip(
    attachments: &[Placed<'_>],
    listing: Option<&RuntimesListResult>,
    homes: &RuntimeHomes,
) -> String {
    let lines = attachments
        .iter()
        .map(|attachment| {
            let mut parts = Vec::new();
            if let Some(machine) = runtime_machine(listing, attachment.runtime_id) {
                parts.push(machine);
            }
            parts.push(attachment.runtime_label(listing));
            if let Some(workspace) = attachment.workspace {
                parts.push(homes.display(attachment.runtime_id, workspace));
            }
            parts.join(" · ")
        })
        .collect::<Vec<_>>();
    if lines.is_empty() {
        return "no workspace".to_owned();
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use cookie_agent_protocol::{
        AttachmentName, CapabilityName, MachineName, RuntimeCapabilityInfo, RuntimeKind,
        RuntimeLifetime, RuntimeListing,
    };

    use super::*;

    fn listing() -> RuntimesListResult {
        let runtime = |id: &str, machine: Option<&str>, platform: Option<&str>, caps: &[&str]| {
            RuntimeListing {
                runtime_id: RuntimeId::new(id).unwrap(),
                per_session: false,
                connection_history: None,
                lifetime: RuntimeLifetime::Builtin,
                connected: true,
                capabilities: caps
                    .iter()
                    .map(|name| RuntimeCapabilityInfo {
                        name: CapabilityName::new(*name).unwrap(),
                        kind: RuntimeKind::new(*name).unwrap(),
                        takes_workspace: true,
                        description: String::new(),
                    })
                    .collect(),
                platform: platform.map(str::to_owned),
                machine: machine.map(|name| MachineName::new(name).unwrap()),
                home: Some(format!("/home/{id}")),
                message: None,
                active_runs: 0,
                background_calls: 0,
            }
        };
        RuntimesListResult {
            runtimes: vec![
                runtime("global", Some("desk"), Some("linux"), &["global"]),
                runtime("local", Some("desk"), Some("linux"), &["coding"]),
                runtime("alt", Some("desk"), None, &["coding", "notes"]),
                runtime("labpc", Some("lab"), Some("macos"), &["coding"]),
                runtime("box", None, None, &[]),
            ],
            instances: Vec::new(),
        }
    }

    fn session(attachments: &[(&str, &str, Option<&str>)]) -> SessionMeta {
        let mut meta: SessionMeta = serde_json::from_value(serde_json::json!({
            "session_id": cookie_agent_protocol::SessionId::new_v7(),
            "origin": {"type": "root"},
            "short_id": null,
            "cwd_identity": "/home/local/old",
            "title": null,
            "last_agent_activity": null,
            "creation_selection": {
                "agent": "primary",
                "model": {"model": "custom.local/test", "variant": null},
            },
            "runtime_revision": format!("sha256:{}", "1".repeat(64)),
            "catalog_revision": format!("sha256:{}", "2".repeat(64)),
            "provider_state_revision": format!("sha256:{}", "3".repeat(64)),
            "model_revision": format!("sha256:{}", "4".repeat(64)),
            "agent_revision": format!("sha256:{}", "5".repeat(64)),
            "recipe_registry_revision": format!("sha256:{}", "6".repeat(64)),
            "manifest_revision": format!("sha256:{}", "7".repeat(64)),
            "title_updated_seq": 0,
            "last_event_seq": 1,
            "last_activity": "2026-10-20T00:00:00Z",
            "status": "idle",
            "skipped_events": [],
        }))
        .expect("session meta");
        meta.attachments = attachments
            .iter()
            .enumerate()
            .map(
                |(index, (runtime, capability, workspace))| RuntimeAttachment {
                    name: AttachmentName::new(format!("{runtime}{index}")).unwrap(),
                    runtime_id: RuntimeId::new(*runtime).unwrap(),
                    capability: CapabilityName::new(*capability).unwrap(),
                    kind: RuntimeKind::new("coding").unwrap(),
                    workspace: workspace.map(str::to_owned),
                },
            )
            .collect();
        meta
    }

    fn labels(badges: &[SessionBadge]) -> Vec<String> {
        badges.iter().map(SessionBadge::label).collect()
    }

    fn badges(session: &SessionMeta) -> Vec<SessionBadge> {
        let listing = listing();
        session_badges(
            session,
            Some(&listing),
            &RuntimeHomes::from_listing(&listing),
            true,
        )
    }

    #[test]
    fn a_root_s_badges_add_where_its_subagents_work() {
        // A root with only `global`: no badge of its own.
        let mut root = session(&[("global", "global", None)]);
        assert!(badges(&root).is_empty());
        // Its subagents worked on labpc, twice in one place: one machine,
        // its workspace once.
        let delegated = session(&[
            ("labpc", "coding", Some("/home/labpc/api")),
            ("labpc", "coding", Some("/home/labpc/api")),
        ]);
        root.delegated_attachments = delegated.attachments;
        assert_eq!(labels(&badges(&root)), ["lab", "api"]);
        // Its own attachments come first, then the delegated ones.
        root.attachments
            .extend(session(&[("local", "coding", Some("/home/local/web"))]).attachments);
        assert_eq!(labels(&badges(&root)), ["desk", "lab"]);
        let listing = listing();
        let tooltip = badges_tooltip(
            &root,
            Some(&listing),
            &RuntimeHomes::from_listing(&listing),
            true,
        );
        assert_eq!(tooltip, "desk · local · ~/web\nlab · labpc · ~/api");
    }

    #[test]
    fn rows_name_a_workspace_by_its_folder() {
        assert_eq!(
            folder_name("~/Documents/Projects/cookie_code"),
            "cookie_code"
        );
        assert_eq!(folder_name("/srv/x/"), "x");
        assert_eq!(folder_name("C:\\work\\api"), "api");
        assert_eq!(folder_name("~"), "~");
        assert_eq!(folder_name("/"), "/");
    }

    #[test]
    fn a_machine_drops_the_prefix_it_shares_with_another() {
        let listing = |machines: &[&str]| {
            let mut listing = listing();
            listing.runtimes.truncate(1);
            let template = listing.runtimes[0].clone();
            listing.runtimes = machines
                .iter()
                .map(|machine| RuntimeListing {
                    machine: Some(MachineName::new(*machine).unwrap()),
                    ..template.clone()
                })
                .collect();
            listing
        };
        let shared = listing(&[
            "yunhao-labserver",
            "yunhao-labpc",
            "unicorn-login-04",
            "alt",
        ]);
        assert_eq!(
            short_machine_name(Some(&shared), "yunhao-labserver"),
            "labserver"
        );
        assert_eq!(short_machine_name(Some(&shared), "yunhao-labpc"), "labpc");
        // Alone with its prefix, or with no prefix: whole.
        assert_eq!(
            short_machine_name(Some(&shared), "unicorn-login-04"),
            "unicorn-login-04"
        );
        assert_eq!(short_machine_name(Some(&shared), "alt"), "alt");
        assert_eq!(
            short_machine_name(None, "yunhao-labserver"),
            "yunhao-labserver"
        );
        // A short form another machine already shows stays whole.
        let clash = listing(&["a-x", "a-y", "b-x", "b-y", "y"]);
        assert_eq!(short_machine_name(Some(&clash), "a-x"), "a-x");
        assert_eq!(short_machine_name(Some(&clash), "a-y"), "a-y");
        let named = listing(&["lab-pc", "lab-gpu", "pc"]);
        assert_eq!(short_machine_name(Some(&named), "lab-pc"), "lab-pc");
        assert_eq!(short_machine_name(Some(&named), "lab-gpu"), "gpu");
    }

    #[test]
    fn hues_are_stable_and_spread_over_eight() {
        assert_eq!(badge_hue("local"), badge_hue("local"));
        let mut seen = [false; BADGE_HUES as usize];
        for index in 0..64 {
            let hue = badge_hue(&format!("runtime-{index}"));
            assert!(hue < BADGE_HUES);
            seen[usize::from(hue)] = true;
        }
        assert!(seen.iter().all(|seen| *seen), "{seen:?}");
        // A runtime takes its machine's hue; one of no known machine, its
        // own.
        let listing = listing();
        assert_eq!(hue_key(Some(&listing), "local"), "desk");
        assert_eq!(hue_key(Some(&listing), "box"), "box");
        assert_eq!(hue_key(None, "local"), "local");
    }

    #[test]
    fn global_alone_has_no_badge() {
        assert!(badges(&session(&[("global", "global", None)])).is_empty());
        assert!(badges(&session(&[])).is_empty());
        let listing = listing();
        // A daemon that lists no attachments: the directory's folder.
        assert_eq!(
            session_badges(
                &session(&[]),
                Some(&listing),
                &RuntimeHomes::default(),
                false
            ),
            [SessionBadge::Workspace("old".into())]
        );
    }

    #[test]
    fn one_attachment_is_its_machine_and_workspace() {
        let one = session(&[
            ("global", "global", None),
            ("labpc", "coding", Some("/home/labpc/api")),
        ]);
        assert_eq!(
            badges(&one),
            [
                SessionBadge::Machine {
                    name: "lab".into(),
                    short: "lab".into(),
                    platform: Some("macos".into())
                },
                SessionBadge::Workspace("api".into()),
            ]
        );
        // No runtime ID shows, whatever its capabilities.
        let alt = session(&[("alt", "notes", Some("/srv/notes"))]);
        assert_eq!(labels(&badges(&alt)), ["desk", "notes"]);
    }

    #[test]
    fn several_on_one_machine_are_the_machine_then_the_workspaces() {
        let desk = session(&[
            ("global", "global", None),
            ("local", "coding", Some("/home/local/web")),
            ("alt", "coding", Some("/home/alt/api")),
            ("local", "coding", Some("/home/local/docs")),
        ]);
        let shown = badges(&desk);
        assert_eq!(labels(&shown), ["desk", "web, api, docs"]);
        assert_eq!(
            shown[0],
            SessionBadge::Machine {
                name: "desk".into(),
                short: "desk".into(),
                platform: Some("linux".into())
            }
        );
        // Two workspaces of a runtime of no known machine: that runtime,
        // as a machine.
        let boxed = session(&[("box", "coding", Some("/a")), ("box", "coding", Some("/b"))]);
        assert_eq!(labels(&badges(&boxed)), ["box", "a, b"]);
        assert!(matches!(badges(&boxed)[0], SessionBadge::Machine { .. }));
    }

    #[test]
    fn project_headers_show_their_default_attachments_by_the_same_rules() {
        let listing = listing();
        let homes = RuntimeHomes::from_listing(&listing);
        let runtime =
            |id: &str, capability: Option<&str>, workspace: Option<&str>| ProjectRuntime {
                runtime_id: RuntimeId::new(id).unwrap(),
                capability: capability.map(|name| CapabilityName::new(name).unwrap()),
                workspace: workspace.map(str::to_owned),
            };
        // No defaults, or defaults that name no runtime: no second line.
        assert!(project_badges(None, Some(&listing), &homes).is_empty());
        let mut defaults = ProjectDefaults {
            exposure: Default::default(),
            global: false,
            ..ProjectDefaults::default()
        };
        assert!(project_badges(Some(&defaults), Some(&listing), &homes).is_empty());
        defaults.runtimes = vec![runtime("labpc", Some("coding"), Some("/home/labpc/api"))];
        assert_eq!(
            labels(&project_badges(Some(&defaults), Some(&listing), &homes)),
            ["lab", "api"]
        );
        // Several machines show each machine.
        defaults.runtimes = vec![
            runtime("local", None, Some("/home/local/web")),
            runtime("labpc", Some("coding"), Some("/home/labpc/api")),
        ];
        assert_eq!(
            labels(&project_badges(Some(&defaults), Some(&listing), &homes)),
            ["desk", "lab"]
        );
        assert_eq!(
            project_badges_tooltip(&defaults, Some(&listing), &homes),
            "desk · local · ~/web\nlab · labpc · ~/api"
        );
    }

    #[test]
    fn several_machines_are_each_machine_in_attachment_order() {
        let spread = session(&[
            ("labpc", "coding", Some("/home/labpc/api")),
            ("local", "coding", Some("/home/local/web")),
            ("box", "coding", Some("/srv/x")),
            ("alt", "coding", Some("/home/alt/x")),
        ]);
        let shown = badges(&spread);
        assert_eq!(labels(&shown), ["lab", "desk", "box"]);
        assert_eq!(
            shown[0],
            SessionBadge::Machine {
                name: "lab".into(),
                short: "lab".into(),
                platform: Some("macos".into())
            }
        );
        assert_eq!(shown[1].hue(), Some(badge_hue("desk")));
        assert_eq!(shown[2].hue(), Some(badge_hue("box")));
        assert_eq!(SessionBadge::Workspace("~/x".into()).hue(), None);
    }

    #[test]
    fn the_tooltip_lists_every_attachment_with_its_runtime_and_path() {
        let listing = listing();
        let homes = RuntimeHomes::from_listing(&listing);
        let spread = session(&[
            ("global", "global", None),
            ("labpc", "coding", Some("/home/labpc/api")),
            ("alt", "notes", Some("/srv/notes")),
            ("box", "coding", Some("/srv/x")),
        ]);
        assert_eq!(
            badges_tooltip(&spread, Some(&listing), &homes, true),
            "lab · labpc · ~/api\ndesk · alt·notes · /srv/notes\nbox · /srv/x"
        );
        assert_eq!(
            badges_tooltip(
                &session(&[("global", "global", None)]),
                Some(&listing),
                &homes,
                true
            ),
            "no workspace"
        );
    }
}

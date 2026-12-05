//! Browsing a machine's files as every client shows it
//! (`docs/site/specs/file-browsing.md` sections 5, 7, and 8): whether the
//! daemon offers it, the places to browse, a folder's breadcrumbs, and how
//! a file is previewed.

use cookie_agent_protocol::{
    MachineName, MachinesListResult, RuntimeId, RuntimeLifetime, RuntimeListing, SemVer, SessionId,
};

/// The client protocol minor from which the daemon serves `files.*`.
pub const FILES_MINOR: u32 = 112;

/// Whether a daemon speaking `version` lets the user browse files.
#[must_use]
pub fn daemon_has_files(version: Option<SemVer>) -> bool {
    version.is_some_and(|version| {
        version
            .shared_minor(cookie_agent_protocol::CLIENT_PROTOCOL_VERSION)
            .is_some_and(|minor| minor >= FILES_MINOR)
    })
}

/// The client protocol minor from which the daemon changes files and runs
/// copies, moves, and uploads.
pub const FILES_CHANGE_MINOR: u32 = 115;

/// Whether a daemon speaking `version` lets the user change files.
#[must_use]
pub fn daemon_changes_files(version: Option<SemVer>) -> bool {
    version.is_some_and(|version| {
        version
            .shared_minor(cookie_agent_protocol::CLIENT_PROTOCOL_VERSION)
            .is_some_and(|minor| minor >= FILES_CHANGE_MINOR)
    })
}

/// A place to browse: one machine whose runtimes see the same files, or one
/// runtime of a machine whose runtimes do not.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FilesPlace {
    pub machine: MachineName,
    /// The runtime to name, for a machine whose runtimes do not share
    /// files; `None` names the machine.
    pub runtime: Option<RuntimeId>,
    /// Why it cannot be browsed now; `None` when it can.
    pub unavailable: Option<String>,
    /// The session whose tree reaches `runtime`: a session's Files tab
    /// names it, so a runtime that runs a process per session tree is
    /// reached in that tree's process (client protocol 1.113.0).
    pub session: Option<SessionId>,
    /// The template runtime to connect (`runtimes.connect`) before the
    /// place can be browsed: one whose machine has nothing connected that
    /// lists files, or one that has never connected and so has no machine
    /// yet. Choosing the place connects it.
    pub connect: Option<RuntimeId>,
}

impl FilesPlace {
    /// What its chip says: the machine, then the runtime when it is one of
    /// several; a runtime that has no machine yet goes by its ID alone.
    #[must_use]
    pub fn label(&self) -> String {
        match &self.runtime {
            Some(runtime) if runtime.as_str() != self.machine.as_str() => {
                format!("{} · {runtime}", self.machine)
            }
            Some(runtime) => runtime.to_string(),
            None => self.machine.to_string(),
        }
    }

    /// Whether choosing it does anything: it can be browsed, or it connects
    /// first.
    #[must_use]
    pub const fn choosable(&self) -> bool {
        self.unavailable.is_none() || self.connect.is_some()
    }

    /// The key a URL and the browser's storage use: `machine`, or
    /// `machine@runtime`.
    #[must_use]
    pub fn key(&self) -> String {
        match &self.runtime {
            Some(runtime) => format!("{}@{runtime}", self.machine),
            None => self.machine.to_string(),
        }
    }
}

/// The places to browse, in the machines' order: a machine is one place
/// while its browsing runtimes report one `filesystem`, and one place per
/// runtime when they report several. A machine with no runtime connected,
/// or none that can browse, is one place that says why; when `runtimes`
/// (`runtimes.list`) has a template runtime on it that the daemon can
/// connect, the place names it in `connect`. Last come the template
/// runtimes that have never connected, so have no machine: a place each,
/// named after the runtime, that connects it.
#[must_use]
pub fn places(machines: &MachinesListResult, runtimes: &[RuntimeListing]) -> Vec<FilesPlace> {
    let mut places = Vec::new();
    for machine in &machines.machines {
        let browsing = machine
            .connected
            .iter()
            .filter(|runtime| runtime.browse)
            .collect::<Vec<_>>();
        let filesystem_of = |runtime: &cookie_agent_protocol::MachineRuntime| {
            runtime
                .filesystem
                .clone()
                .unwrap_or_else(|| format!("runtime:{}", runtime.runtime_id))
        };
        let mut filesystems = browsing
            .iter()
            .map(|runtime| filesystem_of(runtime))
            .collect::<Vec<_>>();
        filesystems.sort();
        filesystems.dedup();
        if filesystems.len() > 1 {
            for runtime in browsing {
                places.push(FilesPlace {
                    machine: machine.name.clone(),
                    runtime: Some(runtime.runtime_id.clone()),
                    unavailable: None,
                    session: None,
                    connect: None,
                });
            }
            continue;
        }
        let (unavailable, connect) = if !browsing.is_empty() {
            (None, None)
        } else {
            // A pinned runtime first, then the ones remembered here.
            let connect = machine
                .pinned
                .iter()
                .chain(machine.remembered.iter().map(|runtime| &runtime.runtime_id))
                .find(|runtime_id| {
                    runtimes.iter().any(|runtime| {
                        runtime.runtime_id == **runtime_id
                            && runtime.machine.as_ref() == Some(&machine.name)
                            && connectable(runtime)
                    })
                })
                .cloned();
            let reason = if machine.connected.is_empty() {
                format!("{} is not connected", machine.name)
            } else {
                format!(
                    "No runtime of {} can list files: update cookie there",
                    machine.name
                )
            };
            (Some(reason), connect)
        };
        places.push(FilesPlace {
            machine: machine.name.clone(),
            runtime: None,
            unavailable,
            session: None,
            connect,
        });
    }
    for runtime in runtimes {
        if runtime.machine.is_some() || !connectable(runtime) {
            continue;
        }
        let Ok(machine) = MachineName::new(runtime.runtime_id.as_str()) else {
            continue;
        };
        places.push(FilesPlace {
            machine,
            runtime: Some(runtime.runtime_id.clone()),
            unavailable: Some(format!(
                "runtime `{}` has not connected yet",
                runtime.runtime_id
            )),
            session: None,
            connect: Some(runtime.runtime_id.clone()),
        });
    }
    places
}

/// Whether the daemon connects `runtime` when asked (`runtimes.connect`):
/// a template runtime that is down and that every session shares.
fn connectable(runtime: &RuntimeListing) -> bool {
    runtime.lifetime == RuntimeLifetime::Spawned && !runtime.connected && !runtime.per_session
}

/// The place that browses `runtime` once it has connected: the one naming
/// it, else its machine's.
#[must_use]
pub fn place_reaching<'a>(
    places: &'a [FilesPlace],
    machines: &MachinesListResult,
    runtime: &RuntimeId,
) -> Option<&'a FilesPlace> {
    let machine = machines.machines.iter().find(|machine| {
        machine
            .connected
            .iter()
            .any(|connected| connected.runtime_id == *runtime)
    })?;
    places
        .iter()
        .filter(|place| place.machine == machine.name && place.unavailable.is_none())
        .find(|place| place.runtime.as_ref().is_none_or(|named| named == runtime))
}

/// The place `key` names among `places` ([`FilesPlace::key`]).
#[must_use]
pub fn place_of<'a>(places: &'a [FilesPlace], key: &str) -> Option<&'a FilesPlace> {
    places.iter().find(|place| place.key() == key)
}

/// A folder's path as breadcrumbs, each a label and the folder it opens:
/// `~` and what is below it for a folder under `home`, else `/` and every
/// segment.
#[must_use]
pub fn breadcrumbs(path: &str, home: Option<&str>) -> Vec<(String, String)> {
    let (mut crumbs, rest, mut walked) = match home.filter(|home| {
        path == *home || path.starts_with(&format!("{}/", home.trim_end_matches('/')))
    }) {
        Some(home) => (
            vec![("~".to_owned(), home.to_owned())],
            &path[home.len()..],
            home.trim_end_matches('/').to_owned(),
        ),
        None => (vec![("/".to_owned(), "/".to_owned())], path, String::new()),
    };
    for segment in rest.split('/').filter(|segment| !segment.is_empty()) {
        walked = format!("{walked}/{segment}");
        crumbs.push((segment.to_owned(), walked.clone()));
    }
    crumbs
}

/// `name` in the folder `folder`.
#[must_use]
pub fn join(folder: &str, name: &str) -> String {
    if folder.ends_with('/') {
        format!("{folder}{name}")
    } else {
        format!("{folder}/{name}")
    }
}

/// How a file is previewed, from its name until its bytes tell more.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Preview {
    Image,
    Video,
    Audio,
    Pdf,
    /// An HTML page, in the sandbox with its folder.
    Page,
    Markdown,
    /// Text, code, data, and logs, highlighted.
    Text,
    /// Office files, archives, binaries: a download.
    Other,
    /// Nothing in the name says: read its first bytes.
    Unknown,
}

impl Preview {
    /// The preview of a file named `name`.
    #[must_use]
    pub fn of_name(name: &str) -> Self {
        let extension = name
            .rsplit_once('.')
            .map(|(_, extension)| extension.to_ascii_lowercase())
            .unwrap_or_default();
        match extension.as_str() {
            "png" | "jpg" | "jpeg" | "gif" | "webp" | "svg" | "bmp" | "ico" | "avif" => Self::Image,
            "mp4" | "webm" | "mov" | "mkv" | "m4v" | "ogv" => Self::Video,
            "mp3" | "wav" | "ogg" | "flac" | "m4a" | "aac" | "opus" => Self::Audio,
            "pdf" => Self::Pdf,
            "html" | "htm" => Self::Page,
            "md" | "markdown" => Self::Markdown,
            "txt" | "log" | "csv" | "tsv" | "json" | "jsonl" | "yaml" | "yml" | "toml" | "ini"
            | "cfg" | "conf" | "xml" | "rs" | "py" | "js" | "mjs" | "ts" | "tsx" | "jsx"
            | "css" | "scss" | "c" | "h" | "cc" | "cpp" | "hpp" | "cu" | "go" | "java" | "kt"
            | "rb" | "php" | "sh" | "bash" | "zsh" | "fish" | "lua" | "sql" | "r" | "jl"
            | "tex" | "bib" | "sub" | "slurm" | "dockerfile" | "env" | "lock" | "gitignore" => {
                Self::Text
            }
            "zip" | "gz" | "tgz" | "tar" | "xz" | "bz2" | "7z" | "zst" | "pt" | "pth" | "ckpt"
            | "safetensors" | "bin" | "npy" | "npz" | "h5" | "hdf5" | "pkl" | "parquet" | "so"
            | "o" | "a" | "exe" | "dll" | "dylib" | "docx" | "doc" | "pptx" | "ppt" | "xlsx"
            | "xls" | "odt" | "ods" | "odp" | "usd" | "usda" | "usdc" | "glb" | "obj" | "stl"
            | "mjb" => Self::Other,
            _ => Self::Unknown,
        }
    }

    /// The preview of a file whose bytes say they are `media_type`.
    #[must_use]
    pub fn of_media_type(media_type: &str) -> Self {
        match media_type {
            "application/pdf" => Self::Pdf,
            "text/html" => Self::Page,
            "text/markdown" => Self::Markdown,
            media if media.starts_with("image/") => Self::Image,
            media if media.starts_with("video/") => Self::Video,
            media if media.starts_with("audio/") => Self::Audio,
            media
                if media.starts_with("text/")
                    || matches!(media, "application/json" | "application/xml") =>
            {
                Self::Text
            }
            _ => Self::Other,
        }
    }
}

/// The most of a text file a preview reads at once.
pub const TEXT_PREVIEW_BYTES: u64 = 1024 * 1024;

/// The most of a text file the TUI's preview reads.
pub const TUI_TEXT_PREVIEW_BYTES: u64 = 64 * 1024;

/// The web page's fragment that opens `folder` of the place keyed `place`
/// in the Files view, with `file` of it previewed:
/// `files=<place>&path=<folder>&file=<file>`.
#[must_use]
pub fn files_fragment(place: &str, folder: &str, file: Option<&str>) -> String {
    let mut fragment = format!("files={}&path={}", form_encode(place), form_encode(folder));
    if let Some(file) = file {
        fragment.push_str("&file=");
        fragment.push_str(&form_encode(file));
    }
    fragment
}

/// `text` for a form-encoded fragment value: what is not unreserved, nor
/// `/` or `~`, percent-encoded.
fn form_encode(text: &str) -> String {
    let mut encoded = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~' | b'/') {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

/// The places of a session's Files: each runtime it attaches at a
/// workspace, as a place named by that runtime and the session, with the
/// workspace. `machine_of` names a runtime's machine.
#[must_use]
pub fn session_places(
    attachments: &[cookie_agent_protocol::RuntimeAttachment],
    session: SessionId,
    machine_of: impl Fn(&RuntimeId) -> String,
) -> Vec<(FilesPlace, String)> {
    let mut places: Vec<(FilesPlace, String)> = Vec::new();
    for attachment in attachments {
        let Some(workspace) = attachment.workspace.clone() else {
            continue;
        };
        if places.iter().any(|(place, path)| {
            place.runtime.as_ref() == Some(&attachment.runtime_id) && *path == workspace
        }) {
            continue;
        }
        let machine = MachineName::new(machine_of(&attachment.runtime_id))
            .or_else(|_| MachineName::new(attachment.runtime_id.as_str()));
        let Ok(machine) = machine else {
            continue;
        };
        places.push((
            FilesPlace {
                machine,
                runtime: Some(attachment.runtime_id.clone()),
                unavailable: None,
                session: Some(session),
                connect: None,
            },
            workspace,
        ));
    }
    places
}

/// The folder a file path is in, and its name: `None` for `/`.
#[must_use]
pub fn split_path(path: &str) -> Option<(String, String)> {
    let trimmed = path.trim_end_matches('/');
    let (folder, name) = trimmed.rsplit_once('/')?;
    if name.is_empty() {
        return None;
    }
    let folder = if folder.is_empty() { "/" } else { folder };
    Some((folder.to_owned(), name.to_owned()))
}

/// `path` as a call or a user gave it, resolved against `workspace`: an
/// absolute path or one under the home (`~`) stays, a relative one is
/// joined to the workspace.
#[must_use]
pub fn resolve_path(path: &str, workspace: Option<&str>) -> String {
    let path = path.trim();
    if path.starts_with('/') || path == "~" || path.starts_with("~/") {
        return path.to_owned();
    }
    match workspace {
        Some(workspace) => join(workspace, path.trim_start_matches("./")),
        None => path.to_owned(),
    }
}

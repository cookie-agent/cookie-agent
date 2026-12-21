//! Editing a text file in the Files view (`docs/site/specs/file-browsing.md`
//! section 7.6, client protocol 1.115.0): opening it whole with its
//! SHA-256, saving it with `file.write` and `expect` of what was opened,
//! and what a conflict offers. Line endings, a byte-order mark, and the
//! last newline stay as the file has them. The view is
//! `crate::views::files_edit`.

use base64::Engine as _;
use cookie_agent_client_state::files::join;
use cookie_agent_protocol::{
    FILES_READ_MAX_BYTES, FILES_WRITE_MAX_BYTES, FilesExpect, FilesReadParams, FilesWriteParams,
};
use leptos::{prelude::*, task::spawn_local};

use super::{FilesState, Workspace, files::names};

/// The byte-order mark of UTF-8.
const BOM: &str = "\u{feff}";

/// A file open in the editor.
#[derive(Clone, Debug, PartialEq)]
pub struct FileEdit {
    /// Its name in the folder shown, and its path.
    pub name: String,
    pub path: String,
    /// What was opened, or last saved: the text the editor compares with
    /// to know it changed, and its SHA-256 on disk.
    pub saved: String,
    pub sha256: String,
    /// Its lines end in CRLF.
    pub crlf: bool,
    /// It starts with a byte-order mark.
    pub bom: bool,
    pub saving: bool,
    /// A save found the file changed on disk: its SHA-256 now, when known.
    pub conflict: Option<Option<String>>,
    /// The file on disk, beside the text, after Compare.
    pub compare: Option<String>,
    /// A Markdown file shows rendered.
    pub previewing: bool,
}

/// The text the editor holds, from the file's bytes: `None` when they are
/// not UTF-8 text.
pub fn editable_text(bytes: &[u8]) -> Option<(String, bool, bool)> {
    if bytes.contains(&0) {
        return None;
    }
    let text = std::str::from_utf8(bytes).ok()?;
    let bom = text.starts_with(BOM);
    let text = text.strip_prefix(BOM).unwrap_or(text);
    let crlf = text.contains("\r\n");
    let text = if crlf {
        text.replace("\r\n", "\n")
    } else {
        text.to_owned()
    };
    Some((text, crlf, bom))
}

/// The bytes the editor's `text` saves as, with the file's line endings
/// and mark.
pub fn file_bytes(text: &str, crlf: bool, bom: bool) -> Vec<u8> {
    let mut out = String::with_capacity(text.len() + 8);
    if bom {
        out.push_str(BOM);
    }
    if crlf {
        out.push_str(&text.replace('\n', "\r\n"));
    } else {
        out.push_str(text);
    }
    out.into_bytes()
}

/// One row of a side-by-side comparison: the line on disk, and the line
/// being edited; `None` where a side has none.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompareRow {
    pub disk: Option<String>,
    pub mine: Option<String>,
}

/// The most cells the line comparison works through; two texts bigger
/// than that compare as a whole.
const COMPARE_CELLS: usize = 4_000_000;

/// `disk` and `mine` line by line: lines both have, beside each other,
/// and the rest on its own side.
pub fn compare_lines(disk: &str, mine: &str) -> Vec<CompareRow> {
    let left = disk.lines().collect::<Vec<_>>();
    let right = mine.lines().collect::<Vec<_>>();
    let front = left
        .iter()
        .zip(&right)
        .take_while(|(left, right)| left == right)
        .count();
    let back = left[front..]
        .iter()
        .rev()
        .zip(right[front..].iter().rev())
        .take_while(|(left, right)| left == right)
        .count();
    let same = |line: &&str| CompareRow {
        disk: Some((*line).to_owned()),
        mine: Some((*line).to_owned()),
    };
    let mut rows = left[..front].iter().map(same).collect::<Vec<_>>();
    let middle_left = &left[front..left.len() - back];
    let middle_right = &right[front..right.len() - back];
    if middle_left.len().saturating_mul(middle_right.len()) > COMPARE_CELLS {
        rows.extend(middle_left.iter().map(|line| CompareRow {
            disk: Some((*line).to_owned()),
            mine: None,
        }));
        rows.extend(middle_right.iter().map(|line| CompareRow {
            disk: None,
            mine: Some((*line).to_owned()),
        }));
    } else {
        // The longest common run of lines, then a walk through it.
        let (rows_count, columns) = (middle_left.len(), middle_right.len());
        let mut lengths = vec![0_u32; (rows_count + 1) * (columns + 1)];
        let at = |i: usize, j: usize| i * (columns + 1) + j;
        for i in (0..rows_count).rev() {
            for j in (0..columns).rev() {
                lengths[at(i, j)] = if middle_left[i] == middle_right[j] {
                    lengths[at(i + 1, j + 1)] + 1
                } else {
                    lengths[at(i + 1, j)].max(lengths[at(i, j + 1)])
                };
            }
        }
        let (mut i, mut j) = (0, 0);
        while i < rows_count && j < columns {
            if middle_left[i] == middle_right[j] {
                rows.push(same(&middle_left[i]));
                i += 1;
                j += 1;
            } else if lengths[at(i + 1, j)] >= lengths[at(i, j + 1)] {
                rows.push(CompareRow {
                    disk: Some(middle_left[i].to_owned()),
                    mine: None,
                });
                i += 1;
            } else {
                rows.push(CompareRow {
                    disk: None,
                    mine: Some(middle_right[j].to_owned()),
                });
                j += 1;
            }
        }
        rows.extend(middle_left[i..].iter().map(|line| CompareRow {
            disk: Some((*line).to_owned()),
            mine: None,
        }));
        rows.extend(middle_right[j..].iter().map(|line| CompareRow {
            disk: None,
            mine: Some((*line).to_owned()),
        }));
    }
    rows.extend(left[left.len() - back..].iter().map(same));
    rows
}

impl Workspace {
    /// Reads the whole of file `path` of `state`'s place, with its SHA-256.
    async fn files_whole(self, state: FilesState, path: &str) -> Result<(Vec<u8>, String), String> {
        let client = self.client().ok_or_else(|| "not connected".to_owned())?;
        let place = self
            .files_place_of(state)
            .ok_or_else(|| "nothing is browsed".to_owned())?;
        let (machine, runtime, session) = names(&place);
        let read = |offset: u64, digest: bool| {
            let client = client.clone();
            let (machine, runtime) = (machine.clone(), runtime.clone());
            let path = path.to_owned();
            async move {
                client
                    .files_read(FilesReadParams {
                        machine,
                        runtime,
                        session,
                        path,
                        offset,
                        max_bytes: Some(FILES_READ_MAX_BYTES),
                        digest,
                    })
                    .await
                    .map_err(|error| crate::errors::describe_full(&error))
            }
        };
        let first = read(0, true).await?;
        if first.size > FILES_WRITE_MAX_BYTES {
            return Err(format!(
                "{} is larger than the {} MiB the editor opens",
                path,
                FILES_WRITE_MAX_BYTES / (1024 * 1024)
            ));
        }
        let sha256 = first.sha256.clone().ok_or_else(|| {
            "the machine did not say the file's SHA-256: update cookie there".to_owned()
        })?;
        let mut bytes = base64::engine::general_purpose::STANDARD
            .decode(first.data.as_bytes())
            .map_err(|error| error.to_string())?;
        let mut eof = first.eof;
        while !eof {
            let next = read(bytes.len() as u64, false).await?;
            let more = base64::engine::general_purpose::STANDARD
                .decode(next.data.as_bytes())
                .map_err(|error| error.to_string())?;
            if more.is_empty() {
                break;
            }
            bytes.extend_from_slice(&more);
            eof = next.eof;
        }
        // A file that changed while it was read in parts: once more.
        if bytes.len() as u64 > FILES_READ_MAX_BYTES {
            let again = read(0, true).await?;
            if again.sha256.as_deref() != Some(sha256.as_str()) {
                return Err("the file changed while it was read: open it again".to_owned());
            }
        }
        Ok((bytes, sha256))
    }

    /// Opens file `name` of `state`'s folder in the editor.
    pub fn files_edit(self, state: FilesState, name: String) {
        let Some(folder) = state.path.get_untracked() else {
            return;
        };
        let path = join(&folder, &name);
        if state
            .editing
            .with_untracked(|edit| edit.as_ref().is_some_and(|edit| edit.path == path))
            || !Self::files_leave(state)
        {
            return;
        }
        state.selected.set(Some(name.clone()));
        spawn_local(async move {
            let opened = self.files_whole(state, &path).await;
            // A later selection or editor wins while the read is in flight.
            if state.path.get_untracked().as_ref() != Some(&folder)
                || state.selected.get_untracked().as_ref() != Some(&name)
                || state.editing.with_untracked(Option::is_some)
            {
                return;
            }
            match opened {
                Ok((bytes, sha256)) => match editable_text(&bytes) {
                    Some((text, crlf, bom)) => {
                        state.edit_text.set(text.clone());
                        state.editing.set(Some(FileEdit {
                            name,
                            path,
                            saved: text,
                            sha256,
                            crlf,
                            bom,
                            saving: false,
                            conflict: None,
                            compare: None,
                            previewing: false,
                        }));
                    }
                    None => self.status.set(format!(
                        "{name} is not UTF-8 text: the editor does not open it"
                    )),
                },
                Err(error) => self.status.set(error),
            }
        });
    }

    /// Whether the file in `state`'s editor has unsaved changes.
    pub fn files_dirty(state: FilesState) -> bool {
        state.editing.with_untracked(|edit| {
            edit.as_ref()
                .is_some_and(|edit| state.edit_text.with_untracked(|text| *text != edit.saved))
        })
    }

    /// Whether `state` may leave the file in its editor: no changes, or the
    /// user says to drop them. Leaving closes the editor.
    pub fn files_leave(state: FilesState) -> bool {
        if Self::files_dirty(state) {
            let name = state
                .editing
                .with_untracked(|edit| edit.as_ref().map(|edit| edit.name.clone()))
                .unwrap_or_default();
            let drop = window()
                .confirm_with_message(&format!("Drop your changes to {name}?"))
                .unwrap_or(false);
            if !drop {
                return false;
            }
        }
        state.editing.set(None);
        true
    }

    /// Saves the editor's text over the file: expecting what was opened,
    /// or with `over` the SHA-256 now on disk (Overwrite).
    pub fn files_save(self, state: FilesState, over: Option<Option<String>>) {
        let Some(edit) = state.editing.get_untracked() else {
            return;
        };
        if edit.saving {
            return;
        }
        let Some(client) = self.client() else {
            return;
        };
        let Some(place) = self.files_place_of(state) else {
            return;
        };
        let text = state.edit_text.get_untracked();
        let bytes = file_bytes(&text, edit.crlf, edit.bom);
        let expect = match &over {
            None => Some(FilesExpect {
                sha256: Some(edit.sha256.clone()),
                absent: false,
            }),
            Some(Some(sha256)) => Some(FilesExpect {
                sha256: Some(sha256.clone()),
                absent: false,
            }),
            // Nothing known of what is there now: replace it.
            Some(None) => None,
        };
        let (machine, runtime, session) = names(&place);
        state.editing.update(|edit| {
            if let Some(edit) = edit {
                edit.saving = true;
            }
        });
        let path = edit.path.clone();
        spawn_local(async move {
            let saved = client
                .files_write(FilesWriteParams {
                    machine,
                    runtime,
                    session,
                    path,
                    data: base64::engine::general_purpose::STANDARD.encode(&bytes),
                    expect,
                })
                .await;
            state.editing.update(|editing| {
                let Some(editing) = editing else {
                    return;
                };
                editing.saving = false;
                match &saved {
                    Ok(written) => {
                        editing.saved = text.clone();
                        editing.sha256 = written.sha256.clone();
                        editing.conflict = None;
                        editing.compare = None;
                    }
                    Err(error) if error.error_code() == Some("fs_conflict") => {
                        let now = error
                            .error_data()
                            .and_then(|data| data.fields.get("sha256").cloned())
                            .and_then(|sha| sha.as_str().map(str::to_owned));
                        editing.conflict = Some(now);
                    }
                    Err(_) => {}
                }
            });
            match saved {
                Ok(_) => {
                    self.status.set(format!("Saved {}", edit.name));
                    self.list_files_in(state);
                }
                Err(error) if error.error_code() == Some("fs_conflict") => {}
                Err(error) => self.status.set(crate::errors::describe_full(&error)),
            }
        });
    }

    /// Drops the editor's changes and reads the file again.
    pub fn files_reload(self, state: FilesState) {
        let Some(edit) = state.editing.get_untracked() else {
            return;
        };
        state.editing.set(None);
        self.files_edit(state, edit.name);
    }

    /// Reads the file on disk to put beside the editor's text.
    pub fn files_compare(self, state: FilesState) {
        let Some(edit) = state.editing.get_untracked() else {
            return;
        };
        spawn_local(async move {
            match self.files_whole(state, &edit.path).await {
                Ok((bytes, _)) => {
                    let disk = editable_text(&bytes)
                        .map(|(text, _, _)| text)
                        .unwrap_or_else(|| String::from_utf8_lossy(&bytes).into_owned());
                    state.editing.update(|edit| {
                        if let Some(edit) = edit {
                            edit.compare = Some(disk);
                        }
                    });
                }
                Err(error) => self.status.set(error),
            }
        });
    }
}

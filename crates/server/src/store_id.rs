//! The daemon's store id (`ServerHello::store_id`): a random id made once
//! and kept in the data root, so a client that keeps a copy of the daemon's
//! data can tell a daemon that started afresh from the one it copied.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

/// The file under the data root that holds the id.
const STORE_ID_FILE: &str = "store_id";

/// The id kept in `data_root`, made and stored there when it holds none. It
/// is 32 lowercase hexadecimal digits. Two daemons starting at once on one
/// data root agree: only one write of the file wins, and the other reads it.
pub fn load_or_create(data_root: &Path) -> io::Result<String> {
    let path = data_root.join(STORE_ID_FILE);
    if let Some(id) = read(&path)? {
        return Ok(id);
    }
    let mut random = [0_u8; 16];
    getrandom::getrandom(&mut random).map_err(io::Error::other)?;
    let id = random
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    fs::create_dir_all(data_root)?;
    // Written whole to a file of its own and linked into place, so no reader
    // sees it half written and a second writer cannot replace it.
    let mut temporary = PathBuf::from(&path);
    temporary.set_extension(format!("{id}.tmp"));
    fs::write(&temporary, format!("{id}\n"))?;
    let linked = fs::hard_link(&temporary, &path);
    let _ = fs::remove_file(&temporary);
    match linked {
        Ok(()) => Ok(id),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            read(&path)?.ok_or_else(|| io::Error::other("the store id file is empty"))
        }
        Err(error) => Err(error),
    }
}

fn read(path: &Path) -> io::Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(text) => {
            let id = text.trim();
            Ok((!id.is_empty()).then(|| id.to_owned()))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::load_or_create;

    #[test]
    fn the_id_is_stable_for_a_data_root_and_differs_between_them() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let id = load_or_create(first.path()).unwrap();
        assert_eq!(load_or_create(first.path()).unwrap(), id);
        assert_ne!(load_or_create(second.path()).unwrap(), id);
    }

    #[test]
    fn an_id_already_kept_is_the_one_read() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("store_id"), "abc123\n").unwrap();
        assert_eq!(load_or_create(root.path()).unwrap(), "abc123");
    }
}

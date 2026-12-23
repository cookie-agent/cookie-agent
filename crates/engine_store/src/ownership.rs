use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

/// Lock file name in the unix layout, `<root-dir>/owner.lock`. The same name
/// inside a child directory is a legacy artifact this build sweeps away.
pub const OWNER_LOCK_FILE: &str = "owner.lock";
#[cfg(windows)]
const OWNER_LOCK_EXTENSION: &str = OWNER_LOCK_FILE;
/// Sidecar suffix in the Windows layout, `<root-id>.owner.lock`. A sidecar
/// inside `subagents/` is a legacy artifact this build sweeps away.
pub const OWNER_LOCK_SUFFIX: &str = ".owner.lock";

#[derive(Debug)]
pub struct HeldLock {
    _file: fs::File,
}

impl Drop for HeldLock {
    fn drop(&mut self) {
        let _ = cookie_agent_models::secure_store::unlock(&self._file);
    }
}

#[derive(Clone, Debug)]
pub struct WriteCapability {
    active: Arc<AtomicBool>,
}

#[derive(Debug)]
pub struct WriteAuthority {
    active: Arc<AtomicBool>,
}

impl Default for WriteAuthority {
    fn default() -> Self {
        Self::new()
    }
}

impl WriteAuthority {
    pub fn new() -> Self {
        Self {
            active: Arc::new(AtomicBool::new(true)),
        }
    }

    pub fn capability(&self) -> WriteCapability {
        WriteCapability {
            active: Arc::clone(&self.active),
        }
    }
}

impl Drop for WriteAuthority {
    fn drop(&mut self) {
        self.active.store(false, Ordering::Release);
    }
}

impl WriteCapability {
    pub fn authorizes(&self, expected: &Self) -> bool {
        Arc::ptr_eq(&self.active, &expected.active) && self.active.load(Ordering::Acquire)
    }
}

#[derive(Debug)]
pub enum SessionOwnership {
    Owned(HeldLock),
    Foreign,
}

/// Path of the ownership lock guarding the tree rooted at `root_dir`.
///
/// `root_dir` is always a *root* session's directory. On unix the lock lives
/// inside it; on Windows it is a sidecar beside it, so the open handle never
/// blocks the publication rename. Children of the tree have no lock file.
pub fn owner_lock_path(root_dir: &Path) -> PathBuf {
    #[cfg(unix)]
    {
        root_dir.join(OWNER_LOCK_FILE)
    }
    #[cfg(windows)]
    {
        root_dir.with_extension(OWNER_LOCK_EXTENSION)
    }
}

/// Whether `path` is a root tree's ownership lock in either platform layout.
///
/// A lock filed inside a `subagents/` directory is a legacy per-child artifact
/// and is deliberately not recognized: this build never writes one, and the
/// tree load removes the ones an older build left behind.
#[cfg(any(test, feature = "test-support"))]
pub fn is_owner_lock_path(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    if name == OWNER_LOCK_FILE {
        let Some(session_dir) = path.parent() else {
            return false;
        };
        return session_dir
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(is_canonical_uuid)
            && !is_subagents_dir(session_dir.parent());
    }
    name.strip_suffix(OWNER_LOCK_SUFFIX)
        .is_some_and(is_canonical_uuid)
        && !is_subagents_dir(path.parent())
}

#[cfg(any(test, feature = "test-support"))]
fn is_subagents_dir(path: Option<&Path>) -> bool {
    path.and_then(Path::file_name)
        .is_some_and(|name| name == crate::session::SUBAGENTS_DIR)
}

#[cfg(any(test, feature = "test-support"))]
fn is_canonical_uuid(value: &str) -> bool {
    uuid::Uuid::parse_str(value).is_ok_and(|id| id.hyphenated().to_string() == value)
}

/// How long [`try_acquire`] waits for a held lock: far longer than
/// [`is_unheld`] holds one to look, and nothing beside an owner, which holds it
/// until it exits.
const LOOK_BUDGET: std::time::Duration = std::time::Duration::from_millis(20);

/// Whether no process, this one included, holds the lock of the tree rooted at
/// `root_dir`. A lock can only be looked at by taking it, so this takes it and
/// lets go at once.
pub fn is_unheld(root_dir: &Path) -> std::io::Result<bool> {
    let file = match fs::File::open(owner_lock_path(root_dir)) {
        Ok(file) => file,
        // Whoever holds a tree's lock made the file.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(true),
        Err(error) => return Err(error),
    };
    let unheld = cookie_agent_models::secure_store::try_lock_once(&file)?;
    if unheld {
        cookie_agent_models::secure_store::unlock(&file)?;
    }
    Ok(unheld)
}

/// Classifies ownership of the tree rooted at `root_dir`, taking its lock when
/// the lock is free.
pub fn try_acquire(root_dir: &Path) -> std::io::Result<SessionOwnership> {
    let path = owner_lock_path(root_dir);
    #[cfg(windows)]
    let file = match cookie_agent_models::secure_store::create_windows_private_lock_file(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            // Denying delete sharing prevents another process from renaming or replacing
            // the pathname while this handle is the session's ownership authority.
            cookie_agent_models::secure_store::open_windows_private_lock_file(&path)?
        }
        Err(error) => return Err(error),
    };
    #[cfg(unix)]
    let file = {
        let mut options = fs::OpenOptions::new();
        options.read(true).write(true).create(true);
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
        options.open(path)?
    };
    match cookie_agent_models::secure_store::lock_within_file(&file, LOOK_BUDGET) {
        Ok(true) => {
            #[cfg(unix)]
            repair_unix_lock_permissions(&file)?;
            #[cfg(windows)]
            repair_windows_lock_acl(&file)?;
            Ok(SessionOwnership::Owned(HeldLock { _file: file }))
        }
        Ok(false) => Ok(SessionOwnership::Foreign),
        Err(error) => Err(error),
    }
}

#[cfg(unix)]
fn repair_unix_lock_permissions(file: &fs::File) -> std::io::Result<()> {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

    let metadata = file.metadata()?;
    // SAFETY: geteuid has no preconditions and does not retain pointers.
    if metadata.uid() != unsafe { libc::geteuid() } {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "session ownership lock has a foreign owner",
        ));
    }
    file.set_permissions(fs::Permissions::from_mode(0o600))
}

#[cfg(windows)]
fn repair_windows_lock_acl(file: &fs::File) -> std::io::Result<()> {
    // ACL operations must target the LockFileEx handle. A pathname lookup could inspect a
    // replacement while HeldLock still protects the old file object, creating two owners.
    if cookie_agent_models::secure_store::verify_windows_private_file_handle(file).is_err() {
        cookie_agent_models::secure_store::repair_windows_private_file_handle_acl(file)?;
        cookie_agent_models::secure_store::verify_windows_private_file_handle(file)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{fs, path::Path};

    use super::{SessionOwnership, is_owner_lock_path, is_unheld, owner_lock_path, try_acquire};

    #[cfg(unix)]
    #[test]
    fn owner_lock_is_inside_the_root_directory_on_unix() {
        let root_dir = Path::new("sessions").join("0198a5d4-4216-7c73-8385-6954cb683af1");
        let lock = owner_lock_path(&root_dir);
        assert_eq!(lock, root_dir.join("owner.lock"));
        assert!(is_owner_lock_path(&lock));
    }

    #[cfg(windows)]
    #[test]
    fn owner_lock_is_a_root_sidecar_on_windows() {
        let root_dir = Path::new("sessions").join("0198a5d4-4216-7c73-8385-6954cb683af1");
        let lock = owner_lock_path(&root_dir);
        assert_eq!(
            lock,
            Path::new("sessions").join("0198a5d4-4216-7c73-8385-6954cb683af1.owner.lock")
        );
        assert!(is_owner_lock_path(&lock));
    }

    #[test]
    fn owner_lock_artifacts_recognize_only_valid_cross_platform_layouts() {
        let id = "0198a5d4-4216-7c73-8385-6954cb683af1";
        assert!(is_owner_lock_path(
            &Path::new("sessions").join(id).join("owner.lock")
        ));
        assert!(is_owner_lock_path(
            &Path::new("sessions").join(format!("{id}.owner.lock"))
        ));
        for path in [
            Path::new("sessions").join("owner.lock"),
            Path::new("sessions").join("not-a-uuid").join("owner.lock"),
            Path::new("sessions").join(".owner.lock"),
            Path::new("sessions").join("not-a-uuid.owner.lock"),
            Path::new("sessions").join("0198a5d442167c7383856954cb683af1.owner.lock"),
            Path::new("sessions").join("0198A5D4-4216-7C73-8385-6954CB683AF1.owner.lock"),
            Path::new("sessions").join(format!("{id}.not-owner.lock")),
        ] {
            assert!(!is_owner_lock_path(&path), "accepted {path:?}");
        }
    }

    /// Only roots are locked, so neither legacy per-child layout is an
    /// ownership lock this build recognizes.
    #[test]
    fn legacy_child_lock_layouts_are_not_owner_locks() {
        let root = "0198a5d4-4216-7c73-8385-6954cb683af1";
        let child = "0198a5d4-4216-7c73-8385-6954cb683af2";
        let subagents = Path::new("sessions").join(root).join("subagents");
        for path in [
            subagents.join(child).join("owner.lock"),
            subagents.join(format!("{child}.owner.lock")),
        ] {
            assert!(!is_owner_lock_path(&path), "accepted {path:?}");
        }
    }

    /// Looking at a lock never makes another process take the tree for held.
    #[test]
    fn looking_at_a_lock_does_not_keep_anyone_from_taking_it() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let root = directory.path();
        assert!(is_unheld(root).expect("a tree never locked"));
        assert!(!owner_lock_path(root).exists(), "looking makes no file");
        let SessionOwnership::Owned(lock) = try_acquire(root).expect("the lock") else {
            panic!("the lock is free");
        };
        assert!(!is_unheld(root).expect("a held tree"));
        drop(lock);
        assert!(is_unheld(root).expect("a released tree"));

        let done = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                while !done.load(std::sync::atomic::Ordering::Relaxed) {
                    is_unheld(root).expect("a look");
                    // A look comes with a read of a whole log, never back to back.
                    std::thread::sleep(std::time::Duration::from_micros(500));
                }
            });
            let taken = (0..1000)
                .filter(|_| matches!(try_acquire(root), Ok(SessionOwnership::Owned(_))))
                .count();
            done.store(true, std::sync::atomic::Ordering::Relaxed);
            assert_eq!(taken, 1000);
        });
    }

    #[test]
    fn a_second_descriptor_in_the_same_process_cannot_acquire_ownership() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let first = try_acquire(directory.path()).expect("first classification");
        assert!(matches!(first, SessionOwnership::Owned(_)));
        let second = try_acquire(directory.path()).expect("second classification");
        assert!(matches!(second, SessionOwnership::Foreign));
        drop(first);
        let third = try_acquire(directory.path()).expect("classification after drop");
        assert!(matches!(third, SessionOwnership::Owned(_)));
    }

    #[cfg(unix)]
    #[test]
    fn acquiring_an_existing_unix_lock_repairs_its_mode() {
        use std::os::unix::fs::PermissionsExt as _;

        let directory = tempfile::tempdir().expect("temporary directory");
        let lock_path = owner_lock_path(directory.path());
        fs::write(&lock_path, []).expect("legacy lock file");
        fs::set_permissions(&lock_path, fs::Permissions::from_mode(0o666))
            .expect("legacy lock mode");

        let lock = try_acquire(directory.path()).expect("repair and acquire");

        assert!(matches!(lock, SessionOwnership::Owned(_)));
        assert_eq!(
            fs::metadata(lock_path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[cfg(windows)]
    #[test]
    fn acquiring_an_existing_windows_lock_repairs_its_acl() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let sessions = directory.path().join("sessions");
        cookie_agent_models::secure_store::SecureDirectory::open(&sessions)
            .expect("private sessions directory");
        let session_dir = sessions.join("0198a5d4-4216-7c73-8385-6954cb683af1");
        let lock_path = owner_lock_path(&session_dir);
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&lock_path)
            .expect("legacy inherited-ACL sidecar");
        assert!(
            cookie_agent_models::secure_store::verify_windows_private_creation(&lock_path).is_err()
        );

        let lock = try_acquire(&session_dir).expect("repair and acquire");

        let SessionOwnership::Owned(lock) = lock else {
            panic!("legacy sidecar was not acquired");
        };
        cookie_agent_models::secure_store::verify_windows_private_file_handle(&lock._file)
            .expect("repaired locked-handle ACL");
        let renamed = lock_path.with_extension("renamed");
        assert!(
            fs::rename(&lock_path, renamed).is_err(),
            "held ownership handle must deny pathname replacement"
        );
    }
}

use std::{
    collections::{BTreeSet, VecDeque},
    fs::File,
    io::{BufRead, BufReader, Seek, SeekFrom},
};

use bytes::Bytes;
use cookie_agent_runtime_api::text_tools::{
    LineCounter, LinePager, LineRequest, LineWindow, NumberedPage,
};
use sha2::{Digest, Sha256};

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ArtifactPage {
    pub(crate) content: String,
    pub(crate) next_offset_lines: Option<u64>,
}

const MAX_TRANSITIVE_ARTIFACT_BYTES: u64 = 2 * 1024 * 1024;
const VERIFIED_FILE_CACHE_CAPACITY: usize = 32;
/// How much of a blob one read takes as it goes through it.
const READ_BUFFER_BYTES: usize = 256 * 1024;
/// What the cached attachments of one tree hold at most together, the newest
/// kept whatever its size: an attachment can be 25 MB, and every model
/// request of the tree sends its history's attachments again.
const VERIFIED_BYTES_CACHE_MAX_BYTES: usize = 64 * 1024 * 1024;

/// How long a file must have been left alone for its [`FileStamp`] to be
/// trusted. File times can be as coarse as a clock tick: a write right after
/// the stamp could leave it the same.
const STAMP_SETTLED: std::time::Duration = std::time::Duration::from_millis(100);

/// What tells a file changed after it was verified, short of reading it: a
/// handle pins a blob against being replaced, but not against a write into it.
#[derive(Clone, Debug, Eq, PartialEq)]
struct FileStamp {
    length: u64,
    modified: std::time::SystemTime,
    #[cfg(unix)]
    changed: (i64, i64),
}

impl FileStamp {
    /// The stamp of `file`; `None` when it has none to trust yet, because it
    /// changed too recently, or its times cannot be read.
    fn of(file: &File) -> Option<Self> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt as _;

        let metadata = file.metadata().ok()?;
        let modified = metadata.modified().ok()?;
        let now = std::time::SystemTime::now();
        let settled = |at: std::time::SystemTime| {
            now.duration_since(at).is_ok_and(|age| age >= STAMP_SETTLED)
        };
        if !settled(modified) {
            return None;
        }
        #[cfg(unix)]
        let changed = (metadata.ctime(), metadata.ctime_nsec());
        #[cfg(unix)]
        if !settled(
            std::time::UNIX_EPOCH
                + std::time::Duration::new(
                    u64::try_from(changed.0).ok()?,
                    u32::try_from(changed.1).ok()?,
                ),
        ) {
            return None;
        }
        Some(Self {
            length: metadata.len(),
            modified,
            #[cfg(unix)]
            changed,
        })
    }
}

#[derive(Debug, Default)]
struct VerifiedFileCache {
    entries: VecDeque<(String, File, Option<FileStamp>)>,
    generation: u64,
}

impl VerifiedFileCache {
    fn take_stamped(&mut self, digest: &str) -> Option<(File, Option<FileStamp>)> {
        let index = self
            .entries
            .iter()
            .position(|(cached, _, _)| cached == digest)?;
        self.entries
            .remove(index)
            .map(|(_, file, stamp)| (file, stamp))
    }

    fn take(&mut self, digest: &str) -> Option<File> {
        self.take_stamped(digest).map(|(file, _)| file)
    }

    fn insert(&mut self, digest: String, file: File) {
        let _ = self.take(&digest);
        if self.entries.len() == VERIFIED_FILE_CACHE_CAPACITY {
            self.entries.pop_front();
        }
        let stamp = FileStamp::of(&file);
        self.entries.push_back((digest, file, stamp));
    }

    fn evict(&mut self, digest: &str) {
        self.generation = self.generation.wrapping_add(1);
        let _ = self.take(digest);
    }

    fn restore(&mut self, digest: &str, file: File, generation: u64) {
        // GC may evict while a checked-out handle is being verified. Do not put
        // a handle back after that invalidation and resurrect a removed blob.
        if self.generation == generation {
            self.insert(digest.to_owned(), file);
        }
    }
}

#[cfg(test)]
type IoHook = std::sync::Arc<dyn Fn(&str, &str) -> std::io::Result<()> + Send + Sync>;

#[cfg(test)]
#[derive(Default)]
pub(crate) struct ArtifactIoTestHook(
    std::sync::Mutex<Option<IoHook>>,
    std::sync::Mutex<Option<std::sync::Arc<ArtifactIoTestHook>>>,
);

#[cfg(test)]
impl std::fmt::Debug for ArtifactIoTestHook {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ArtifactIoTestHook")
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
impl ArtifactIoTestHook {
    pub(crate) fn set(&self, hook: IoHook) {
        *self.0.lock().unwrap() = Some(hook);
    }

    /// Inherit hooks registered on `parent`, which is how a router's registered
    /// gate reaches the stores it opens lazily.
    pub(crate) fn attach_parent(&self, parent: &std::sync::Arc<ArtifactIoTestHook>) {
        *self.1.lock().unwrap() = Some(Arc::clone(parent));
    }

    pub(crate) fn run(&self, operation: &str, key: &str) -> std::io::Result<()> {
        let hook = self.0.lock().unwrap().clone();
        if let Some(hook) = hook {
            return hook(operation, key);
        }
        let parent = self.1.lock().unwrap().clone();
        parent.map_or(Ok(()), |parent| parent.run(operation, key))
    }
}

#[derive(Debug, Default)]
struct VerifiedBytesCache {
    entries: VecDeque<(String, Bytes)>,
    generation: u64,
}

impl VerifiedBytesCache {
    fn get(&mut self, digest: &str) -> Option<Bytes> {
        let index = self
            .entries
            .iter()
            .position(|(cached, _)| cached == digest)?;
        let entry = self.entries.remove(index)?;
        let bytes = entry.1.clone();
        self.entries.push_back(entry);
        Some(bytes)
    }

    fn insert(&mut self, digest: String, bytes: Bytes) {
        self.entries.retain(|(key, _)| key != &digest);
        self.entries.push_back((digest, bytes));
        let mut total = self
            .entries
            .iter()
            .map(|(_, bytes)| bytes.len())
            .sum::<usize>();
        while self.entries.len() > 1 && total > VERIFIED_BYTES_CACHE_MAX_BYTES {
            if let Some((_, oldest)) = self.entries.pop_front() {
                total -= oldest.len();
            }
        }
    }

    fn evict(&mut self, digest: &str) {
        self.generation = self.generation.wrapping_add(1);
        if let Some(index) = self.entries.iter().position(|(cached, _)| cached == digest) {
            self.entries.remove(index);
        }
    }
}

#[cfg(test)]
mod verified_bytes_cache_tests {
    use bytes::Bytes;

    use super::VerifiedBytesCache;

    #[test]
    fn cache_returns_shared_content_by_digest() {
        let mut cache = VerifiedBytesCache::default();
        let bytes = Bytes::from_static(b"verified attachment");
        cache.insert("a".repeat(64), bytes.clone());

        let cached = cache.get(&"a".repeat(64)).expect("cached bytes");
        assert_eq!(cached, bytes);
        assert_eq!(cached.as_ptr(), bytes.as_ptr());
    }

    #[test]
    fn many_small_attachments_all_stay() {
        let mut cache = VerifiedBytesCache::default();
        let digest = |index: usize| format!("{index:064}");
        for index in 0..100 {
            cache.insert(digest(index), Bytes::from(vec![0_u8; 1024]));
        }
        for index in 0..100 {
            assert!(cache.get(&digest(index)).is_some(), "attachment {index}");
        }
    }

    #[test]
    fn cache_keeps_the_newest_attachments_within_its_byte_bound() {
        let mut cache = VerifiedBytesCache::default();
        let blob = |megabytes: usize| Bytes::from(vec![0_u8; megabytes * 1024 * 1024]);
        cache.insert("a".repeat(64), blob(30));
        cache.insert("b".repeat(64), blob(30));
        // 90 MiB would pass the 64 MiB bound: the oldest goes.
        cache.insert("c".repeat(64), blob(30));
        assert!(cache.get(&"a".repeat(64)).is_none());
        assert!(cache.get(&"b".repeat(64)).is_some());
        assert!(cache.get(&"c".repeat(64)).is_some());
        // One larger than the bound is still kept, alone.
        cache.insert("d".repeat(64), blob(70));
        assert_eq!(cache.entries.len(), 1);
        assert!(cache.get(&"d".repeat(64)).is_some());
    }
}

pub(crate) fn is_digest_name_common(name: &str) -> bool {
    name.len() == 64
        && name
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// Streams the whole of `file` to `sink`, in chunks, while it checks the
/// SHA-256 of its content against `digest`; fails after the last chunk when
/// they differ. `after_first_read` runs once the first chunk is handed on.
fn read_verified_file(
    file: &mut File,
    digest: &str,
    verified: Option<&FileStamp>,
    after_first_read: impl FnOnce() -> std::io::Result<()>,
    mut sink: impl FnMut(&[u8]),
) -> std::io::Result<()> {
    file.seek(SeekFrom::Start(0))?;
    let mut reader = BufReader::with_capacity(READ_BUFFER_BYTES, file);
    let mut hasher = verified.is_none().then(Sha256::new);
    let mut after_first_read = Some(after_first_read);
    loop {
        let buffer = reader.fill_buf()?;
        if buffer.is_empty() {
            break;
        }
        let length = buffer.len();
        if let Some(hasher) = &mut hasher {
            hasher.update(buffer);
        }
        sink(buffer);
        reader.consume(length);
        if let Some(after_first_read) = after_first_read.take() {
            after_first_read()?;
        }
    }
    let changed =
        verified.is_some_and(|stamp| FileStamp::of(reader.get_ref()).as_ref() != Some(stamp));
    if changed || hasher.is_some_and(|hasher| format!("{:x}", hasher.finalize()) != digest) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "artifact content does not match its digest",
        ));
    }
    Ok(())
}

/// The raw lines `offset_lines..offset_lines + limit_lines`, zero-based, of
/// the verified `file`.
fn read_verified_file_paged(
    file: &mut File,
    digest: &str,
    verified: Option<&FileStamp>,
    offset_lines: u64,
    limit_lines: u64,
    after_first_read: impl FnOnce() -> std::io::Result<()>,
) -> std::io::Result<ArtifactPage> {
    if limit_lines == 0 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "artifact page limit must be positive",
        ));
    }
    let mut line_index = 0_u64;
    let mut content = Vec::new();
    let mut read_lines = 0_u64;
    let mut has_more = false;
    let mut line_start = true;
    let mut too_large = false;
    read_verified_file(file, digest, verified, after_first_read, |mut chunk| {
        while !chunk.is_empty() {
            let length = chunk
                .iter()
                .position(|byte| *byte == b'\n')
                .map_or(chunk.len(), |index| index + 1);
            let bytes = &chunk[..length];
            let newline = bytes.last() == Some(&b'\n');
            if line_index >= offset_lines {
                if line_index - offset_lines < limit_lines {
                    if line_start {
                        read_lines = read_lines.saturating_add(1);
                    }
                    if content.len().saturating_add(bytes.len())
                        > cookie_agent_protocol::PersistedToolResult::MAX_OUTPUT_BYTES
                    {
                        too_large = true;
                    } else if !too_large {
                        content.extend_from_slice(bytes);
                    }
                } else {
                    has_more = true;
                }
            }
            if newline {
                line_index = line_index.saturating_add(1);
            }
            line_start = newline;
            chunk = &chunk[length..];
        }
    })?;
    if too_large {
        return Err(std::io::Error::new(
            std::io::ErrorKind::FileTooLarge,
            "artifact page exceeds the 2 MiB output limit",
        ));
    }
    Ok(ArtifactPage {
        content: String::from_utf8_lossy(&content).into_owned(),
        next_offset_lines: has_more.then_some(offset_lines.saturating_add(read_lines)),
    })
}

/// The page `window` of the verified `file`, numbered as `read` numbers a
/// file's lines, in at most `budget` bytes; bytes that are not UTF-8 show
/// as replacement characters.
fn read_verified_file_numbered(
    file: &mut File,
    digest: &str,
    verified: Option<&FileStamp>,
    window: LineWindow,
    budget: usize,
    after_first_read: impl FnOnce() -> std::io::Result<()>,
) -> std::io::Result<NumberedPage> {
    let mut pager = LinePager::new(window, budget).lossy();
    read_verified_file(file, digest, verified, after_first_read, |chunk| {
        pager.push(chunk).expect("a lossy pager takes any bytes");
    })?;
    Ok(pager.finish().expect("a lossy pager takes any bytes"))
}

pub(crate) mod delivery;
mod platform;
pub(crate) mod reads;
pub(crate) mod uploads;

/// One tree's content-addressed blobs. Each is named by the SHA-256 of its
/// content and never changes once published; readers verify the digest.
#[derive(Debug)]
pub(crate) struct ArtifactStore {
    #[cfg(test)]
    pub(crate) io_test_hook: ArtifactIoTestHook,
    directory: platform::Directory,
    /// Where the directory is: blobs are drawn from here, and their
    /// thumbnails kept in `thumbnails/` beside it.
    path: std::path::PathBuf,
    verified_reads: std::sync::Mutex<VerifiedFileCache>,
    /// Handles [`ArtifactStore::read_range`] verified once, when it opened
    /// them; ranges of a cached handle are served without hashing again.
    verified_ranges: std::sync::Mutex<VerifiedFileCache>,
    verified_attachment_bytes: std::sync::Mutex<VerifiedBytesCache>,
}

impl ArtifactStore {
    pub(crate) fn open(directory: std::path::PathBuf) -> std::io::Result<std::sync::Arc<Self>> {
        Ok(std::sync::Arc::new(Self {
            #[cfg(test)]
            io_test_hook: ArtifactIoTestHook::default(),
            directory: platform::Directory::at(directory.clone())?,
            path: directory,
            verified_reads: std::sync::Mutex::default(),
            verified_ranges: std::sync::Mutex::default(),
            verified_attachment_bytes: std::sync::Mutex::default(),
        }))
    }

    #[cfg(test)]
    pub(crate) fn retain(
        &self,
        content: &[u8],
    ) -> std::io::Result<(cookie_agent_protocol::ArtifactReference, String)> {
        let digest = sha256_hex(content);
        self.retain_digest(content, &digest, false)?;
        Ok((artifact_reference(&digest), digest))
    }

    fn retain_digest(&self, content: &[u8], digest: &str, durable: bool) -> std::io::Result<()> {
        use std::io::Write as _;
        if !self.holds(digest, content.len() as u64)? {
            let temporary_name = format!(".{digest}.{}.tmp", uuid::Uuid::now_v7());
            let result = (|| -> std::io::Result<()> {
                self.directory.create(&temporary_name)?.write_all(content)?;
                self.publish(&temporary_name, digest, content.len() as u64, durable)
            })();
            if result.is_err() {
                let _ = self.directory.remove(&temporary_name);
            }
            result?;
        } else if durable {
            // Also make a deduplicated blob durable: it may have been written
            // by a build that did not sync artifacts, or by an interrupted publish.
            self.sync_blob(digest)?;
        }
        Ok(())
    }

    /// Whether a blob of `byte_length` bytes is stored under `digest`. Names
    /// are content addresses, so that blob is the content; a torn one (wrong
    /// length) is replaced, and readers verify digests anyway.
    pub(crate) fn holds(&self, digest: &str, byte_length: u64) -> std::io::Result<bool> {
        Ok(self.directory.len(digest)? == Some(byte_length))
    }

    /// Gives a fully written temporary its content address. Durable stores
    /// sync the file and directory before a durable reference can name it.
    fn publish(
        &self,
        temporary: &str,
        digest: &str,
        byte_length: u64,
        durable: bool,
    ) -> std::io::Result<()> {
        if self.holds(digest, byte_length)? {
            self.directory.remove(temporary)?;
            return if durable {
                self.sync_blob(digest)
            } else {
                Ok(())
            };
        }
        if durable {
            self.directory.sync_file(temporary)?;
        }
        match self.directory.rename(temporary, digest) {
            Ok(()) => {}
            // A concurrent writer of the same content took the name first, and
            // Windows cannot always replace a blob a reader holds open.
            Err(_) if self.holds(digest, byte_length)? => {
                self.directory.remove(temporary)?;
                return if durable {
                    self.sync_blob(digest)
                } else {
                    Ok(())
                };
            }
            Err(error) => return Err(error),
        }
        if durable {
            self.directory.sync(&self.path)?;
        }
        Ok(())
    }

    fn sync_blob(&self, digest: &str) -> std::io::Result<()> {
        self.directory.sync_file(digest)?;
        self.directory.sync(&self.path)
    }

    /// Invalidate both before and after unlink: checked-out readers may finish
    /// on their old handles, but no subsequent read should return that content.
    fn evict(&self, digest: &str) {
        self.verified_reads
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .evict(digest);
        self.verified_ranges
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .evict(digest);
        self.verified_attachment_bytes
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .evict(digest);
    }

    /// Where blob `digest` is, for a tool that reads it by path; readers
    /// that can verify it go through the store instead.
    pub(crate) fn blob_file(&self, digest: &str) -> std::path::PathBuf {
        self.path.join(digest)
    }

    fn thumbnail_path(
        &self,
        digest: &str,
        format: crate::assets::thumbnail::Format,
    ) -> std::path::PathBuf {
        self.path
            .parent()
            .unwrap_or(&self.path)
            .join(ARTIFACT_THUMBNAILS_DIR)
            .join(format!("{digest}.{}", format.extension()))
    }

    /// The thumbnail kept of blob `digest`, if any
    /// (`docs/site/specs/attachment-handling.md` section 5.1).
    pub(crate) fn kept_thumbnail(&self, digest: &str) -> Option<crate::assets::thumbnail::Picture> {
        if !is_digest_name_common(digest) {
            return None;
        }
        crate::assets::thumbnail::Format::ALL
            .into_iter()
            .find_map(|format| {
                let bytes = std::fs::read(self.thumbnail_path(digest, format)).ok()?;
                crate::assets::thumbnail::Picture::of(bytes, format)
            })
    }

    /// Keeps `picture` as the thumbnail of blob `digest` while the store
    /// holds the blob, beside the tree's blobs so it goes with the tree and
    /// with the blob.
    pub(crate) fn keep_thumbnail(
        &self,
        digest: &str,
        picture: &crate::assets::thumbnail::Picture,
    ) -> std::io::Result<()> {
        if !is_digest_name_common(digest) || self.directory.len(digest)?.is_none() {
            return Ok(());
        }
        let path = self.thumbnail_path(digest, picture.format);
        let folder = path.parent().expect("a thumbnail has a folder");
        write_atomic_beside(folder, digest, &path, &picture.bytes)
    }

    /// The copy of image blob `digest` (`bytes`, of `media_type`) a model is
    /// sent, when the image needs one ([`crate::model_image`]): kept in
    /// `model-images/` beside the blobs once made, so every later request
    /// sends the same bytes. `None` sends the original: it needs no copy, or
    /// no copy of it fits (kept too, as a `.none` marker, so it is not tried
    /// again).
    pub(crate) fn model_image(
        &self,
        digest: &str,
        bytes: &[u8],
        media_type: &str,
    ) -> Option<(Bytes, &'static str)> {
        use crate::model_image::{CopyFormat, MAX_EDGE, make_copy, needs_copy};
        if !is_digest_name_common(digest) || !needs_copy(media_type, bytes) {
            return None;
        }
        let folder = self
            .path
            .parent()
            .unwrap_or(&self.path)
            .join(ARTIFACT_MODEL_IMAGES_DIR);
        let name = |extension: &str| folder.join(format!("{digest}-{MAX_EDGE}.{extension}"));
        if name("none").exists() {
            return None;
        }
        for format in CopyFormat::ALL {
            if let Ok(kept) = std::fs::read(name(format.extension())) {
                return Some((Bytes::from(kept), format.media_type()));
            }
        }
        let made = make_copy(bytes);
        let (path, content) = match &made {
            Some(copy) => (name(copy.format.extension()), copy.bytes.as_slice()),
            None => (name("none"), &[][..]),
        };
        if let Err(error) = write_atomic_beside(&folder, digest, &path, content) {
            tracing::warn!(%error, digest, "could not keep the copy of an image a model is sent");
        }
        made.map(|copy| (Bytes::from(copy.bytes), copy.format.media_type()))
    }

    /// Hard-links blob `digest` into `into`; a blob this store lacks is
    /// skipped and one `into` already has is kept.
    pub(crate) fn link_to(&self, into: &Self, digest: &str) -> std::io::Result<()> {
        if !is_digest_name_common(digest) {
            return Ok(());
        }
        self.directory.link_to(&into.directory, digest)
    }

    pub(crate) fn open_existing(&self, name: &str) -> std::io::Result<Option<File>> {
        self.directory.open(name)
    }

    pub(crate) fn read_paged(
        &self,
        digest: &str,
        offset_lines: u64,
        limit_lines: u64,
    ) -> std::io::Result<ArtifactPage> {
        self.read_verified_inner(digest, true, |file, verified| {
            read_verified_file_paged(file, digest, verified, offset_lines, limit_lines, || Ok(()))
        })
    }

    #[cfg(test)]
    pub(super) fn read_paged_with_hook(
        &self,
        digest: &str,
        offset_lines: u64,
        limit_lines: u64,
        hook: impl FnOnce() -> std::io::Result<()>,
    ) -> std::io::Result<ArtifactPage> {
        self.read_verified_inner(digest, false, |file, verified| {
            read_verified_file_paged(file, digest, verified, offset_lines, limit_lines, hook)
        })
    }

    /// The page `window` of blob `digest`, numbered as `read` numbers a
    /// file's lines, its numbered lines in at most `budget` bytes.
    pub(crate) fn read_numbered(
        &self,
        digest: &str,
        window: LineWindow,
        budget: usize,
    ) -> std::io::Result<NumberedPage> {
        self.read_verified_inner(digest, true, |file, verified| {
            read_verified_file_numbered(file, digest, verified, window, budget, || Ok(()))
        })
    }

    /// The lines of blob `digest`, as a page counts them.
    pub(crate) fn count_lines(&self, digest: &str) -> std::io::Result<usize> {
        self.read_verified_inner(digest, true, |file, verified| {
            let mut counter = LineCounter::default();
            read_verified_file(
                file,
                digest,
                verified,
                || Ok(()),
                |chunk| {
                    counter.push(chunk);
                },
            )?;
            Ok(counter.lines())
        })
    }

    /// A verified blob of at most `max_bytes`, for recognizing manifests.
    fn read_small_verified_blob(
        &self,
        digest: &str,
        max_bytes: u64,
    ) -> std::io::Result<Option<Vec<u8>>> {
        let Some(file) = self.open_existing(digest)? else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "artifact missing",
            ));
        };
        let size = file.metadata()?.len();
        if size > max_bytes {
            return Ok(None);
        }
        self.read_verified_inner(digest, false, |file, verified| {
            let mut bytes = Vec::with_capacity(size as usize);
            read_verified_file(
                file,
                digest,
                verified,
                || Ok(()),
                |chunk| {
                    if bytes.len() as u64 <= max_bytes {
                        bytes.extend_from_slice(chunk);
                    }
                },
            )?;
            Ok((bytes.len() as u64 <= max_bytes).then_some(bytes))
        })
    }

    /// Runs `read` on a handle of blob `digest`, and keeps the handle for the
    /// next reader. `read` verifies the blob as it reads unless it is handed
    /// a stamp: the handle was verified when kept, and the file has not changed
    /// since, which it checks again after reading. Paging through a large blob
    /// would otherwise hash all of it for every page.
    fn read_verified_inner<T>(
        &self,
        digest: &str,
        #[cfg_attr(not(test), allow(unused_variables))] run_read_hook: bool,
        read: impl FnOnce(&mut File, Option<&FileStamp>) -> std::io::Result<T>,
    ) -> std::io::Result<T> {
        if !is_digest_name_common(digest) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "invalid artifact digest",
            ));
        }
        let (cached, generation) = {
            let mut verified = self
                .verified_reads
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            (verified.take_stamped(digest), verified.generation)
        };
        let (mut file, verified) = match cached {
            Some((file, stamp)) => {
                let unchanged = stamp.filter(|stamp| FileStamp::of(&file).as_ref() == Some(stamp));
                (file, unchanged)
            }
            None => (
                self.directory.open_reader(digest)?.ok_or_else(|| {
                    std::io::Error::new(std::io::ErrorKind::NotFound, "artifact missing")
                })?,
                None,
            ),
        };
        #[cfg(test)]
        if run_read_hook {
            self.io_test_hook.run("read", digest)?;
        }
        let page = read(&mut file, verified.as_ref())?;
        self.verified_reads
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .restore(digest, file, generation);
        Ok(page)
    }

    /// The digests of the blobs whose digest starts with `prefix`, in order.
    pub(crate) fn digests_with_prefix(&self, prefix: &str) -> std::io::Result<Vec<String>> {
        let mut digests = self
            .directory
            .names()?
            .into_iter()
            .filter(|name| is_digest_name_common(name) && name.starts_with(prefix))
            .collect::<Vec<_>>();
        digests.sort();
        Ok(digests)
    }

    /// Up to `length` bytes of blob `digest` from `offset`, its length, and
    /// its first [`MEDIA_SNIFF_BYTES`] for recognizing what it is. The whole
    /// blob is verified against its digest when it is opened; a handle kept
    /// open pins the content it verified.
    ///
    /// [`MEDIA_SNIFF_BYTES`]: cookie_agent_runtime_api::media::MEDIA_SNIFF_BYTES
    pub(crate) fn read_range(
        &self,
        digest: &str,
        offset: u64,
        length: u64,
    ) -> std::io::Result<ArtifactRange> {
        use std::io::Read as _;

        if !is_digest_name_common(digest) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "invalid artifact digest",
            ));
        }
        let (cached, generation) = {
            let mut verified = self
                .verified_ranges
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            (verified.take(digest), verified.generation)
        };
        let mut file = match cached {
            Some(file) => file,
            None => {
                let mut file = self.directory.open_reader(digest)?.ok_or_else(|| {
                    std::io::Error::new(std::io::ErrorKind::NotFound, "artifact missing")
                })?;
                file.seek(SeekFrom::Start(0))?;
                let mut hasher = Sha256::new();
                std::io::copy(&mut file, &mut hasher)?;
                if format!("{:x}", hasher.finalize()) != digest {
                    return Err(invalid("artifact content does not match its digest"));
                }
                file
            }
        };
        let total_bytes = file.metadata()?.len();
        let mut head = Vec::new();
        file.seek(SeekFrom::Start(0))?;
        (&mut file)
            .take(cookie_agent_runtime_api::media::MEDIA_SNIFF_BYTES as u64)
            .read_to_end(&mut head)?;
        let mut data = Vec::new();
        if offset < total_bytes {
            file.seek(SeekFrom::Start(offset))?;
            (&mut file).take(length).read_to_end(&mut data)?;
        }
        self.verified_ranges
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .restore(digest, file, generation);
        Ok(ArtifactRange {
            data,
            total_bytes,
            head,
        })
    }

    /// Creates the private file a client's upload streams into.
    pub(crate) fn create_upload_file(&self, name: &str) -> std::io::Result<File> {
        if !valid_temporary_artifact_name(name) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "invalid upload artifact name",
            ));
        }
        self.directory.create(name)
    }

    pub(crate) fn create_capture_file(&self, name: &str) -> std::io::Result<File> {
        #[cfg(test)]
        self.io_test_hook.run("capture_create", name)?;
        if !valid_temporary_artifact_name(name) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "invalid capture artifact name",
            ));
        }
        self.directory.create(name)
    }

    /// Publish the capture file `name` under `digest`, which its writer
    /// hashed while it streamed the `byte_length` bytes in; the file is not
    /// read again.
    pub(crate) fn commit_capture(
        &self,
        name: &str,
        digest: &str,
        byte_length: u64,
        durable: bool,
    ) -> std::io::Result<cookie_agent_protocol::ArtifactReference> {
        #[cfg(test)]
        self.io_test_hook.run("capture_finalize", name)?;
        self.publish(name, digest, byte_length, durable)?;
        Ok(artifact_reference(digest))
    }

    pub(crate) fn discard_capture(&self, name: &str) {
        if valid_temporary_artifact_name(name) {
            let _ = self.directory.remove(name);
        }
    }

    pub(crate) fn read_verified_attachment(
        &self,
        attachment: &ToolAttachment,
    ) -> std::io::Result<Bytes> {
        use std::io::Read as _;

        if !is_digest_name_common(attachment.sha256.as_str())
            || attachment.reference.uri != format!("artifact://sha256/{}", attachment.sha256)
        {
            return Err(invalid("attachment reference and digest do not match"));
        }
        let generation = {
            let mut cache = self
                .verified_attachment_bytes
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if let Some(bytes) = cache.get(attachment.sha256.as_str()) {
                if bytes.len() as u64 != attachment.byte_length {
                    return Err(invalid("attachment artifact digest or length is corrupt"));
                }
                return Ok(bytes);
            }
            cache.generation
        };
        let mut file = self
            .directory
            .open(attachment.sha256.as_str())?
            .ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    "attachment artifact is missing",
                )
            })?;
        let capacity = usize::try_from(attachment.byte_length)
            .map_err(|_| invalid("attachment length does not fit in memory"))?;
        let mut bytes = Vec::with_capacity(capacity);
        // One byte past the recorded length is enough to see a longer blob.
        (&mut file)
            .take(attachment.byte_length.saturating_add(1))
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 != attachment.byte_length
            || sha256_hex(&bytes) != attachment.sha256.as_str()
        {
            return Err(invalid("attachment artifact digest or length is corrupt"));
        }
        let bytes = Bytes::from(bytes);
        let mut cache = self
            .verified_attachment_bytes
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if cache.generation == generation {
            cache.insert(attachment.sha256.to_string(), bytes.clone());
        }
        Ok(bytes)
    }
}

/// What [`ArtifactStore::read_range`] read.
#[derive(Debug)]
pub(crate) struct ArtifactRange {
    pub(crate) data: Vec<u8>,
    pub(crate) total_bytes: u64,
    pub(crate) head: Vec<u8>,
}

fn is_dir(path: &std::path::Path) -> std::io::Result<bool> {
    match std::fs::metadata(path) {
        Ok(metadata) => Ok(metadata.is_dir()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn artifact_reference(digest: &str) -> cookie_agent_protocol::ArtifactReference {
    cookie_agent_protocol::ArtifactReference {
        uri: format!("artifact://sha256/{digest}"),
    }
}

fn valid_temporary_artifact_name(name: &str) -> bool {
    if let Some(id) = name
        .strip_prefix(".upload-")
        .and_then(|value| value.strip_suffix(".tmp"))
    {
        return uuid::Uuid::parse_str(id).is_ok();
    }
    if let Some(value) = name
        .strip_prefix(".capture-")
        .and_then(|value| value.strip_suffix(".tmp"))
    {
        let Some((id, stream)) = value.rsplit_once('-') else {
            return false;
        };
        return cookie_agent_protocol::validate_tool_stream_name(stream).is_ok()
            && uuid::Uuid::parse_str(id).is_ok();
    }
    let Some(value) = name
        .strip_prefix('.')
        .and_then(|value| value.strip_suffix(".tmp"))
    else {
        return false;
    };
    let Some((digest, id)) = value.split_once('.') else {
        return false;
    };
    is_digest_name_common(digest) && uuid::Uuid::parse_str(id).is_ok()
}

fn sha256_hex(content: &[u8]) -> String {
    format!("{:x}", Sha256::digest(content))
}

fn invalid(message: &'static str) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, message)
}

#[cfg(test)]
mod store_tests {
    use super::{ArtifactPage, ArtifactStore};

    #[cfg(unix)]
    #[test]
    fn artifact_store_uses_preexisting_symlinked_directory() {
        use std::os::unix::fs::symlink;

        let directory = tempfile::tempdir().expect("temporary artifact root");
        let actual = directory.path().join("actual");
        std::fs::create_dir(&actual).expect("actual artifact directory");
        let linked = directory.path().join("linked");
        symlink(&actual, &linked).expect("artifact directory symlink");
        let store = ArtifactStore::open(linked).expect("symlinked artifact store");
        let (_, digest) = store
            .retain(b"existing-path-policy")
            .expect("retain artifact");
        assert!(actual.join(digest).is_file());
    }

    #[test]
    fn uses_preexisting_artifact_directory() {
        let temporary = tempfile::tempdir().expect("temporary root");
        let artifacts = temporary.path().join("artifacts");
        std::fs::create_dir(&artifacts).expect("ordinary artifact directory");
        ArtifactStore::open(artifacts).expect("existing artifact directory");
    }

    #[test]
    fn paged_reads_verify_lazily_and_report_missing_or_corrupt_blobs() {
        let directory = tempfile::tempdir().expect("temporary artifact root");
        let artifacts = directory.path().join("artifacts");
        let store = ArtifactStore::open(artifacts.clone()).expect("open artifact store");
        let (_, digest) = store
            .retain(b"zero\none\ntwo\nthree")
            .expect("retain artifact");
        assert_eq!(
            store.read_paged(&digest, 1, 2).expect("paged read"),
            ArtifactPage {
                content: "one\ntwo\n".into(),
                next_offset_lines: Some(3),
            }
        );
        assert_eq!(
            store.read_paged(&digest, 3, 2).expect("last page"),
            ArtifactPage {
                content: "three".into(),
                next_offset_lines: None,
            }
        );
        assert!(store.read_paged(&"a".repeat(64), 0, 1).is_err());

        std::fs::write(artifacts.join(&digest), b"corrupt").expect("corrupt cached artifact");
        assert_eq!(
            store.read_paged(&digest, 0, 1).unwrap_err().kind(),
            std::io::ErrorKind::InvalidData
        );

        drop(store);
        let reopened = ArtifactStore::open(artifacts).expect("corruption is lazy");
        assert_eq!(
            reopened.read_paged(&digest, 0, 1).unwrap_err().kind(),
            std::io::ErrorKind::InvalidData
        );
    }

    #[test]
    fn a_verified_handle_is_not_hashed_again_until_its_file_changes() {
        let directory = tempfile::tempdir().expect("temporary artifact root");
        let artifacts = directory.path().join("artifacts");
        let store = ArtifactStore::open(artifacts.clone()).expect("open artifact store");
        let (_, digest) = store.retain(b"one\ntwo\n").expect("retain artifact");
        let verifies = |store: &ArtifactStore| {
            store
                .read_verified_inner(&digest, true, |_, verified| Ok(verified.is_none()))
                .expect("read")
        };
        store.read_paged(&digest, 0, 1).expect("the first read");
        assert!(
            verifies(&store),
            "written just now, so its stamp is not trusted"
        );

        std::thread::sleep(super::STAMP_SETTLED * 2);
        store
            .read_paged(&digest, 0, 1)
            .expect("a read once settled");
        assert!(!verifies(&store), "kept, settled, and unchanged");

        // Written into, it is verified again; the content then does not match.
        std::fs::write(artifacts.join(&digest), b"one\ntwX\n").expect("write into it");
        assert_eq!(
            store.read_paged(&digest, 0, 1).unwrap_err().kind(),
            std::io::ErrorKind::InvalidData
        );
    }

    #[cfg(unix)]
    #[test]
    fn cached_handle_pins_same_length_replacement_with_preserved_mtime() {
        let directory = tempfile::tempdir().expect("temporary artifact root");
        let artifacts = directory.path().join("artifacts");
        let store = ArtifactStore::open(artifacts.clone()).expect("open artifact store");
        let original = b"verified\ncontent\n";
        let (_, digest) = store.retain(original).expect("retain artifact");
        let path = artifacts.join(&digest);
        let modified = std::fs::metadata(&path)
            .and_then(|metadata| metadata.modified())
            .expect("artifact mtime");
        assert_eq!(
            store
                .read_paged(&digest, 0, 2)
                .expect("verify artifact")
                .content,
            String::from_utf8_lossy(original)
        );

        let replacement = artifacts.join("replacement");
        std::fs::write(&replacement, vec![b'x'; original.len()]).expect("stage replacement");
        std::fs::OpenOptions::new()
            .write(true)
            .open(&replacement)
            .expect("open replacement")
            .set_times(std::fs::FileTimes::new().set_modified(modified))
            .expect("preserve replacement mtime");
        std::fs::rename(&replacement, &path).expect("replace artifact path");

        assert_eq!(
            store
                .read_paged(&digest, 0, 2)
                .expect("read pinned artifact")
                .content,
            String::from_utf8_lossy(original)
        );
    }

    #[cfg(windows)]
    #[test]
    fn cached_handle_pins_same_length_replacement_with_preserved_mtime() {
        let temporary = tempfile::tempdir().expect("temporary root");
        let artifacts = temporary.path().join("artifacts");
        let store = ArtifactStore::open(artifacts.clone()).expect("artifact store");
        let original = b"verified\ncontent\n";
        let (_, digest) = store.retain(original).expect("retain artifact");
        let path = artifacts.join(&digest);
        let modified = std::fs::metadata(&path)
            .and_then(|metadata| metadata.modified())
            .expect("artifact mtime");
        assert_eq!(
            store
                .read_paged(&digest, 0, 2)
                .expect("verify artifact")
                .content,
            String::from_utf8_lossy(original)
        );

        let replacement = artifacts.join("replacement");
        std::fs::write(&replacement, vec![b'x'; original.len()]).expect("stage replacement");
        std::fs::OpenOptions::new()
            .write(true)
            .open(&replacement)
            .expect("open replacement")
            .set_times(std::fs::FileTimes::new().set_modified(modified))
            .expect("preserve replacement mtime");
        // MoveFileExW cannot replace an open destination, even with delete
        // sharing. Rename the pinned source aside, then occupy its vacant path.
        // This simulates path substitution without requiring POSIX replacement.
        cookie_agent_models::secure_store::replace_windows_path(
            &path,
            &artifacts.join("displaced"),
        )
        .expect("move pinned artifact aside");
        cookie_agent_models::secure_store::replace_windows_path(&replacement, &path)
            .expect("replace cached artifact path");
        assert_eq!(
            std::fs::read(&path).expect("read substituted path"),
            vec![b'x'; original.len()]
        );
        assert_eq!(
            std::fs::metadata(&path)
                .and_then(|metadata| metadata.modified())
                .expect("substituted path mtime"),
            modified
        );

        assert_eq!(
            store
                .read_paged(&digest, 0, 2)
                .expect("read pinned artifact")
                .content,
            String::from_utf8_lossy(original)
        );
        drop(store);
        let reopened = ArtifactStore::open(artifacts).expect("reopen replaced artifact");
        assert_eq!(
            reopened.read_paged(&digest, 0, 2).unwrap_err().kind(),
            std::io::ErrorKind::InvalidData
        );
    }
}

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, Weak},
};

use cookie_agent_protocol::{ArtifactReference, SessionId, ToolAttachment};

/// Keyed placement decision: which root tree directory owns a session's writes.
type TreeResolver = Arc<dyn Fn(SessionId) -> Option<SessionId> + Send + Sync>;

/// A tree's artifacts: its `blobs/` folder, which also holds the large
/// values of its session logs (history format 2).
pub(crate) const ARTIFACTS_DIR: &str = crate::events::blobs::BLOBS_DIR;
/// The folder beside a tree's blobs that keeps their thumbnails.
pub(crate) const ARTIFACT_THUMBNAILS_DIR: &str = "thumbnails";
/// The folder beside a tree's blobs that keeps the copies of their images
/// a model is sent (`docs/site/specs/image-limits.md`).
pub(crate) const ARTIFACT_MODEL_IMAGES_DIR: &str = "model-images";

/// Writes `content` to `path` in `folder`, through a temporary file there
/// named after `digest`, so a reader sees all of it or none.
fn write_atomic_beside(
    folder: &std::path::Path,
    digest: &str,
    path: &std::path::Path,
    content: &[u8],
) -> std::io::Result<()> {
    use std::io::Write as _;
    std::fs::create_dir_all(folder)?;
    let temporary = folder.join(format!(".{digest}.{}.tmp", uuid::Uuid::now_v7()));
    let written = (|| {
        std::fs::File::create(&temporary)?.write_all(content)?;
        std::fs::rename(&temporary, path)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    written
}

/// Weak slots keep inactive trees (including ones only visited by the
/// janitor) cold. Bounded pruning avoids a global walk on first use of a
/// tree's gate.
#[derive(Default)]
struct TreeGateRegistry<T> {
    entries: std::collections::BTreeMap<SessionId, Weak<T>>,
    scan_after: Option<SessionId>,
}

type TreeGates<T> = Mutex<TreeGateRegistry<T>>;

fn tree_gate<T: Default>(gates: &TreeGates<T>, tree: SessionId) -> Arc<T> {
    use std::ops::Bound::{Excluded, Unbounded};

    const PRUNE_PAGE: usize = 16;
    let mut gates = gates.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(gate) = gates.entries.get(&tree).and_then(Weak::upgrade) {
        return gate;
    }
    let after = gates.scan_after.map_or(Unbounded, Excluded);
    let page = gates
        .entries
        .range((after, Unbounded))
        .take(PRUNE_PAGE)
        .map(|(&id, gate)| (id, gate.strong_count() == 0))
        .collect::<Vec<_>>();
    gates.scan_after = page
        .last()
        .filter(|_| page.len() == PRUNE_PAGE)
        .map(|(id, _)| *id);
    for (id, expired) in page {
        if expired {
            gates.entries.remove(&id);
        }
    }
    let gate = Arc::new(T::default());
    gates.entries.insert(tree, Arc::downgrade(&gate));
    gate
}

/// Content-addressed artifacts, each belonging to exactly one root tree
/// (tree-local sessions, D).
///
/// A router keeps each tree's artifacts in its own `blobs/` directory. A
/// fork links the blobs its staged owners reference, and only the durable
/// index decides which candidates a tree can collect. A flat router — a
/// standalone tool context with no sessions around it — keeps everything in
/// the one directory it was opened on.
pub(crate) struct ArtifactRouter {
    /// Set for a flat router: the one store every session uses.
    flat: Option<Arc<ArtifactStore>>,
    #[cfg(test)]
    flat_directory: Option<PathBuf>,
    /// The session store, whose month folders hold the per-root tree
    /// directories.
    sessions_dir: PathBuf,
    store: Option<Arc<crate::session::SessionStore>>,
    /// A publication holds its tree's read gate until the durable handoff.
    /// Collection never waits on a busy tree and does not block other trees.
    publication: TreeGates<tokio::sync::RwLock<()>>,
    /// Explicit tree deletion is allowed to cancel background work rather
    /// than waiting for its handoff. This short guard prevents a concurrent
    /// publisher from recreating the directory after that deletion.
    namespaces: TreeGates<Mutex<()>>,
    #[cfg(test)]
    io_test_hook: Arc<ArtifactIoTestHook>,
    roots: Mutex<HashMap<SessionId, Arc<ArtifactStore>>>,
    /// Maps a session to the root whose directory holds its artifacts (§5.1).
    /// The engine installs this once the store exists; a session no resolver
    /// places is treated as its own tree.
    tree_resolver: Mutex<Option<TreeResolver>>,
}

#[async_trait::async_trait]
impl cookie_agent_runtime_api::ToolArtifacts for ArtifactRouter {
    fn retain(
        &self,
        session: SessionId,
        content: &[u8],
    ) -> Result<(ArtifactReference, String), crate::ToolError> {
        Self::retain(self, session, content)
            .map_err(|error| crate::ToolError::execution(error.to_string()))
    }

    async fn read_page(
        self: Arc<Self>,
        session: SessionId,
        target: cookie_agent_protocol::ArtifactReadTarget,
        request: LineRequest,
    ) -> Result<cookie_agent_runtime_api::ArtifactReadPage, crate::ToolError> {
        super::read_artifact_async(self, session, target, request).await
    }

    async fn resolve_artifact(
        self: Arc<Self>,
        session: SessionId,
        artifact: String,
    ) -> Result<String, crate::ToolError> {
        reads::resolve_artifact_async(self, session, artifact).await
    }

    async fn artifact_head(
        self: Arc<Self>,
        session: SessionId,
        digest: String,
    ) -> Result<Option<cookie_agent_runtime_api::ArtifactHead>, crate::ToolError> {
        super::blocking_io::run(move || {
            let store = self.read_store(session)?.ok_or_else(|| {
                std::io::Error::new(std::io::ErrorKind::NotFound, "artifact missing")
            })?;
            let range = store.read_range(&digest, 0, 0)?;
            Ok(Some(cookie_agent_runtime_api::ArtifactHead {
                head: range.head,
                total_bytes: range.total_bytes,
            }))
        })
        .await?
        .map_err(reads::read_error)
    }

    async fn read_attachment(
        self: Arc<Self>,
        session: SessionId,
        attachment: ToolAttachment,
    ) -> Result<Vec<u8>, crate::ToolError> {
        super::blocking_io::run(move || self.read_verified_attachment(session, &attachment))
            .await?
            .map(|bytes| bytes.to_vec())
            .map_err(reads::read_error)
    }
}

impl std::fmt::Debug for ArtifactRouter {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ArtifactRouter")
            .field("flat", &self.flat.is_some())
            .field("sessions_dir", &self.sessions_dir)
            .finish_non_exhaustive()
    }
}

impl ArtifactRouter {
    /// Store router: each root session directory under `sessions_dir` keeps
    /// its tree's artifacts in its own `artifacts/`.
    #[cfg(test)]
    pub(crate) fn open(sessions_dir: PathBuf) -> std::io::Result<Arc<Self>> {
        Ok(Self::with_layout(None, sessions_dir, None))
    }

    /// Router for an open store, which partitions artifacts by tree (§5.1).
    pub(crate) fn for_store(store: Arc<crate::session::SessionStore>) -> Arc<Self> {
        Self::with_layout(None, store.sessions_dir_path().to_path_buf(), Some(store))
    }

    /// Flat router: every session reads and writes the one store at `directory`.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn open_flat(directory: PathBuf) -> std::io::Result<Arc<Self>> {
        let store = ArtifactStore::open(directory.clone())?;
        let sessions_dir = directory
            .parent()
            .map_or_else(|| PathBuf::from("."), PathBuf::from)
            .join(crate::session::SESSIONS_ROOT_DIR);
        #[cfg_attr(not(test), allow(unused_mut))]
        let mut router = Self::with_layout(Some(store), sessions_dir, None);
        #[cfg(test)]
        {
            let inner = Arc::get_mut(&mut router).expect("a new router is unshared");
            inner.flat_directory = Some(directory);
            if let Some(flat) = &inner.flat {
                flat.io_test_hook.attach_parent(&inner.io_test_hook);
            }
        }
        Ok(router)
    }

    fn with_layout(
        flat: Option<Arc<ArtifactStore>>,
        sessions_dir: PathBuf,
        store: Option<Arc<crate::session::SessionStore>>,
    ) -> Arc<Self> {
        Arc::new(Self {
            flat,
            #[cfg(test)]
            flat_directory: None,
            sessions_dir,
            store,
            publication: Mutex::default(),
            namespaces: Mutex::default(),
            #[cfg(test)]
            io_test_hook: Arc::new(ArtifactIoTestHook::default()),
            roots: Mutex::new(HashMap::new()),
            tree_resolver: Mutex::new(None),
        })
    }

    /// The tree a session's artifacts belong to.
    pub(crate) fn tree_for(&self, session: SessionId) -> SessionId {
        self.tree_of(session).unwrap_or(session)
    }

    /// The store of a resolved root, created on first write.
    fn write_store(&self, tree: SessionId) -> std::io::Result<Arc<ArtifactStore>> {
        match &self.flat {
            Some(flat) => Ok(Arc::clone(flat)),
            None => self.tree_store(tree),
        }
    }

    /// The store a session reads from, or `None` when its tree has never
    /// stored anything. A read never creates a tree directory, so it cannot
    /// race an unpublished root's publication.
    pub(crate) fn read_store(
        &self,
        session: SessionId,
    ) -> std::io::Result<Option<Arc<ArtifactStore>>> {
        if let Some(flat) = &self.flat {
            return Ok(Some(Arc::clone(flat)));
        }
        let tree = self.tree_for(session);
        if let Some(store) = self.cached_tree_store(tree) {
            return Ok(Some(store));
        }
        let tree_dir = self.tree_dir(tree);
        if is_dir(&tree_dir.join(ARTIFACTS_DIR))? {
            return self.tree_store(tree).map(Some);
        }
        // A tree no conversion reached yet (another process holds it) keeps
        // its artifacts where trees did before history format 2. Its store
        // is not cached: the conversion that takes the tree moves them.
        let legacy = tree_dir.join(crate::events::blobs::LEGACY_ARTIFACTS_DIR);
        if is_dir(&legacy)? {
            return self.new_store(legacy).map(Some);
        }
        Ok(None)
    }

    /// Where a session's blob with this digest is stored (placement visibility
    /// for tests and diagnostics).
    #[cfg(test)]
    pub(crate) fn blob_path(&self, session: SessionId, digest: &str) -> PathBuf {
        match &self.flat_directory {
            Some(directory) => directory.join(digest),
            None => self
                .tree_dir(self.tree_for(session))
                .join(ARTIFACTS_DIR)
                .join(digest),
        }
    }

    pub(crate) fn retain(
        &self,
        session: SessionId,
        content: &[u8],
    ) -> std::io::Result<(ArtifactReference, String)> {
        let tree = self.tree_for(session);
        let digest = sha256_hex(content);
        self.publish_candidate(tree, &digest, |store, durable| {
            store.retain_digest(content, &digest, durable)
        })?;
        Ok((artifact_reference(&digest), digest))
    }

    pub(crate) fn create_capture_file(
        &self,
        session: SessionId,
        name: &str,
    ) -> std::io::Result<File> {
        let tree = self.tree_for(session);
        let namespace = self.namespace(tree);
        let _namespace = namespace.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(store) = &self.store
            && !store.session_exists(session)
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "session missing",
            ));
        }
        self.write_store(tree)?.create_capture_file(name)
    }

    /// Opens the capture file `name` for reading, while its writer still
    /// appends to it.
    pub(crate) fn open_capture_file(
        &self,
        session: SessionId,
        name: &str,
    ) -> std::io::Result<File> {
        if let Some(store) = self.read_store(session)?
            && let Some(file) = store.open_existing(name)?
        {
            return Ok(file);
        }
        Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "capture file missing",
        ))
    }

    pub(crate) fn commit_capture(
        &self,
        session: SessionId,
        name: &str,
        digest: &str,
        byte_length: u64,
    ) -> std::io::Result<ArtifactReference> {
        self.publish_candidate(self.tree_for(session), digest, |store, durable| {
            store.commit_capture(name, digest, byte_length, durable)
        })
    }

    pub(crate) fn discard_capture(&self, session: SessionId, name: &str) {
        let store = match &self.flat {
            Some(flat) => Arc::clone(flat),
            None => match self.cached_tree_store(self.tree_for(session)) {
                Some(store) => store,
                None => return,
            },
        };
        store.discard_capture(name);
    }

    /// A handle that reads as `session`, for code that walks one session's
    /// history without carrying its ID along; `None` reads nothing.
    pub(crate) fn for_session(&self, session: Option<SessionId>) -> SessionArtifacts<'_> {
        SessionArtifacts {
            router: self,
            session,
        }
    }

    /// Opens a blob of the reading session's own tree; content stored in any
    /// other tree is never found (tree-local D1).
    #[cfg(test)]
    pub(crate) fn open_existing(
        &self,
        session: SessionId,
        digest: &str,
    ) -> std::io::Result<Option<std::fs::File>> {
        match self.read_store(session)? {
            Some(store) => store.open_existing(digest),
            None => Ok(None),
        }
    }

    pub(crate) fn read_paged(
        &self,
        session: SessionId,
        digest: &str,
        offset_lines: u64,
        limit_lines: u64,
    ) -> std::io::Result<ArtifactPage> {
        match self.read_store(session)? {
            Some(store) => store.read_paged(digest, offset_lines, limit_lines),
            None => Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "artifact missing",
            )),
        }
    }

    /// The page `window` of blob `digest` in `session`'s tree, numbered as
    /// `read` numbers a file's lines.
    pub(crate) fn read_numbered(
        &self,
        session: SessionId,
        digest: &str,
        window: LineWindow,
        budget: usize,
    ) -> std::io::Result<NumberedPage> {
        match self.read_store(session)? {
            Some(store) => store.read_numbered(digest, window, budget),
            None => Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "artifact missing",
            )),
        }
    }

    /// The lines of blob `digest` of `session`'s tree.
    pub(crate) fn count_lines(&self, session: SessionId, digest: &str) -> std::io::Result<usize> {
        match self.read_store(session)? {
            Some(store) => store.count_lines(digest),
            None => Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "artifact missing",
            )),
        }
    }

    pub(crate) fn read_verified_attachment(
        &self,
        session: SessionId,
        attachment: &ToolAttachment,
    ) -> std::io::Result<Bytes> {
        match self.read_store(session)? {
            Some(store) => store.read_verified_attachment(attachment),
            None => Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "artifact missing",
            )),
        }
    }

    /// Hard-links the staged owners' blobs into a fork before it is published.
    /// `digests` already includes transitive owner edges; no history or
    /// manifest walk is needed here.
    pub(crate) fn link_into(
        &self,
        source: SessionId,
        directory: &Path,
        digests: &BTreeSet<String>,
    ) -> std::io::Result<()> {
        if self.flat.is_some() || digests.is_empty() {
            return Ok(());
        }
        let Some(from) = self.read_store(source)? else {
            return Ok(());
        };
        let into = ArtifactStore::open(directory.to_path_buf())?;
        for digest in digests {
            from.link_to(&into, digest)?;
        }
        into.directory.sync(directory)
    }

    /// Teach the router which root tree a session belongs to; a session the
    /// resolver does not place (`None`) is treated as its own tree.
    pub(crate) fn install_tree_resolver(&self, resolver: TreeResolver) {
        *self
            .tree_resolver
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(resolver);
    }

    fn tree_of(&self, session: SessionId) -> Option<SessionId> {
        self.tree_resolver
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
            .and_then(|resolve| resolve(session))
    }

    /// Gate for publication and collection of this tree's blobs.
    pub(crate) fn publication(&self, tree: SessionId) -> Arc<tokio::sync::RwLock<()>> {
        tree_gate(&self.publication, tree)
    }

    pub(crate) fn namespace(&self, tree: SessionId) -> Arc<Mutex<()>> {
        tree_gate(&self.namespaces, tree)
    }

    pub(crate) async fn hold(&self, session: SessionId) -> tokio::sync::OwnedRwLockReadGuard<()> {
        self.publication(self.tree_for(session)).read_owned().await
    }

    fn try_publication(
        &self,
        tree: SessionId,
    ) -> std::io::Result<tokio::sync::OwnedRwLockReadGuard<()>> {
        self.publication(tree).try_read_owned().map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::WouldBlock,
                "artifact collection in progress",
            )
        })
    }

    /// The short namespace lock prevents root deletion from intervening
    /// between candidate creation and publication. A buffered root first
    /// becomes a published, exclusively owned tree: no daemon may publish an
    /// artifact into another daemon's private pending scaffold.
    fn publish_candidate<T>(
        &self,
        tree: SessionId,
        digest: &str,
        publish: impl FnOnce(&ArtifactStore, bool) -> std::io::Result<T>,
    ) -> std::io::Result<T> {
        let _publishing = self.try_publication(tree)?;
        let namespace = self.namespace(tree);
        let mut namespace_guard = namespace.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(store) = &self.store {
            let mut queued = store.queue_artifact_candidate(tree, digest);
            if matches!(queued, Err(crate::session::SessionError::TreeBusy(_)))
                && store.holds_tree(tree)
            {
                // Publishing a buffered session can first complete a lazy
                // tree load. Don't hold the namespace through those hooks.
                drop(namespace_guard);
                store
                    .persist_buffered_session(tree)
                    .map_err(std::io::Error::other)?;
                namespace_guard = namespace.lock().unwrap_or_else(|p| p.into_inner());
                queued = store.queue_artifact_candidate(tree, digest);
            }
            queued.map_err(std::io::Error::other)?;
        }
        let blobs = self.write_store(tree)?;
        let result = publish(&blobs, self.store.is_some());
        drop(namespace_guard);
        result
    }

    #[cfg(test)]
    pub(crate) fn io_test_hook(&self) -> &ArtifactIoTestHook {
        &self.io_test_hook
    }

    fn new_store(&self, directory: PathBuf) -> std::io::Result<Arc<ArtifactStore>> {
        let store = ArtifactStore::open(directory)?;
        #[cfg(test)]
        store.io_test_hook.attach_parent(&self.io_test_hook);
        Ok(store)
    }

    fn tree_dir(&self, tree: SessionId) -> PathBuf {
        crate::session::root_dir_in(&self.sessions_dir, tree)
    }

    /// The store for one root tree, created on first write.
    pub(crate) fn tree_store(&self, tree: SessionId) -> std::io::Result<Arc<ArtifactStore>> {
        // Initialization creates directories and scans scratch files. Keep it
        // inside the cache lock so concurrent first writers cannot race it.
        let mut roots = self
            .roots
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(store) = roots.get(&tree) {
            return Ok(Arc::clone(store));
        }
        let directory = self.tree_dir(tree).join(ARTIFACTS_DIR);
        let new_directory = self.store.is_some() && !is_dir(&directory)?;
        let store = self.new_store(directory)?;
        if new_directory {
            crate::events::fsync_directory(&self.tree_dir(tree)).map_err(std::io::Error::other)?;
        }
        roots.insert(tree, Arc::clone(&store));
        Ok(store)
    }

    /// Drops the store handle of a tree that is being deleted, closing the
    /// files it keeps open.
    pub(crate) fn forget_tree(&self, tree: SessionId) {
        self.roots
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&tree);
    }

    pub(super) fn cached_tree_store(&self, tree: SessionId) -> Option<Arc<ArtifactStore>> {
        self.roots
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&tree)
            .map(Arc::clone)
    }
}

/// The folder manifest stored as `digest`, or `None` when that blob is a
/// file (`docs/site/specs/folder-artifacts.md` section 3). A blob that
/// starts as a manifest does but does not read as one is `InvalidData`.
pub(crate) fn read_folder_manifest(
    store: &ArtifactStore,
    digest: &str,
) -> std::io::Result<Option<cookie_agent_protocol::FolderManifest>> {
    use std::io::Read as _;
    let Some(mut file) = store.open_existing(digest)? else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "artifact missing",
        ));
    };
    let mut head = Vec::with_capacity(cookie_agent_protocol::FOLDER_MANIFEST_PREFIX.len());
    (&mut file)
        .take(cookie_agent_protocol::FOLDER_MANIFEST_PREFIX.len() as u64)
        .read_to_end(&mut head)?;
    if head != cookie_agent_protocol::FOLDER_MANIFEST_PREFIX {
        return Ok(None);
    }
    let Some(bytes) = read_small_artifact(store, digest)? else {
        return Err(invalid("a folder manifest too large to read"));
    };
    cookie_agent_protocol::FolderManifest::parse(&bytes)
        .map(Some)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error.to_string()))
}

/// A blob small enough to be a manifest that names other artifacts, or `None`.
fn read_small_artifact(store: &ArtifactStore, digest: &str) -> std::io::Result<Option<Vec<u8>>> {
    use std::io::Read as _;
    let Some(mut file) = store.open_existing(digest)? else {
        return Ok(None);
    };
    if file.metadata()?.len() > MAX_TRANSITIVE_ARTIFACT_BYTES {
        return Ok(None);
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(Some(bytes))
}

/// An [`ArtifactRouter`] bound to the session whose artifacts are read, so a
/// history walk resolves attachments in that session's tree only.
#[derive(Clone, Copy)]
pub(crate) struct SessionArtifacts<'a> {
    router: &'a ArtifactRouter,
    session: Option<SessionId>,
}

impl SessionArtifacts<'_> {
    /// The copy of `attachment`'s image (`bytes`) a model is sent, when it
    /// needs one ([`ArtifactStore::model_image`]).
    pub(crate) fn model_image(
        &self,
        attachment: &ToolAttachment,
        bytes: &[u8],
    ) -> Option<(Bytes, &'static str)> {
        let store = self.router.read_store(self.session?).ok()??;
        store.model_image(
            attachment.sha256.as_str(),
            bytes,
            attachment.mime_type.as_str(),
        )
    }

    pub(crate) fn read_verified_attachment(
        &self,
        attachment: &ToolAttachment,
    ) -> std::io::Result<Bytes> {
        match self.session {
            Some(session) => self.router.read_verified_attachment(session, attachment),
            None => Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "artifact missing",
            )),
        }
    }
}

#[cfg(test)]
mod verified_read_cache_tests {
    use std::io::Write as _;

    use super::{ArtifactStore, VERIFIED_FILE_CACHE_CAPACITY};

    #[test]
    fn a_large_image_is_sent_as_the_copy_kept_beside_the_blobs() {
        let root = tempfile::tempdir().expect("temporary root");
        let store = ArtifactStore::open(root.path().join("artifacts")).expect("artifact store");
        let png = |width: u32| {
            let mut bytes = Vec::new();
            image::RgbImage::new(width, 10)
                .write_to(
                    &mut std::io::Cursor::new(&mut bytes),
                    image::ImageFormat::Png,
                )
                .expect("encode");
            bytes
        };
        let edge = crate::model_image::MAX_EDGE;
        let wide = png(edge + 100);
        let (_, digest) = store.retain(&wide).expect("retain");
        let (copy, media_type) = store
            .model_image(&digest, &wide, "image/png")
            .expect("a copy");
        assert_eq!(media_type, "image/png");
        let kept = root
            .path()
            .join(super::ARTIFACT_MODEL_IMAGES_DIR)
            .join(format!("{digest}-{edge}.png"));
        assert_eq!(std::fs::read(&kept).expect("kept copy"), copy);
        // Later requests send the kept copy, as it is on disk.
        std::fs::write(&kept, b"kept").expect("rewrite");
        assert_eq!(
            store
                .model_image(&digest, &wide, "image/png")
                .expect("a copy")
                .0,
            &b"kept"[..]
        );
        // An image within the limits is sent as it is.
        let narrow = png(edge);
        let (_, digest) = store.retain(&narrow).expect("retain");
        assert_eq!(store.model_image(&digest, &narrow, "image/png"), None);
    }

    #[test]
    fn same_length_in_place_rewrite_with_preserved_mtime_is_never_served() {
        let root = tempfile::tempdir().expect("temporary root");
        let artifacts = root.path().join("artifacts");
        let store = ArtifactStore::open(artifacts.clone()).expect("artifact store");
        let original = b"verified\ncontent\n";
        let (_, digest) = store.retain(original).expect("retain artifact");
        let path = artifacts.join(&digest);
        let modified = std::fs::metadata(&path)
            .and_then(|metadata| metadata.modified())
            .expect("artifact mtime");
        store.read_paged(&digest, 0, 2).expect("verify artifact");

        std::fs::write(&path, vec![b'x'; original.len()]).expect("rewrite artifact");
        std::fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .expect("open rewritten artifact")
            .set_times(std::fs::FileTimes::new().set_modified(modified))
            .expect("restore artifact mtime");

        assert_eq!(
            store.read_paged(&digest, 0, 2).unwrap_err().kind(),
            std::io::ErrorKind::InvalidData
        );
    }

    #[test]
    fn mutation_during_paged_read_is_never_served() {
        let root = tempfile::tempdir().expect("temporary root");
        let artifacts = root.path().join("artifacts");
        let store = ArtifactStore::open(artifacts.clone()).expect("artifact store");
        // Larger than a read takes at once, so the write lands between reads.
        let original = format!("first\n{}\n", "a".repeat(2 * super::READ_BUFFER_BYTES));
        let (_, digest) = store.retain(original.as_bytes()).expect("retain artifact");
        let path = artifacts.join(&digest);
        store.read_paged(&digest, 0, 1).expect("verify artifact");

        let replacement = vec![b'x'; original.len()];
        let error = store
            .read_paged_with_hook(&digest, 0, 2, || {
                let mut writer = std::fs::OpenOptions::new()
                    .write(true)
                    .truncate(true)
                    .open(&path)?;
                writer.write_all(&replacement)
            })
            .unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
    }

    #[test]
    fn mutation_during_a_read_of_a_settled_handle_is_never_served() {
        let root = tempfile::tempdir().expect("temporary root");
        let artifacts = root.path().join("artifacts");
        let store = ArtifactStore::open(artifacts.clone()).expect("artifact store");
        // Larger than a read takes at once, so the write lands between reads.
        let original = format!("first\n{}\n", "a".repeat(2 * super::READ_BUFFER_BYTES));
        let (_, digest) = store.retain(original.as_bytes()).expect("retain artifact");
        let path = artifacts.join(&digest);
        std::thread::sleep(super::STAMP_SETTLED * 2);
        store.read_paged(&digest, 0, 1).expect("verify artifact");

        let replacement = vec![b'x'; original.len()];
        let error = store
            .read_paged_with_hook(&digest, 0, 2, || {
                let mut writer = std::fs::OpenOptions::new()
                    .write(true)
                    .truncate(true)
                    .open(&path)?;
                writer.write_all(&replacement)
            })
            .unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
    }

    #[test]
    fn lru_eviction_closes_handle_and_reopens_digest_path() {
        let root = tempfile::tempdir().expect("temporary root");
        let artifacts = root.path().join("artifacts");
        let store = ArtifactStore::open(artifacts.clone()).expect("artifact store");
        let mut digests = Vec::new();
        for index in 0..=VERIFIED_FILE_CACHE_CAPACITY {
            let (_, digest) = store
                .retain(format!("artifact {index}\n").as_bytes())
                .expect("retain artifact");
            digests.push(digest);
        }
        for digest in &digests {
            store.read_paged(digest, 0, 1).expect("cache artifact");
        }

        std::fs::remove_file(artifacts.join(&digests[0])).expect("remove evicted artifact");
        assert_eq!(
            store.read_paged(&digests[0], 0, 1).unwrap_err().kind(),
            std::io::ErrorKind::NotFound
        );
    }
}

#[cfg(test)]
mod router_tests;

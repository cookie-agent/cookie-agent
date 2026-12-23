//! Durable event owners. This module does not unlink artifacts.
//!
//! A published member contains both its log and its owner journal. An update
//! syncs the prerequisites (including the old log prefix and any new blobs),
//! writes and syncs a redo intent, mutates and syncs the log, then appends and
//! syncs its owner commit. The intent is replaceable after that commit. On
//! recovery we compare journal heads and redo using only offsets, lengths and
//! bytes in the intent, never records read from the log.
//!
//! A journal that far outgrew what it says is compacted: one rename replaces it
//! with a header of the live owners, less the later mentions of a digest an
//! earlier record names, since a cut only ever removes the latest records. The
//! header's generation is the last commit's ID, which tells the intent still
//! beside it apart from one to redo.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::{self, BufRead, BufReader, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};

use cookie_agent_protocol::SessionId;
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use super::{EventLogError, blobs, fsync_directory};
pub(crate) mod stamp;

const INDEX: &str = ".artifact-owners";
const INTENT: &str = ".artifact-owners.pending";
const FORMAT: u32 = 1;

/// A journal is compacted once it is longer than this and than
/// [`COMPACT_RATIO`] times what it would be compacted.
const COMPACT_ABOVE: u64 = 256 * 1024;
const COMPACT_RATIO: u64 = 4;

type Digests = BTreeSet<String>;
pub(crate) type Snapshot = BTreeMap<u64, Digests>;

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Frame {
    data: String,
    hash: String,
}

impl Frame {
    fn encode(data: &impl Serialize) -> io::Result<Self> {
        let data = serde_json::to_string(data)?;
        let hash = blobs::digest(data.as_bytes());
        Ok(Self { data, hash })
    }

    fn decode<T: DeserializeOwned>(&self) -> io::Result<T> {
        if blobs::digest(self.data.as_bytes()) != self.hash {
            return Err(invalid("artifact owner checksum mismatch"));
        }
        Ok(serde_json::from_str(&self.data)?)
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Initial {
    version: u32,
    generation: SessionId,
    length: u64,
    owners: Snapshot,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Commit {
    previous: String,
    id: SessionId,
    length: u64,
    change: Change,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum Change {
    Add { seq: u64, digests: Digests },
    Cut { through_seq: u64 },
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Intent {
    commit: Commit,
    before: u64,
    /// Exact serialized record, including the newline, for an append.
    record: Option<String>,
}

/// A live entry is identified by (log, seq, introduced). A cut removes the
/// ordered suffix; a later append at a reused seq has a different identity.
#[derive(Debug)]
struct Owner {
    _introduced: SessionId,
    digests: Digests,
}

#[derive(Debug)]
pub(super) struct Journal {
    head: String,
    last: SessionId,
    length: u64,
    owners: BTreeMap<u64, Owner>,
    /// Local proof: these externalized files were synced by a successful
    /// append in this open. A cut may release any of those owners, so it
    /// invalidates the proof. Never infer it from a legacy owner record.
    synced_values: Digests,
    /// Once a durable step can have failed part-way through, a new owned
    /// open has to recover it before the in-memory log can write again.
    uncertain: bool,
}

impl Journal {
    pub(super) fn open(log: &Path) -> Result<Option<Self>, EventLogError> {
        Self::load(log, true).map_err(|source| index_error(log, source))
    }

    pub(super) fn open_without_recovery(log: &Path) -> Result<Option<Self>, EventLogError> {
        Self::load(log, false).map_err(|source| index_error(log, source))
    }

    fn load(log: &Path, recover: bool) -> io::Result<Option<Self>> {
        let index = log.with_file_name(INDEX);
        let mut journal = match regular_file(&index).and_then(|_| File::open(&index)) {
            Ok(file) => BufReader::new(file),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return if log.with_file_name(INTENT).try_exists()? {
                    Err(invalid("artifact owner intent without its journal"))
                } else {
                    Ok(None)
                };
            }
            Err(error) => return Err(error),
        };
        let mut line = Vec::new();
        journal.read_until(b'\n', &mut line)?;
        if !line.ends_with(b"\n") {
            return Err(invalid("incomplete artifact owner header"));
        }
        let initial: Frame = serde_json::from_slice(&line)?;
        let Initial {
            version,
            generation,
            length,
            owners,
        } = initial.decode()?;
        if version != FORMAT
            || owners
                .iter()
                .any(|(seq, digests)| !valid_owner(*seq, digests))
        {
            return Err(invalid("invalid artifact owner header"));
        }
        let mut state = Self {
            head: initial.hash,
            last: generation,
            length,
            owners: initial_owners(generation, owners),
            synced_values: Digests::new(),
            uncertain: false,
        };
        let mut usable = line.len() as u64;
        let torn = loop {
            line.clear();
            if journal.read_until(b'\n', &mut line)? == 0 {
                break false;
            }
            if !line.ends_with(b"\n") {
                break true;
            }
            let frame: Frame = serde_json::from_slice(&line)?;
            state.apply(frame.decode()?, frame.hash)?;
            usable += line.len() as u64;
        };
        drop(journal);
        let pending = log.with_file_name(INTENT);
        let intent = match regular_file(&pending).and_then(|_| fs::read(&pending)) {
            Ok(bytes) => Some(serde_json::from_slice::<Frame>(&bytes)?.decode::<Intent>()?),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(error),
        };
        if intent.is_none() && state.last != generation {
            return Err(invalid("artifact owner commit is missing its intent"));
        }
        // A compacted journal no longer holds the commit its intent is of.
        if let Some(intent) = intent
            .as_ref()
            .filter(|intent| intent.commit.id == state.last && state.last != generation)
            && Frame::encode(&intent.commit)?.hash != state.head
        {
            return Err(invalid("artifact owner intent disagrees with its commit"));
        }
        if let Some(intent) = intent.filter(|intent| intent.commit.id != state.last) {
            state.validate_intent(&intent)?;
            if !recover {
                return Err(invalid("uncommitted artifact owner operation"));
            }
            if torn {
                // Only a pending operation could have written these bytes.
                let index = OpenOptions::new()
                    .write(true)
                    .open(log.with_file_name(INDEX))?;
                index.set_len(usable)?;
                index.sync_all()?;
            }
            intent.redo(log)?;
            state.finish(log, intent.commit)?;
        } else if torn {
            return Err(invalid(
                "torn artifact owner journal without a matching intent",
            ));
        }
        if regular_file(log)?.len() < state.length {
            return Err(invalid(
                "event log is shorter than its committed artifact owners",
            ));
        }
        Ok(Some(state))
    }

    fn digests(self) -> Digests {
        self.owners
            .into_values()
            .flat_map(|owner| owner.digests)
            .collect()
    }

    pub(super) fn covered_length(&self) -> u64 {
        self.length
    }

    pub(super) fn previously_synced_value(&self, digest: &str) -> bool {
        self.synced_values.contains(digest)
    }

    pub(super) fn remember_synced_values(&mut self, values: blobs::Blobs) {
        self.synced_values.extend(values.into_keys());
    }

    pub(super) fn is_uncertain(&self) -> bool {
        self.uncertain
    }

    pub(super) fn check_writable(&self, log: &Path) -> Result<(), EventLogError> {
        if self.uncertain {
            Err(index_error(
                log,
                invalid("artifact owner update needs recovery"),
            ))
        } else {
            Ok(())
        }
    }

    pub(super) fn append(
        &mut self,
        log: &Path,
        before: u64,
        seq: u64,
        digests: Digests,
        record: &[u8],
    ) -> Result<Pending, EventLogError> {
        let record =
            std::str::from_utf8(record).map_err(|error| index_error(log, invalid(error)))?;
        let end = before
            .checked_add(record.len() as u64)
            .ok_or_else(|| index_error(log, invalid("artifact owner offset overflow")))?;
        self.prepare(
            log,
            before,
            end,
            Change::Add { seq, digests },
            Some(record.to_owned()),
        )
    }

    pub(super) fn cut(
        &mut self,
        log: &Path,
        through_seq: u64,
        after: u64,
    ) -> Result<Pending, EventLogError> {
        let before = fs::metadata(log)
            .map_err(|source| index_error(log, source))?
            .len();
        self.prepare(log, before, after, Change::Cut { through_seq }, None)
    }

    fn prepare(
        &mut self,
        log: &Path,
        before: u64,
        length: u64,
        change: Change,
        record: Option<String>,
    ) -> Result<Pending, EventLogError> {
        self.check_writable(log)?;
        let intent = Intent {
            commit: Commit {
                previous: self.head.clone(),
                id: SessionId::new_v7(),
                length,
                change,
            },
            before,
            record,
        };
        self.validate_intent(&intent)
            .map_err(|source| index_error(log, source))?;
        self.uncertain = true;
        atomic_write(
            log,
            INTENT,
            &Frame::encode(&intent).map_err(|source| index_error(log, source))?,
        )?;
        Ok(Pending(intent.commit))
    }

    pub(super) fn commit(&mut self, log: &Path, pending: Pending) -> Result<(), EventLogError> {
        self.finish(log, pending.0)
            .map_err(|source| index_error(log, source))?;
        self.uncertain = false;
        Ok(())
    }

    fn finish(&mut self, log: &Path, commit: Commit) -> io::Result<()> {
        let frame = Frame::encode(&commit)?;
        let mut bytes = serde_json::to_vec(&frame)?;
        bytes.push(b'\n');
        let mut journal = OpenOptions::new()
            .append(true)
            .open(log.with_file_name(INDEX))?;
        journal.write_all(&bytes)?;
        journal.sync_all()?;
        self.apply(commit, frame.hash)
    }

    /// Compacts the journal when it far outgrew what it says. A crash leaves the
    /// old one or the new, which own the same through any later cut.
    pub(super) fn compact(&mut self, log: &Path) -> Result<(), EventLogError> {
        let length = fs::metadata(log.with_file_name(INDEX))
            .map_err(|source| index_error(log, source))?
            .len();
        if self.uncertain || length <= COMPACT_ABOVE {
            return Ok(());
        }
        let mut named = Digests::new();
        let mut owners = Snapshot::new();
        for (seq, owner) in &self.owners {
            let first = owner
                .digests
                .iter()
                .filter(|digest| named.insert((*digest).clone()))
                .cloned()
                .collect::<Digests>();
            if !first.is_empty() {
                owners.insert(*seq, first);
            }
        }
        let initial = Initial {
            version: FORMAT,
            generation: self.last,
            length: self.length,
            owners,
        };
        let frame = Frame::encode(&initial).map_err(|source| index_error(log, source))?;
        if length / COMPACT_RATIO <= frame.data.len() as u64 {
            return Ok(());
        }
        if let Err(error) = atomic_write(log, INDEX, &frame) {
            // Whether the rename landed decides what the next commit chains to.
            self.uncertain = !Self::load(log, false)
                .is_ok_and(|journal| journal.is_some_and(|journal| journal.head == self.head));
            return Err(error);
        }
        self.head = frame.hash;
        self.owners = initial_owners(initial.generation, initial.owners);
        Ok(())
    }

    fn validate_change(&self, commit: &Commit) -> io::Result<()> {
        if commit.previous != self.head || commit.id == self.last {
            return Err(invalid("broken artifact owner journal chain"));
        }
        match &commit.change {
            Change::Add { seq, digests }
                if valid_owner(*seq, digests)
                    && self
                        .owners
                        .last_key_value()
                        .is_none_or(|(last, _)| last < seq)
                    && commit.length > self.length =>
            {
                Ok(())
            }
            Change::Cut { through_seq } if *through_seq > 0 && commit.length > 0 => Ok(()),
            _ => Err(invalid("invalid artifact owner change")),
        }
    }

    fn validate_intent(&self, intent: &Intent) -> io::Result<()> {
        self.validate_change(&intent.commit)?;
        if intent.before < self.length {
            return Err(invalid(
                "artifact owner intent would overwrite a committed prefix",
            ));
        }
        match (&intent.commit.change, &intent.record) {
            (Change::Add { .. }, Some(record))
                if record.ends_with('\n')
                    && intent.before.checked_add(record.len() as u64)
                        == Some(intent.commit.length) =>
            {
                Ok(())
            }
            (Change::Cut { .. }, None) if intent.commit.length < intent.before => Ok(()),
            _ => Err(invalid("invalid artifact owner intent")),
        }
    }

    fn apply(&mut self, commit: Commit, hash: String) -> io::Result<()> {
        self.validate_change(&commit)?;
        match commit.change {
            Change::Add { seq, digests } => {
                self.owners.insert(
                    seq,
                    Owner {
                        _introduced: commit.id,
                        digests,
                    },
                );
            }
            Change::Cut { through_seq } => {
                self.synced_values.clear();
                if let Some(first) = through_seq.checked_add(1) {
                    drop(self.owners.split_off(&first));
                }
            }
        }
        self.last = commit.id;
        self.head = hash;
        self.length = commit.length;
        Ok(())
    }
}

fn initial_owners(generation: SessionId, owners: Snapshot) -> BTreeMap<u64, Owner> {
    owners
        .into_iter()
        .map(|(seq, digests)| {
            (
                seq,
                Owner {
                    _introduced: generation,
                    digests,
                },
            )
        })
        .collect()
}

pub(super) struct Pending(Commit);

impl Intent {
    fn redo(&self, log: &Path) -> io::Result<()> {
        let length = regular_file(log)?.len();
        let mut file = OpenOptions::new().write(true).open(log)?;
        let after = self.commit.length;
        if let Some(record) = &self.record {
            if !(self.before..=after).contains(&length) {
                return Err(invalid(
                    "event log length is incompatible with owner append intent",
                ));
            }
            file.seek(SeekFrom::Start(self.before))?;
            file.write_all(record.as_bytes())?;
        } else {
            if length != self.before && length != after {
                return Err(invalid(
                    "event log length is incompatible with owner cut intent",
                ));
            }
            file.set_len(after)?;
        }
        file.sync_all()
    }
}

fn regular_file(path: &Path) -> io::Result<fs::Metadata> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_file() {
        return Err(invalid(format!(
            "{} is not a regular artifact ownership file",
            path.display()
        )));
    }
    Ok(meta)
}

fn invalid(error: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error.to_string())
}

fn index_error(log: &Path, source: io::Error) -> EventLogError {
    EventLogError::Io {
        path: log.with_file_name(INDEX),
        source,
    }
}

fn valid_owner(seq: u64, digests: &Digests) -> bool {
    seq > 0 && !digests.is_empty() && digests.iter().all(|digest| blobs::is_digest(digest))
}

fn atomic_write(log: &Path, name: &str, frame: &Frame) -> Result<(), EventLogError> {
    let directory = log.parent().unwrap_or_else(|| Path::new("."));
    let destination = directory.join(name);
    let stage = directory.join(format!("{name}.{}.tmp", SessionId::new_v7()));
    let mut bytes = serde_json::to_vec(frame).map_err(|error| index_error(log, error.into()))?;
    bytes.push(b'\n');
    let result = (|| {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let mut file = options.open(&stage)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        drop(file);
        #[cfg(unix)]
        fs::rename(&stage, &destination)?;
        #[cfg(windows)]
        crate::session::replace_windows_path_with_retry(&stage, &destination)?;
        Ok::<_, io::Error>(())
    })();
    if let Err(source) = result {
        let _ = fs::remove_file(&stage);
        return Err(index_error(log, source));
    }
    fsync_directory(directory)
}

pub(crate) fn initialize(log: &Path, length: u64, owners: Snapshot) -> Result<(), EventLogError> {
    let initial = Initial {
        version: FORMAT,
        generation: SessionId::new_v7(),
        length,
        owners,
    };
    atomic_write(
        log,
        INDEX,
        &Frame::encode(&initial).map_err(|source| index_error(log, source))?,
    )
}

/// Installs a new journal generation for a rewritten log. The caller holds
/// the tree lock and a durable tree conversion intent; it performs recovery
/// on an already sealed tree before entering that conversion. The intent
/// still beside the old journal is its last commit's redo record, which
/// cannot validate against the new generation. If interrupted between
/// removing it and replacing the journal, tree conversion repeats this step
/// without opening the old journal.
pub(crate) fn rebuild_after_history_conversion(
    log: &Path,
    length: u64,
    owners: Snapshot,
) -> Result<(), EventLogError> {
    match fs::remove_file(log.with_file_name(INTENT)) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(index_error(log, error)),
    }
    // Persist retirement before installing the incompatible generation. A
    // retry after a crash may already see the removal but still need to sync it.
    fsync_directory(log.parent().unwrap_or_else(|| Path::new(".")))?;
    initialize(log, length, owners)
}

pub(crate) fn path(log: &Path) -> PathBuf {
    log.with_file_name(INDEX)
}

pub(crate) fn recover_existing(log: &Path) -> Result<(), EventLogError> {
    Journal::open(log)?
        .map(|_| ())
        .ok_or_else(|| index_error(log, invalid("missing artifact owner journal")))
}

/// Strict read-only accounting for the janitor. Never repairs a journal, even
/// when it can tell that only an uncompleted operation stands in the way.
pub(crate) fn committed_digests(log: &Path) -> Result<BTreeSet<String>, EventLogError> {
    Journal::load(log, false)
        .map_err(|source| index_error(log, source))?
        .map(Journal::digests)
        .ok_or_else(|| index_error(log, invalid("missing artifact owner journal")))
}

/// Recovery on an owned open, before taking a cached log fingerprint. Logs
/// without a pending file cannot require replay.
pub(crate) fn recover_if_pending(log: &Path) -> Result<(), EventLogError> {
    if log
        .with_file_name(INTENT)
        .try_exists()
        .map_err(|source| index_error(log, source))?
    {
        recover_existing(log)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const PREFIX: &[u8] = b"this deliberately is not a parseable event record\n";
    const RECORD: &[u8] = b"{\"seq\":2}\n";

    fn contents(log: &Path) -> Journal {
        Journal::open(log)
            .expect("owner recovery")
            .expect("indexed log")
    }

    #[test]
    fn append_intent_repairs_a_partial_record_and_torn_commit() {
        for boundary in ["intent only", "partial event", "full event", "torn commit"] {
            let dir = tempfile::tempdir().unwrap();
            let log = dir.path().join("events.jsonl");
            fs::write(&log, PREFIX).unwrap();
            initialize(&log, PREFIX.len() as u64, Snapshot::new()).unwrap();
            let wanted = Digests::from([blobs::digest(b"kept")]);
            let mut index = contents(&log);
            let pending = index
                .append(&log, PREFIX.len() as u64, 2, wanted.clone(), RECORD)
                .unwrap();
            let id = pending.0.id;
            let bytes = match boundary {
                "intent only" => &[][..],
                "partial event" => &RECORD[..4],
                _ => RECORD,
            };
            fs::write(&log, [PREFIX, bytes].concat()).unwrap();
            if boundary == "torn commit" {
                let mut index = OpenOptions::new().append(true).open(path(&log)).unwrap();
                index.write_all(br#"{"data":"#).unwrap();
                index.sync_all().unwrap();
            }
            assert!(
                committed_digests(&log).is_err(),
                "uncommitted state is not a deletion proof"
            );
            let repaired = contents(&log);
            assert_eq!(repaired.owners.len(), 1);
            assert_eq!(repaired.owners[&2]._introduced, id);
            assert_eq!(fs::read(&log).unwrap(), [PREFIX, RECORD].concat());
            assert_eq!(committed_digests(&log).unwrap(), wanted);
            let len = fs::metadata(path(&log)).unwrap().len();
            assert_eq!(contents(&log).owners[&2]._introduced, id);
            assert_eq!(fs::metadata(path(&log)).unwrap().len(), len);
        }
    }

    #[test]
    fn rebuilding_the_owner_journal_for_history_conversion_retires_the_old_intent() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("events.jsonl");
        fs::write(&log, PREFIX).unwrap();
        initialize(&log, PREFIX.len() as u64, Snapshot::new()).unwrap();
        let wanted = Digests::from([blobs::digest(b"kept")]);
        let mut index = contents(&log);
        let pending = index
            .append(&log, PREFIX.len() as u64, 2, wanted.clone(), RECORD)
            .unwrap();
        fs::write(&log, [PREFIX, RECORD].concat()).unwrap();
        index.commit(&log, pending).unwrap();
        assert!(log.with_file_name(INTENT).exists());
        assert_eq!(committed_digests(&log).unwrap(), wanted);

        let converted = [PREFIX, b"{\"seq\":2,\"converted\":true}\n"].concat();
        fs::write(&log, &converted).unwrap();
        rebuild_after_history_conversion(
            &log,
            converted.len() as u64,
            Snapshot::from([(2, wanted.clone())]),
        )
        .unwrap();
        assert!(!log.with_file_name(INTENT).exists());
        assert_eq!(contents(&log).covered_length(), converted.len() as u64);
        assert_eq!(committed_digests(&log).unwrap(), wanted);
    }

    #[test]
    fn cut_intent_drops_only_its_range_and_reuses_sequence_safely() {
        for already_cut in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let log = dir.path().join("events.jsonl");
            let before = [PREFIX, RECORD].concat();
            fs::write(&log, &before).unwrap();
            let shared = blobs::digest(b"shared");
            let removed = blobs::digest(b"only the old event owns this");
            initialize(
                &log,
                before.len() as u64,
                Snapshot::from([
                    (1, Digests::from([shared.clone()])),
                    (2, Digests::from([shared.clone(), removed.clone()])),
                ]),
            )
            .unwrap();
            let mut index = contents(&log);
            let old_identity = index.owners[&2]._introduced;
            let _ = index.cut(&log, 1, PREFIX.len() as u64).unwrap();
            if already_cut {
                fs::write(&log, PREFIX).unwrap();
            }
            assert!(committed_digests(&log).is_err());
            let mut repaired = contents(&log);
            assert_eq!(fs::read(&log).unwrap(), PREFIX);
            assert_eq!(
                committed_digests(&log).unwrap(),
                Digests::from([shared.clone()])
            );
            let new_grant = blobs::digest(b"new grant");
            let pending = repaired
                .append(
                    &log,
                    PREFIX.len() as u64,
                    2,
                    Digests::from([new_grant.clone()]),
                    RECORD,
                )
                .unwrap();
            fs::write(&log, &before).unwrap();
            repaired.commit(&log, pending).unwrap();
            assert_ne!(contents(&log).owners[&2]._introduced, old_identity);
            assert_eq!(
                committed_digests(&log).unwrap(),
                Digests::from([shared, new_grant])
            );
        }
    }

    /// A log of ten records of ten bytes, whose journal records at 2 to 9 the
    /// same thousand digests, at 5 one more, and at 9 another; its last commit's
    /// intent is beside it.
    fn repetitive(dir: &Path) -> (PathBuf, Journal, [String; 3]) {
        let log = dir.join("events.jsonl");
        fs::write(&log, "record  0\n").unwrap();
        initialize(&log, 10, Snapshot::new()).unwrap();
        let mut journal = contents(&log);
        let shared = (0..1000)
            .map(|index| blobs::digest(format!("shared {index}").as_bytes()))
            .collect::<Digests>();
        let [middle, last] = ["middle", "last"].map(|name| blobs::digest(name.as_bytes()));
        for seq in 2..=9 {
            let mut digests = shared.clone();
            digests.extend((seq == 5).then(|| middle.clone()));
            digests.extend((seq == 9).then(|| last.clone()));
            append(&log, &mut journal, seq, digests);
        }
        let first = shared.first().unwrap().clone();
        (log, journal, [first, middle, last])
    }

    fn append(log: &Path, journal: &mut Journal, seq: u64, digests: Digests) {
        let before = fs::metadata(log).unwrap().len();
        let record = format!("record {seq:2}\n");
        let pending = journal
            .append(log, before, seq, digests, record.as_bytes())
            .unwrap();
        let mut file = OpenOptions::new().append(true).open(log).unwrap();
        file.write_all(record.as_bytes()).unwrap();
        journal.commit(log, pending).unwrap();
    }

    fn cut(log: &Path, journal: &mut Journal, through: u64) {
        let after = through * 10;
        let pending = journal.cut(log, through, after).unwrap();
        let file = OpenOptions::new().write(true).open(log).unwrap();
        file.set_len(after).unwrap();
        journal.commit(log, pending).unwrap();
    }

    #[test]
    fn a_compacted_journal_owns_the_same_after_any_cut() {
        for through in [1, 4, 5, 8] {
            // Compacted, reopened or not, against the same journal left alone.
            let [plain, live, reopened] = [0, 1, 2].map(|kind| {
                let dir = tempfile::tempdir().unwrap();
                let (log, mut journal, _) = repetitive(dir.path());
                let whole = committed_digests(&log).unwrap();
                let length = fs::metadata(path(&log)).unwrap().len();
                if kind > 0 {
                    journal.compact(&log).unwrap();
                    assert!(fs::metadata(path(&log)).unwrap().len() < length / 4);
                    assert_eq!(committed_digests(&log).unwrap(), whole);
                    let held = |journal: &Journal| {
                        journal
                            .owners
                            .values()
                            .map(|owner| owner.digests.len())
                            .sum::<usize>()
                    };
                    assert_eq!(held(&journal), 1002, "one mention of each");
                }
                if kind == 2 {
                    journal = contents(&log);
                }
                cut(&log, &mut journal, through);
                let cut_to = committed_digests(&log).unwrap();
                // The sequences the cut freed are used again.
                let again = blobs::digest(b"again");
                append(&log, &mut journal, through + 1, Digests::from([again]));
                assert_eq!(
                    contents(&log).digests(),
                    committed_digests(&log).unwrap(),
                    "the journal reopens"
                );
                (cut_to, committed_digests(&log).unwrap())
            });
            assert_eq!(live, plain, "cut through {through}");
            assert_eq!(reopened, plain, "cut through {through}, reopened");
        }
    }

    #[test]
    fn a_crash_around_a_compaction_keeps_every_owner() {
        let dir = tempfile::tempdir().unwrap();
        let (log, mut journal, [shared, middle, last]) = repetitive(dir.path());
        let whole = committed_digests(&log).unwrap();
        assert!(
            [&shared, &middle, &last]
                .iter()
                .all(|digest| whole.contains(*digest))
        );
        let old = fs::read(path(&log)).unwrap();
        journal.compact(&log).unwrap();
        let new = fs::read(path(&log)).unwrap();

        // Before the rename: the old journal, and a temporary perhaps torn.
        fs::write(path(&log), &old).unwrap();
        let stage = log.with_file_name(format!("{INDEX}.{}.tmp", SessionId::new_v7()));
        fs::write(&stage, &new[..new.len() / 2]).unwrap();
        assert_eq!(committed_digests(&log).unwrap(), whole);
        assert_eq!(contents(&log).digests(), whole);

        // After it: the new one, beside the intent of a commit it folded in.
        fs::write(path(&log), &new).unwrap();
        assert!(log.with_file_name(INTENT).exists());
        assert_eq!(committed_digests(&log).unwrap(), whole);
        assert_eq!(contents(&log).digests(), whole);

        // Then amid the first append after it, which the next open finishes.
        let mut journal = contents(&log);
        let added = blobs::digest(b"added");
        let before = fs::metadata(&log).unwrap().len();
        let pending = journal
            .append(
                &log,
                before,
                10,
                Digests::from([added.clone()]),
                b"record 10\n",
            )
            .unwrap();
        drop((journal, pending));
        assert!(committed_digests(&log).is_err(), "not a deletion proof");
        let mut finished = whole.clone();
        finished.insert(added);
        assert_eq!(contents(&log).digests(), finished);
        assert_eq!(committed_digests(&log).unwrap(), finished);

        // A commit lost after it is still found out.
        let mut journal = contents(&log);
        append(&log, &mut journal, 11, Digests::from([shared]));
        fs::write(path(&log), &new).unwrap();
        assert!(committed_digests(&log).is_err());
    }

    #[test]
    fn a_compaction_that_fails_leaves_the_journal_writable() {
        let dir = tempfile::tempdir().unwrap();
        let (log, mut journal, _) = repetitive(dir.path());
        let whole = committed_digests(&log).unwrap();
        let small = tempfile::tempdir().unwrap();
        let other = small.path().join("events.jsonl");
        fs::write(&other, PREFIX).unwrap();
        initialize(&other, PREFIX.len() as u64, Snapshot::new()).unwrap();
        let before = fs::read(path(&other)).unwrap();
        contents(&other).compact(&other).unwrap();
        assert_eq!(fs::read(path(&other)).unwrap(), before, "too short to gain");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = |mode| fs::set_permissions(dir.path(), fs::Permissions::from_mode(mode));
            mode(0o500).unwrap();
            let failed = journal.compact(&log);
            mode(0o700).unwrap();
            if failed.is_ok() {
                return; // Root writes anywhere.
            }
        }
        assert_eq!(committed_digests(&log).unwrap(), whole);
        append(
            &log,
            &mut journal,
            10,
            Digests::from([blobs::digest(b"after")]),
        );
        assert_eq!(committed_digests(&log).unwrap().len(), whole.len() + 1);
    }

    #[test]
    fn a_cut_invalidates_the_local_externalized_value_sync_proof() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("events.jsonl");
        fs::write(&log, PREFIX).unwrap();
        initialize(&log, PREFIX.len() as u64, Snapshot::new()).unwrap();
        let mut index = contents(&log);
        let bytes = b"blob bytes".to_vec();
        let digest = blobs::digest(&bytes);
        let pending = index
            .append(
                &log,
                PREFIX.len() as u64,
                2,
                Digests::from([digest.clone()]),
                RECORD,
            )
            .unwrap();
        fs::write(&log, [PREFIX, RECORD].concat()).unwrap();
        index.commit(&log, pending).unwrap();
        index.remember_synced_values(blobs::Blobs::from([(digest.clone(), bytes)]));
        assert!(index.previously_synced_value(&digest));
        assert!(!contents(&log).previously_synced_value(&digest));
        let pending = index.cut(&log, 1, PREFIX.len() as u64).unwrap();
        fs::write(&log, PREFIX).unwrap();
        index.commit(&log, pending).unwrap();
        assert!(!index.previously_synced_value(&digest));
    }

    #[test]
    fn damaged_owner_records_fail_closed_locally() {
        let temporary = tempfile::tempdir().unwrap();
        let mut logs = Vec::new();
        for name in ["healthy", "damaged"] {
            let dir = temporary.path().join(name);
            fs::create_dir(&dir).unwrap();
            let log = dir.join("events.jsonl");
            fs::write(&log, PREFIX).unwrap();
            initialize(&log, PREFIX.len() as u64, Snapshot::new()).unwrap();
            logs.push(log);
        }
        let journal = path(&logs[1]);
        let mut bytes = fs::read(&journal).unwrap();
        let byte = bytes
            .iter_mut()
            .rev()
            .find(|byte| byte.is_ascii_hexdigit())
            .unwrap();
        *byte = if *byte == b'a' { b'b' } else { b'a' };
        fs::write(&journal, bytes).unwrap();
        assert!(recover_existing(&logs[1]).is_err());
        assert!(committed_digests(&logs[1]).is_err());
        assert!(recover_existing(&logs[0]).is_ok());
        assert!(committed_digests(&logs[0]).unwrap().is_empty());
        assert_eq!(fs::read(&logs[1]).unwrap(), PREFIX);
    }
}

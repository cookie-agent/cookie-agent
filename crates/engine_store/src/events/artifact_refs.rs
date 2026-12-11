//! The blob edges carried by an event and the manifests it reaches. Writers
//! give the resulting immutable closure to the event's ownership journal;
//! recovery and cleanup use those stored edges, not this extractor.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{self, Read as _};
use std::path::{Path, PathBuf};

use cookie_agent_protocol::{FOLDER_MANIFEST_PREFIX, FolderManifest};
use serde_json::Value;

use super::blobs;

const URI: &str = "artifact://sha256/";
/// The existing inspection bound for named streams and untagged JSON
/// artifacts. Folders have a prefix and can have up to 2,000 path entries.
const JSON_LIMIT: u64 = 2 * 1024 * 1024;
const FOLDER_LIMIT: u64 = 16 * 1024 * 1024;
const PROBE_BYTES: usize = 4096;
const CLEANUP_PROBE_BUDGET: u64 = 32 * 1024 * 1024;

type Digests = BTreeSet<String>;

/// Tree-wide artifacts are shared by both member and reviewer logs; the
/// reviewer's own externalized record values are stored reviewer-locally.
pub(crate) fn tree_blobs(log: &Path) -> PathBuf {
    let Some(member) = log.parent().filter(|path| {
        path.file_name() == Some(std::ffi::OsStr::new(crate::session::REVIEWER_DIR))
    }) else {
        return blobs::tree_blob_dir(log);
    };
    blobs::tree_blob_dir(&member.with_file_name(crate::session::EVENTS_FILE))
}

/// The writer emits compact JSON and does not escape any byte in the URI
/// prefix or in the ASCII field names. Historical input takes the full JSON
/// path instead, since it need not be serialized the same way.
pub(crate) fn may_reference(record: &[u8]) -> bool {
    [URI.as_bytes(), b"\"sha256\""]
        .into_iter()
        .any(|needle| record.windows(needle.len()).any(|window| window == needle))
}

fn invalid(error: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error.to_string())
}

fn collect(value: &Value, digests: &mut Digests) {
    match value {
        Value::String(text) => {
            for (at, _) in text.match_indices(URI) {
                if let Some(digest) = text[at + URI.len()..]
                    .get(..64)
                    .filter(|digest| blobs::is_digest(digest))
                {
                    digests.insert(digest.to_owned());
                }
            }
        }
        Value::Array(values) => values.iter().for_each(|value| collect(value, digests)),
        Value::Object(values) => {
            if values.contains_key("byte_length")
                && (values.contains_key("media_type")
                    || values.get("type").and_then(Value::as_str) == Some("artifact"))
                && let Some(digest) = values
                    .get("sha256")
                    .and_then(Value::as_str)
                    .filter(|digest| blobs::is_digest(digest))
            {
                digests.insert(digest.to_owned());
            }
            values.values().for_each(|value| collect(value, digests));
        }
        _ => {}
    }
}

/// The references in the record as stored (including its own out-of-line
/// values), plus the references in those values after restoring them.
pub(crate) fn references(
    record: &[u8],
    read: &mut dyn FnMut(&str) -> io::Result<Vec<u8>>,
) -> io::Result<Digests> {
    references_in_value(serde_json::from_slice(record)?, read)
}

pub(crate) fn references_in_value(
    mut value: Value,
    read: &mut dyn FnMut(&str) -> io::Result<Vec<u8>>,
) -> io::Result<Digests> {
    let mut digests = Digests::new();
    collect(&value, &mut digests);
    if let Some(payload) = value.get_mut("payload") {
        blobs::internalize(payload, read).map_err(invalid)?;
        collect(payload, &mut digests);
    }
    Ok(digests)
}

/// Adds the transitive edges in folders, named streams and small JSON
/// artifacts. Only blobs named by the input graph are visited.
///
/// An absent blob is a legitimate dangling text reference (or a name from
/// older history whose bytes were already lost). Retain the name anyway.
/// Unreadable or changed manifest bytes are not an empty manifest.
pub fn expand_manifests(
    directory: &Path,
    digests: &mut BTreeSet<String>,
) -> io::Result<BTreeSet<String>> {
    let mut graph = ManifestGraph::new(directory);
    graph.expand(digests)?;
    Ok(graph.missing)
}

/// Bounded manifest expansion for temporary holds at cleanup time. An
/// incomplete answer must never be used to authorize a deletion.
pub fn expand_artifact_lease_manifests(
    directory: &Path,
    digests: &mut BTreeSet<String>,
    limit: usize,
) -> io::Result<()> {
    ManifestGraph::new(directory).expand_bounded(digests, limit)
}

mod unresolved;
pub(crate) use unresolved::{
    SEAL, initialize_unresolved, is_unresolved_scaffold_entry, merge_staged_unresolved,
    record_unresolved, resolve_late_manifests, validate_unresolved,
};

pub(crate) fn expand_and_track(directory: &Path, digests: &mut Digests) -> io::Result<()> {
    let missing = expand_manifests(directory, digests)?;
    let root = directory
        .parent()
        .ok_or_else(|| invalid("artifact blob directory has no tree root"))?;
    record_unresolved(root, &missing)
}

/// Reuses immutable direct edges during a conversion/fork, including for
/// ordinary files. Do not cache across independent publication operations:
/// an absent digest may be published later.
pub(crate) struct ManifestGraph<'a> {
    directory: &'a Path,
    edges: BTreeMap<String, Digests>,
    missing: Digests,
}

impl<'a> ManifestGraph<'a> {
    pub(crate) fn new(directory: &'a Path) -> Self {
        Self {
            directory,
            edges: BTreeMap::new(),
            missing: Digests::new(),
        }
    }

    pub(crate) fn missing(&self) -> &Digests {
        &self.missing
    }

    pub(crate) fn expand(&mut self, digests: &mut Digests) -> io::Result<()> {
        self.expand_bounded(digests, usize::MAX)
    }

    fn expand_bounded(&mut self, digests: &mut Digests, limit: usize) -> io::Result<()> {
        if digests.len() > limit {
            return Err(invalid(
                "artifact manifest graph exceeds its inspection limit",
            ));
        }
        let mut byte_budget = if limit == usize::MAX {
            u64::MAX
        } else {
            CLEANUP_PROBE_BUDGET
        };
        let mut remaining = digests.iter().cloned().collect::<Vec<_>>();
        while let Some(digest) = remaining.pop() {
            if !self.edges.contains_key(&digest) {
                let edges = match manifest_edges(self.directory, &digest, &mut byte_budget)? {
                    Some(edges) => edges,
                    None => {
                        self.missing.insert(digest.clone());
                        Digests::new()
                    }
                };
                self.edges.insert(digest.clone(), edges);
            }
            for child in &self.edges[&digest] {
                if digests.insert(child.clone()) {
                    if digests.len() > limit {
                        return Err(invalid(
                            "artifact manifest graph exceeds its inspection limit",
                        ));
                    }
                    remaining.push(child.clone());
                }
            }
        }
        Ok(())
    }
}

fn manifest_edges(
    directory: &Path,
    digest: &str,
    byte_budget: &mut u64,
) -> io::Result<Option<Digests>> {
    if !blobs::is_digest(digest) {
        return Err(invalid("invalid manifest digest"));
    }
    let mut file = match File::open(directory.join(digest)) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(invalid("artifact is not a regular file"));
    }
    let mut reserve = |bytes| -> io::Result<()> {
        *byte_budget = byte_budget
            .checked_sub(bytes)
            .ok_or_else(|| invalid("artifact manifest graph exceeds its read budget"))?;
        Ok(())
    };
    let probe = meta.len().min(PROBE_BYTES as u64);
    reserve(probe)?;
    let mut head = [0; PROBE_BYTES];
    let head = &mut head[..probe as usize];
    file.read_exact(head)?;
    let folder = head.starts_with(FOLDER_MANIFEST_PREFIX);
    if !folder
        && (meta.len() > JSON_LIMIT
            || head
                .iter()
                .find(|byte| !byte.is_ascii_whitespace())
                .is_some_and(|byte| !matches!(byte, b'{' | b'[' | b'"')))
    {
        return Ok(Some(Digests::new()));
    }
    let limit = if folder { FOLDER_LIMIT } else { JSON_LIMIT };
    if meta.len() > limit {
        return Err(invalid("artifact manifest exceeds its inspection limit"));
    }
    reserve(meta.len() - probe)?;
    let mut bytes = head.to_vec();
    file.take(meta.len() - probe + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 != meta.len() {
        return Err(invalid(
            "artifact manifest length changed while inspecting it",
        ));
    }
    let mut edges = Digests::new();
    if folder {
        let manifest = FolderManifest::parse(&bytes).map_err(invalid)?;
        edges.extend(manifest.entries.into_iter().map(|entry| entry.sha256));
    } else if let Ok(value) = serde_json::from_slice::<Value>(&bytes) {
        // Named-stream manifests carry the same artifact URI in each stream
        // as its digest. Also preserve references from legacy JSON results.
        collect(&value, &mut edges);
    }
    if (folder || !edges.is_empty()) && blobs::digest(&bytes) != digest {
        return Err(invalid(format!("artifact manifest {digest} has changed")));
    }
    Ok(Some(edges))
}

#[cfg(test)]
mod tests {
    use cookie_agent_protocol::{
        ArtifactReference, FolderEntry, FolderManifest, RetainedToolStream, Sha256Digest,
        ToolOutputManifest,
    };
    use serde_json::json;
    use std::fs;

    use super::*;

    fn store(dir: &Path, bytes: &[u8]) -> String {
        let digest = blobs::digest(bytes);
        fs::write(dir.join(&digest), bytes).unwrap();
        digest
    }

    #[test]
    fn artifact_ownership_expands_folders_named_streams_and_externalized_values() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let shared = store(dir, b"stream bytes");
        let stream = ToolOutputManifest {
            streams: vec![RetainedToolStream {
                name: Some("stdout".into()),
                reference: Some(ArtifactReference {
                    uri: format!("{URI}{shared}"),
                }),
                sha256: Some(Sha256Digest::new(&shared).unwrap()),
                byte_length: 12,
                line_count: 1,
                truncated: false,
                next_offset: None,
                dropped_bytes: 0,
            }],
        };
        stream.validate().unwrap();
        let stream_bytes = serde_json::to_vec(&stream).unwrap();
        let stream_digest = store(dir, &stream_bytes);
        let folder = FolderManifest::new(
            "result.json".into(),
            vec![FolderEntry {
                path: "result.json".into(),
                sha256: stream_digest.clone(),
                byte_length: stream_bytes.len() as u64,
                media_type: "application/json".into(),
            }],
        )
        .unwrap();
        let manifest = store(dir, &folder.to_canonical_json());
        let output = format!(
            "{} {URI}{manifest}",
            "x".repeat(blobs::OUTPUT_BLOB_MIN_BYTES)
        );
        let output_digest = blobs::digest(output.as_bytes());
        let mut payload = json!({"type": "tool_call_terminated", "result": {"output": output}});
        blobs::externalize(&mut payload, &mut |digest, bytes| {
            assert_eq!(digest, store(dir, &bytes));
        });
        let record = serde_json::to_vec(&json!({"seq": 2, "payload": payload})).unwrap();
        let mut digests = references(&record, &mut |digest| blobs::read(dir, digest)).unwrap();
        assert_eq!(
            digests,
            Digests::from([manifest.clone(), output_digest.clone()])
        );
        assert!(expand_manifests(dir, &mut digests).unwrap().is_empty());
        assert_eq!(
            digests,
            Digests::from([manifest.clone(), output_digest, stream_digest, shared])
        );
        assert!(expand_artifact_lease_manifests(dir, &mut Digests::from([manifest]), 2).is_err());
    }
}

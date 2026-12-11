//! Writing and reading sealed bundles (FORMAT.md §4).

use std::collections::BTreeSet;
use std::fs;
use std::fs::File;
use std::io::Write;
use std::path::Path;
use std::path::PathBuf;

use jiff::Timestamp;

use crate::Error;
use crate::FORMAT_SPEC;
use crate::FORMAT_VERSION;
use crate::Result;
use crate::blob::BlobStore;
use crate::envelope::Envelope;
use crate::manifest::Manifest;
use crate::manifest::ToolInfo;
use crate::segment::DEFAULT_SEGMENT_BYTES;
use crate::segment::SegmentWriter;
use crate::segment::read_segment;
use crate::sha::sha256_reader;

/// Caller-supplied bundle metadata.
#[derive(Debug, Clone)]
pub struct BundleMeta {
    /// Writing tool.
    pub tool: ToolInfo,
    /// Platform name.
    pub platform: String,
    /// Platform profile.
    pub profile: String,
    /// Capturing account.
    pub account_id: Option<String>,
    /// Free-text note.
    pub note: String,
}

/// Name of the format-spec copy inside every bundle.
pub const BUNDLE_SPEC_FILE: &str = "FORMAT.md";

/// An in-progress bundle in a dot-prefixed temporary directory.
pub struct BundleWriter {
    tmp: PathBuf,
    bundles_dir: PathBuf,
    id: String,
    created_at: Timestamp,
    meta: BundleMeta,
    repo_id: String,
    parents: Vec<String>,
    seg: Option<SegmentWriter>,
    blob_refs: BTreeSet<String>,
    count: u64,
}

impl BundleWriter {
    pub(crate) fn create(
        bundles_dir: &Path,
        meta: BundleMeta,
        repo_id: String,
        parents: Vec<String>,
        max_segment_bytes: Option<u64>,
    ) -> Result<Self> {
        let id = ulid::Ulid::generate().to_string();
        let tmp = bundles_dir.join(format!(".writing-{id}"));
        fs::create_dir_all(&tmp).map_err(|e| Error::io(&tmp, e))?;
        Ok(Self {
            seg: Some(SegmentWriter::new(
                &tmp,
                max_segment_bytes.unwrap_or(DEFAULT_SEGMENT_BYTES),
            )),
            tmp,
            bundles_dir: bundles_dir.to_path_buf(),
            id,
            created_at: Timestamp::now(),
            meta,
            repo_id,
            parents,
            blob_refs: BTreeSet::new(),
            count: 0,
        })
    }

    /// The bundle id.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Records written so far.
    pub fn record_count(&self) -> u64 {
        self.count
    }

    /// Append a record. A `blob.fetched` record adds its `data.sha256` to
    /// the manifest's `blob_refs`, so the list always matches the records.
    pub fn write(&mut self, env: &Envelope) -> Result<()> {
        let blob = if env.record_type == BLOB_FETCHED {
            let v: serde_json::Value = env.data_as()?;
            let sha = v
                .get("sha256")
                .and_then(|s| s.as_str())
                .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
                .ok_or_else(|| {
                    Error::Invalid(format!("{BLOB_FETCHED} {} without a valid sha256", env.key))
                })?;
            Some(sha.to_ascii_lowercase())
        } else {
            None
        };
        let seg = self
            .seg
            .as_mut()
            .ok_or_else(|| Error::Invalid("bundle already finished".into()))?;
        seg.write(env)?;
        self.count += 1;
        if let Some(sha) = blob {
            self.blob_refs.insert(sha);
        }
        Ok(())
    }

    /// Discard the bundle.
    pub fn abort(mut self) -> Result<()> {
        self.seg.take();
        fs::remove_dir_all(&self.tmp).map_err(|e| Error::io(&self.tmp, e))
    }

    /// Seal the bundle. Returns `None` (and removes the temp dir) if it holds no records.
    pub fn seal(mut self, blobs: &BlobStore) -> Result<Option<Bundle>> {
        let seg = self
            .seg
            .take()
            .ok_or_else(|| Error::Invalid("bundle already finished".into()))?;
        let segments = seg.finish()?;
        if self.count == 0 {
            fs::remove_dir_all(&self.tmp).map_err(|e| Error::io(&self.tmp, e))?;
            return Ok(None);
        }
        for sha in &self.blob_refs {
            if !blobs.contains(sha) {
                return Err(Error::Integrity(format!(
                    "bundle references missing blob {sha}"
                )));
            }
        }
        write_synced(&self.tmp.join(BUNDLE_SPEC_FILE), FORMAT_SPEC.as_bytes())?;
        let sealed_at = Timestamp::now();
        let manifest = Manifest {
            format: "ostrakon-bundle".into(),
            format_version: FORMAT_VERSION,
            bundle_id: self.id.clone(),
            repo_id: Some(self.repo_id.clone()),
            spec_sha256: Some(crate::sha::sha256_hex(FORMAT_SPEC.as_bytes())),
            created_at: self.created_at,
            sealed_at,
            tool: self.meta.tool.clone(),
            platform: self.meta.platform.clone(),
            profile: self.meta.profile.clone(),
            account_id: self.meta.account_id.clone(),
            note: self.meta.note.clone(),
            parents: std::mem::take(&mut self.parents),
            segments,
            record_count: self.count,
            blob_refs: std::mem::take(&mut self.blob_refs),
        };
        let manifest_json =
            serde_json::to_vec_pretty(&manifest).map_err(|e| Error::json("manifest", e))?;
        write_synced(&self.tmp.join("manifest.json"), &manifest_json)?;

        let mut sums = String::new();
        let names = expected_sum_names(&manifest);
        for name in names {
            let p = self.tmp.join(&name);
            let f = File::open(&p).map_err(|e| Error::io(&p, e))?;
            let (sha, _) = sha256_reader(f).map_err(|e| Error::io(&p, e))?;
            sums.push_str(&format!("{sha}  {name}\n"));
        }
        write_synced(&self.tmp.join("SHA256SUMS"), sums.as_bytes())?;
        // Every file and the directory entries must be durable before the
        // rename publishes the bundle, and the rename before we report success.
        sync_dir(&self.tmp)?;
        let stamp = sealed_at.strftime("%Y%m%dT%H%M%SZ").to_string();
        let final_dir = self.bundles_dir.join(format!("{stamp}_{}", self.id));
        fs::rename(&self.tmp, &final_dir).map_err(|e| Error::io(&final_dir, e))?;
        sync_dir(&self.bundles_dir)?;
        Ok(Some(Bundle {
            dir: final_dir,
            manifest,
        }))
    }
}

impl Drop for BundleWriter {
    fn drop(&mut self) {
        if self.seg.is_some() {
            let _ = fs::remove_dir_all(&self.tmp);
        }
    }
}

fn write_synced(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut f = File::create_new(path).map_err(|e| Error::io(path, e))?;
    f.write_all(bytes).map_err(|e| Error::io(path, e))?;
    f.sync_all().map_err(|e| Error::io(path, e))
}

/// `create_dir_all`, then fsync the parent of every directory it created, so
/// a crash cannot lose a new directory entry (and everything under it).
pub(crate) fn create_dir_durable(dir: &Path) -> Result<()> {
    let mut missing = Vec::new();
    let mut p = Some(dir);
    while let Some(d) = p {
        if d.exists() {
            break;
        }
        missing.push(d);
        p = d.parent();
    }
    if missing.is_empty() {
        return Ok(());
    }
    fs::create_dir_all(dir).map_err(|e| Error::io(dir, e))?;
    for d in missing.iter().rev() {
        if let Some(parent) = d.parent().filter(|p| !p.as_os_str().is_empty()) {
            sync_dir(parent)?;
        }
    }
    Ok(())
}

/// Record type whose `data.sha256` names a blob (FORMAT.md §5.1).
pub const BLOB_FETCHED: &str = "blob.fetched";

/// fsync a directory so entries created or renamed inside it are durable.
pub(crate) fn sync_dir(dir: &Path) -> Result<()> {
    File::open(dir)
        .and_then(|f| f.sync_all())
        .map_err(|e| Error::io(dir, e))
}

/// Files `SHA256SUMS` must list, sorted: the manifest, the spec copy (if the
/// manifest declares one), and every segment.
fn expected_sum_names(m: &Manifest) -> Vec<String> {
    let mut names: Vec<String> = m.segments.iter().map(|s| s.path.clone()).collect();
    names.push("manifest.json".into());
    if m.spec_sha256.is_some() {
        names.push(BUNDLE_SPEC_FILE.into());
    }
    names.sort();
    names
}

/// A sealed bundle on disk.
#[derive(Debug, Clone)]
pub struct Bundle {
    /// Bundle directory.
    pub dir: PathBuf,
    /// Parsed manifest.
    pub manifest: Manifest,
}

/// Result of verifying a bundle.
#[derive(Debug, Default, Clone)]
pub struct VerifyReport {
    /// Records checked.
    pub records: u64,
    /// Blobs re-hashed.
    pub blobs: u64,
    /// Problems found (empty means OK).
    pub problems: Vec<String>,
}

impl Bundle {
    /// Open a sealed bundle directory.
    pub fn open(dir: impl Into<PathBuf>) -> Result<Self> {
        let dir = dir.into();
        let mp = dir.join("manifest.json");
        let bytes = fs::read(&mp).map_err(|e| Error::io(&mp, e))?;
        // Check the version before the shape: a newer manifest may differ.
        #[derive(serde::Deserialize)]
        struct Head {
            format: String,
            format_version: u32,
        }
        let head: Head =
            serde_json::from_slice(&bytes).map_err(|e| Error::json(mp.display().to_string(), e))?;
        if head.format != "ostrakon-bundle" || head.format_version != FORMAT_VERSION {
            return Err(Error::UnsupportedVersion(format!(
                "{}: bundle format {} v{}",
                dir.display(),
                head.format,
                head.format_version
            )));
        }
        let manifest: Manifest =
            serde_json::from_slice(&bytes).map_err(|e| Error::json(mp.display().to_string(), e))?;
        Ok(Self { dir, manifest })
    }

    /// Iterate every record in segment order.
    pub fn records(&self) -> impl Iterator<Item = Result<Envelope>> + '_ {
        self.manifest.segments.iter().flat_map(move |s| {
            let it: Box<dyn Iterator<Item = Result<Envelope>>> =
                match read_segment(&self.dir.join(&s.path)) {
                    Ok(it) => Box::new(it),
                    Err(e) => Box::new(std::iter::once(Err(e))),
                };
            it
        })
    }

    /// Full verification: file checksums, record hashes, counts, and (optionally) blob contents.
    pub fn verify(&self, blobs: &BlobStore, rehash_blobs: bool) -> VerifyReport {
        let mut rep = VerifyReport::default();
        let sums_path = self.dir.join("SHA256SUMS");
        match fs::read_to_string(&sums_path) {
            Ok(sums) => {
                let mut listed = Vec::new();
                for line in sums.lines().filter(|l| !l.is_empty()) {
                    let Some((sha, name)) = line.split_once("  ") else {
                        rep.problems
                            .push(format!("malformed SHA256SUMS line: {line}"));
                        continue;
                    };
                    listed.push(name.to_owned());
                    if let Some(seg) = self.manifest.segments.iter().find(|s| s.path == name)
                        && seg.sha256 != sha
                    {
                        rep.problems.push(format!(
                            "{name}: manifest sha256 {} != SHA256SUMS {sha}",
                            seg.sha256
                        ));
                    }
                    if name == BUNDLE_SPEC_FILE
                        && let Some(spec) = &self.manifest.spec_sha256
                        && spec != sha
                    {
                        rep.problems.push(format!(
                            "{name}: manifest spec_sha256 {spec} != SHA256SUMS {sha}"
                        ));
                    }
                    let p = self.dir.join(name);
                    match File::open(&p)
                        .map_err(|e| Error::io(&p, e))
                        .and_then(|f| sha256_reader(f).map_err(|e| Error::io(&p, e)))
                    {
                        Ok((actual, _)) if actual == sha => {},
                        Ok((actual, _)) => rep
                            .problems
                            .push(format!("{name}: sha256 {actual} != {sha}")),
                        Err(e) => rep.problems.push(e.to_string()),
                    }
                }
                listed.sort();
                let expected = expected_sum_names(&self.manifest);
                if listed != expected {
                    rep.problems.push(format!(
                        "SHA256SUMS lists {listed:?}, manifest implies {expected:?}"
                    ));
                }
            },
            Err(e) => rep.problems.push(format!("SHA256SUMS: {e}")),
        }
        let mut fetched = std::collections::BTreeSet::new();
        for seg in &self.manifest.segments {
            let mut n = 0u64;
            let path = self.dir.join(&seg.path);
            match fs::metadata(&path) {
                Ok(m) if m.len() == seg.bytes => {},
                Ok(m) => rep.problems.push(format!(
                    "{}: {} bytes, manifest says {}",
                    seg.path,
                    m.len(),
                    seg.bytes
                )),
                Err(e) => rep.problems.push(Error::io(&path, e).to_string()),
            }
            match read_segment(&path) {
                Ok(it) => {
                    for r in it {
                        match r.and_then(|env| env.verify_raw().map(|()| env)) {
                            Ok(env) => {
                                n += 1;
                                if env.record_type == BLOB_FETCHED
                                    && let Ok(v) = env.data_as::<serde_json::Value>()
                                    && let Some(sha) = v.get("sha256").and_then(|s| s.as_str())
                                {
                                    fetched.insert(sha.to_owned());
                                }
                            },
                            Err(e) => rep.problems.push(e.to_string()),
                        }
                    }
                },
                Err(e) => rep.problems.push(e.to_string()),
            }
            if n != seg.records {
                rep.problems.push(format!(
                    "{}: {} records, manifest says {}",
                    seg.path, n, seg.records
                ));
            }
            rep.records += n;
        }
        let total: u64 = self.manifest.segments.iter().map(|s| s.records).sum();
        if total != self.manifest.record_count {
            rep.problems.push(format!(
                "manifest record_count {} != sum of segments {total}",
                self.manifest.record_count
            ));
        }
        let refs: std::collections::BTreeSet<String> =
            self.manifest.blob_refs.iter().cloned().collect();
        if refs != fetched {
            rep.problems.push(format!(
                "blob_refs ({}) differ from the blob.fetched records in this bundle ({})",
                refs.len(),
                fetched.len()
            ));
        }
        for sha in &self.manifest.blob_refs {
            if !blobs.contains(sha) {
                rep.problems.push(format!("missing blob {sha}"));
            } else if rehash_blobs {
                if let Err(e) = blobs.verify(sha) {
                    rep.problems.push(e.to_string());
                }
                rep.blobs += 1;
            }
        }
        rep
    }
}

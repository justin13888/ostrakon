//! Repository handle (FORMAT.md §2–3) and the staging journal.

use std::fs;
use std::fs::File;
use std::fs::OpenOptions;
use std::io::BufRead;
use std::io::BufReader;
use std::io::BufWriter;
use std::io::Write;
use std::path::Path;
use std::path::PathBuf;

use jiff::Timestamp;

use crate::Error;
use crate::FORMAT_SPEC;
use crate::FORMAT_VERSION;
use crate::Result;
use crate::blob::BlobStore;
use crate::bundle::Bundle;
use crate::bundle::BundleMeta;
use crate::bundle::BundleWriter;
use crate::envelope::Envelope;
use crate::manifest::RepoDescriptor;

/// An open repository: exclusively locked for writing, or read-only.
pub struct Repo {
    root: PathBuf,
    descriptor: RepoDescriptor,
    blobs: BlobStore,
    /// `None` = read-only: no lock taken, no writes allowed.
    _lock: Option<File>,
}

impl std::fmt::Debug for Repo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Repo")
            .field("root", &self.root)
            .finish_non_exhaustive()
    }
}

impl Repo {
    /// Open `root`, creating a new repository there if it has no `REPO.json`.
    pub fn open_or_init(root: impl AsRef<Path>) -> Result<Self> {
        let root = root.as_ref();
        if root.join("REPO.json").is_file() {
            Self::open(root)
        } else {
            Self::init(root)
        }
    }

    /// Create a new repository at `root` (which must not already be one).
    pub fn init(root: impl AsRef<Path>) -> Result<Self> {
        let root = root.as_ref();
        crate::bundle::create_dir_durable(root)?;
        let rp = root.join("REPO.json");
        if rp.exists() {
            return Err(Error::Invalid(format!("{} already exists", rp.display())));
        }
        let descriptor = RepoDescriptor {
            format: "ostrakon-repo".into(),
            format_version: FORMAT_VERSION,
            repo_id: ulid::Ulid::generate().to_string(),
            created_at: Timestamp::now(),
        };
        let json =
            serde_json::to_vec_pretty(&descriptor).map_err(|e| Error::json("REPO.json", e))?;
        atomic_write(&rp, &json)?;
        Self::open(root)
    }

    /// Open an existing repository for reading only, without the lock, so
    /// it can be viewed while another process writes. Sealed bundles and
    /// blobs are immutable once published; bundles are published by an
    /// atomic rename, so a reader never sees a partial one. Every write
    /// through this handle fails with [`Error::ReadOnly`].
    pub fn open_read_only(root: impl AsRef<Path>) -> Result<Self> {
        let root = root.as_ref().to_path_buf();
        let descriptor = Self::read_descriptor(&root)?;
        let blobs = BlobStore::open(root.join("blobs"))?;
        Ok(Self {
            root,
            descriptor,
            blobs,
            _lock: None,
        })
    }

    /// True if opened with [`Repo::open_read_only`].
    pub fn is_read_only(&self) -> bool {
        self._lock.is_none()
    }

    /// Fail with [`Error::ReadOnly`] on a read-only handle.
    pub fn ensure_writable(&self) -> Result<()> {
        if self.is_read_only() {
            Err(Error::ReadOnly)
        } else {
            Ok(())
        }
    }

    fn read_descriptor(root: &Path) -> Result<RepoDescriptor> {
        let rp = root.join("REPO.json");
        let bytes = fs::read(&rp).map_err(|e| Error::io(&rp, e))?;
        let descriptor: RepoDescriptor =
            serde_json::from_slice(&bytes).map_err(|e| Error::json("REPO.json", e))?;
        if descriptor.format != "ostrakon-repo" || descriptor.format_version != FORMAT_VERSION {
            return Err(Error::NotARepo(format!(
                "{} v{}",
                descriptor.format, descriptor.format_version
            )));
        }
        Ok(descriptor)
    }

    /// Open an existing repository.
    pub fn open(root: impl AsRef<Path>) -> Result<Self> {
        let root = root.as_ref().to_path_buf();
        let rp = root.join("REPO.json");
        let bytes = fs::read(&rp).map_err(|e| Error::io(&rp, e))?;
        let descriptor: RepoDescriptor =
            serde_json::from_slice(&bytes).map_err(|e| Error::json("REPO.json", e))?;
        if descriptor.format != "ostrakon-repo" || descriptor.format_version != FORMAT_VERSION {
            return Err(Error::NotARepo(format!(
                "{} v{}",
                descriptor.format, descriptor.format_version
            )));
        }
        let lock_path = root.join(".lock");
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&lock_path)
            .map_err(|e| Error::io(&lock_path, e))?;
        lock.try_lock()
            .map_err(|_| Error::Locked(lock_path.clone()))?;
        for d in ["bundles", "staging"] {
            let p = root.join(d);
            crate::bundle::create_dir_durable(&p)?;
        }
        // Write-once copy of the spec this tool implements; never overwrite
        // (an older tool must not replace a newer document).
        let spec = root.join(format!("FORMAT-v{FORMAT_VERSION}.md"));
        if !spec.exists() {
            atomic_write(&spec, FORMAT_SPEC.as_bytes())?;
        }
        let blobs = BlobStore::open(root.join("blobs"))?;
        let repo = Self {
            root,
            descriptor,
            blobs,
            _lock: Some(lock),
        };
        repo.clean_stale_tmp();
        Ok(repo)
    }

    fn clean_stale_tmp(&self) {
        if let Ok(rd) = fs::read_dir(self.bundles_dir()) {
            for e in rd.flatten() {
                if e.file_name().to_string_lossy().starts_with(".writing-") {
                    let _ = fs::remove_dir_all(e.path());
                }
            }
        }
        let _ = fs::remove_dir_all(self.blobs.root().join("tmp"));
    }

    /// Repository root.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// `REPO.json` contents.
    pub fn descriptor(&self) -> &RepoDescriptor {
        &self.descriptor
    }

    /// The blob store.
    pub fn blobs(&self) -> &BlobStore {
        &self.blobs
    }

    /// The `bundles/` directory.
    pub fn bundles_dir(&self) -> PathBuf {
        self.root.join("bundles")
    }

    /// The `staging/` directory.
    pub fn staging_dir(&self) -> PathBuf {
        self.root.join("staging")
    }

    /// The derived index path.
    pub fn index_path(&self) -> PathBuf {
        self.root.join("index.sqlite")
    }

    /// All sealed bundles this reader supports, ordered by `sealed_at` then id.
    /// Bundles of unknown versions are skipped (see [`Repo::bundle_scan`]).
    pub fn bundles(&self) -> Result<Vec<Bundle>> {
        Ok(self.bundle_scan()?.0)
    }

    /// Supported sealed bundles (ordered), plus descriptions of bundles that
    /// were skipped: unknown format version, or damaged/unreadable.
    pub fn bundle_scan(&self) -> Result<(Vec<Bundle>, Vec<String>)> {
        let dir = self.bundles_dir();
        let mut out = Vec::new();
        let mut skipped = Vec::new();
        for e in fs::read_dir(&dir).map_err(|e| Error::io(&dir, e))? {
            let e = e.map_err(|e| Error::io(&dir, e))?;
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') || !e.path().join("SHA256SUMS").is_file() {
                continue;
            }
            // A bundle this reader cannot use (unknown version, or damaged)
            // is skipped and reported, never fatal for the rest of the archive.
            match Bundle::open(e.path()) {
                Ok(b) => out.push(b),
                Err(Error::UnsupportedVersion(v)) => skipped.push(format!("{name}: {v}")),
                Err(e) => skipped.push(format!("{name}: unreadable: {e}")),
            }
        }
        out.sort_by(|a, b| {
            (a.manifest.sealed_at, &a.manifest.bundle_id)
                .cmp(&(b.manifest.sealed_at, &b.manifest.bundle_id))
        });
        Ok((out, skipped))
    }

    fn latest_bundle_ids(&self) -> Result<Vec<String>> {
        Ok(self
            .bundles()?
            .pop()
            .map(|b| vec![b.manifest.bundle_id])
            .unwrap_or_default())
    }

    /// Start writing a new bundle.
    pub fn begin_bundle(&self, meta: BundleMeta) -> Result<BundleWriter> {
        self.ensure_writable()?;
        let parents = self.latest_bundle_ids()?;
        BundleWriter::create(
            &self.bundles_dir(),
            meta,
            self.descriptor.repo_id.clone(),
            parents,
            None,
        )
    }

    /// Start writing a new bundle with a custom segment size (tests).
    pub fn begin_bundle_with_segment_size(
        &self,
        meta: BundleMeta,
        max_segment_bytes: u64,
    ) -> Result<BundleWriter> {
        self.ensure_writable()?;
        let parents = self.latest_bundle_ids()?;
        BundleWriter::create(
            &self.bundles_dir(),
            meta,
            self.descriptor.repo_id.clone(),
            parents,
            Some(max_segment_bytes),
        )
    }
}

/// Write `bytes` to `path` atomically (temp file, fsync, rename).
pub fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    let tmp = path.with_extension("ostrakon-tmp");
    {
        let mut f = File::create(&tmp).map_err(|e| Error::io(&tmp, e))?;
        f.write_all(bytes).map_err(|e| Error::io(&tmp, e))?;
        f.sync_all().map_err(|e| Error::io(&tmp, e))?;
    }
    fs::rename(&tmp, path).map_err(|e| Error::io(path, e))?;
    if let Some(parent) = path.parent() {
        crate::bundle::sync_dir(parent)?;
    }
    Ok(())
}

/// An append-only, uncompressed JSONL journal of unsealed records in `staging/`.
pub struct Journal {
    path: PathBuf,
    w: BufWriter<File>,
}

impl Journal {
    /// Create a new journal file in `staging_dir`.
    pub fn create(staging_dir: &Path) -> Result<Self> {
        let path = staging_dir.join(format!("{}.jsonl", ulid::Ulid::generate()));
        let f = File::create_new(&path).map_err(|e| Error::io(&path, e))?;
        // Make the new file's directory entry durable, so records synced into
        // it (e.g. a delete intent) survive power loss.
        crate::bundle::sync_dir(staging_dir)?;
        Ok(Self {
            path,
            w: BufWriter::new(f),
        })
    }

    /// Path of this journal.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Append a record (buffered; call [`Journal::sync`] at checkpoints).
    pub fn append(&mut self, env: &Envelope) -> Result<()> {
        let line = env.to_line()?;
        self.w
            .write_all(line.as_bytes())
            .map_err(|e| Error::io(&self.path, e))?;
        self.w
            .write_all(b"\n")
            .map_err(|e| Error::io(&self.path, e))
    }

    /// Flush and fsync.
    pub fn sync(&mut self) -> Result<()> {
        self.w.flush().map_err(|e| Error::io(&self.path, e))?;
        self.w
            .get_ref()
            .sync_data()
            .map_err(|e| Error::io(&self.path, e))
    }
}

impl Drop for Journal {
    fn drop(&mut self) {
        let _ = self.sync();
    }
}

/// Stream a journal's records. A malformed *final* line (a write cut short
/// by a crash) ends the stream silently; a malformed line anywhere else is
/// an error, after which the stream ends (never repeats). A well-formed
/// record this reader does not understand yields
/// [`Error::UnsupportedVersion`] and the stream continues.
pub fn journal_records(path: &Path) -> Result<impl Iterator<Item = Result<Envelope>> + use<>> {
    let f = File::open(path).map_err(|e| Error::io(path, e))?;
    let mut lines = BufReader::new(f).lines().enumerate().peekable();
    let path = path.to_path_buf();
    let mut done = false;
    Ok(std::iter::from_fn(move || {
        if done {
            return None;
        }
        loop {
            let (i, line) = lines.next()?;
            let line = match line {
                Ok(l) => l,
                Err(e) => {
                    done = true;
                    return Some(Err(Error::io(&path, e)));
                },
            };
            if line.is_empty() {
                continue;
            }
            return match Envelope::from_line(&line) {
                Ok(env) => Some(Ok(env)),
                // Well-formed but not understood: report, keep reading.
                Err(e @ Error::UnsupportedVersion(_)) => Some(Err(e)),
                Err(_) if lines.peek().is_none() => {
                    done = true;
                    None
                },
                Err(e) => {
                    done = true;
                    Some(Err(Error::Integrity(format!(
                        "{}:{}: {e}",
                        path.display(),
                        i + 1
                    ))))
                },
            };
        }
    }))
}

/// True if every record of the journal can be read and written back
/// unchanged (a crash-truncated final line is fine). Staging must never be
/// rewritten from the index unless this holds for every old journal.
pub fn journal_fully_readable(path: &Path) -> Result<bool> {
    Ok(journal_records(path)?.all(|r| r.is_ok()))
}

/// Read a whole journal into memory (small journals / tests).
pub fn read_journal(path: &Path) -> Result<Vec<Envelope>> {
    journal_records(path)?.collect()
}

/// All journal files in `staging_dir`, oldest first.
pub fn list_journals(staging_dir: &Path) -> Result<Vec<PathBuf>> {
    let mut out: Vec<PathBuf> = fs::read_dir(staging_dir)
        .map_err(|e| Error::io(staging_dir, e))?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "jsonl"))
        .collect();
    out.sort();
    Ok(out)
}

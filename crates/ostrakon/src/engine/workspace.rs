//! Repository + index + staging, opened together.

use std::path::Path;
use std::sync::Arc;

use anyhow::Context;
use ostrakon_discord::Snowflake;
use ostrakon_discord::capture::CaptureError;
use ostrakon_discord::capture::Sink;
use ostrakon_format::envelope::Envelope;
use ostrakon_format::repo::Journal;
use ostrakon_format::repo::Repo;
use ostrakon_format::repo::journal_records;
use ostrakon_format::repo::list_journals;
use ostrakon_index::Index;

/// An open archive.
pub struct Workspace {
    /// The repository (shared with worker threads).
    pub repo: Arc<Repo>,
    /// This thread's index connection.
    pub index: Index,
}

/// What `reindex` saw.
#[derive(Debug, Default)]
pub struct ReindexReport {
    /// Bundles read.
    pub bundles: u64,
    /// Sealed records ingested.
    pub sealed: u64,
    /// Staged records ingested.
    pub staged: u64,
    /// Bundles and records skipped because their version is unknown to this
    /// tool (a newer ostrakon wrote them); reported, never an error.
    pub unsupported: Vec<String>,
}

impl Workspace {
    /// Open (creating if needed) the archive at `root`.
    pub fn open(root: &Path) -> anyhow::Result<Self> {
        let repo = Repo::open_or_init(root)
            .with_context(|| format!("opening archive at {}", root.display()))?;
        let (index, rebuild) = Index::open(&repo.index_path())?;
        let mut ws = Self {
            repo: Arc::new(repo),
            index,
        };
        if rebuild {
            ws.reindex()?;
        } else {
            ws.ingest_unknown_bundles()?;
        }
        // An archive restored without its index: the bundles name the account.
        if ws.me()?.is_none()
            && let Some(id) = ws
                .repo
                .bundles()?
                .into_iter()
                .rev()
                .find_map(|b| b.manifest.account_id)
        {
            ws.index.set_meta("account_id", &id)?;
        }
        Ok(ws)
    }

    /// Open the archive read-only, for viewing while another process holds
    /// the write lock. Nothing can be written through the result.
    pub fn open_read_only(root: &Path) -> anyhow::Result<Self> {
        let repo = Repo::open_read_only(root)
            .with_context(|| format!("opening archive at {}", root.display()))?;
        let index = Index::open_read_only(&repo.index_path()).context(
            "the index is being rebuilt by the other process; try again when it finishes",
        )?;
        Ok(Self {
            repo: Arc::new(repo),
            index,
        })
    }

    /// True if opened with [`Workspace::open_read_only`].
    pub fn read_only(&self) -> bool {
        self.repo.is_read_only()
    }

    /// Ingest bundles the index has never seen: one published by a commit
    /// that crashed before marking its records sealed, or one copied in from
    /// another machine. Without this the next commit would seal the same
    /// records again.
    fn ingest_unknown_bundles(&mut self) -> anyhow::Result<()> {
        let known = self.index.known_bundle_ids()?;
        let (bundles, _) = self.repo.bundle_scan()?;
        let new: Vec<_> = bundles
            .into_iter()
            .filter(|b| !known.contains(&b.manifest.bundle_id))
            .collect();
        if new.is_empty() {
            return Ok(());
        }
        self.index.tx(|ix| {
            for b in &new {
                for env in b.records() {
                    match env {
                        Ok(env) => {
                            ix.ingest(&env, true, Some(&b.manifest.bundle_id))?;
                        },
                        Err(e) => tracing::warn!(
                            bundle = %b.manifest.bundle_id, error = %e,
                            "record not indexed; run `verify`"
                        ),
                    }
                }
            }
            Ok(())
        })?;
        Ok(())
    }

    /// Another index connection to the same database (for worker threads).
    pub fn second_handle(&self) -> anyhow::Result<Self> {
        let index = if self.read_only() {
            Index::open_read_only(&self.repo.index_path())?
        } else {
            Index::open(&self.repo.index_path())?.0
        };
        Ok(Self {
            repo: self.repo.clone(),
            index,
        })
    }

    /// The archiving account, once discovered.
    pub fn me(&self) -> anyhow::Result<Option<Snowflake>> {
        Ok(self.index.meta("account_id")?.and_then(|s| s.parse().ok()))
    }

    /// Rebuild derived index tables from bundles and staging journals.
    pub fn reindex(&mut self) -> anyhow::Result<ReindexReport> {
        let mut rep = ReindexReport::default();
        let (bundles, skipped) = self.repo.bundle_scan()?;
        rep.unsupported = skipped;
        let journals = list_journals(&self.repo.staging_dir())?;
        self.index.tx(|ix| {
            ix.clear_derived()?;
            for b in &bundles {
                rep.bundles += 1;
                for env in b.records() {
                    let env = match env {
                        Ok(e) => e,
                        Err(ostrakon_format::Error::UnsupportedVersion(v)) => {
                            rep.unsupported
                                .push(format!("{}: {v}", b.manifest.bundle_id));
                            continue;
                        },
                        Err(e) => {
                            rep.unsupported
                                .push(format!("{}: unreadable record: {e}", b.manifest.bundle_id));
                            continue;
                        },
                    };
                    ix.ingest(&env, true, Some(&b.manifest.bundle_id))?;
                    rep.sealed += 1;
                }
            }
            for j in &journals {
                for env in journal_records(j)? {
                    let env = match env {
                        Ok(e) => e,
                        Err(e) => {
                            rep.unsupported
                                .push(format!("staging {}: {e}", j.display()));
                            continue;
                        },
                    };
                    ix.ingest(&env, false, None)?;
                    rep.staged += 1;
                }
            }
            Ok(())
        })?;
        Ok(rep)
    }

    /// A sink that journals and indexes captured records.
    pub fn sink(&self) -> anyhow::Result<StagingSink<'_>> {
        self.repo.ensure_writable()?;
        Ok(StagingSink {
            journal: Journal::create(&self.repo.staging_dir())?,
            index: &self.index,
            in_tx: false,
            since_sync: 0,
            emitted: 0,
            new: 0,
        })
    }
}

/// Staging sink: new identities are appended to a journal and ingested
/// (unsealed). Work is grouped into transactions committed at checkpoints.
pub struct StagingSink<'a> {
    journal: Journal,
    index: &'a Index,
    in_tx: bool,
    since_sync: u64,
    /// Records emitted.
    pub emitted: u64,
    /// Records that were new.
    pub new: u64,
}

impl StagingSink<'_> {
    /// Commit the open transaction and fsync the journal.
    pub fn checkpoint(&mut self) -> anyhow::Result<()> {
        self.journal.sync()?;
        if self.in_tx {
            self.index.conn().execute_batch("COMMIT")?;
            self.in_tx = false;
        }
        self.since_sync = 0;
        Ok(())
    }

    /// The index this sink writes to.
    pub fn index(&self) -> &Index {
        self.index
    }
}

impl Drop for StagingSink<'_> {
    fn drop(&mut self) {
        let _ = self.checkpoint();
        if self.new == 0 {
            let _ = std::fs::remove_file(self.journal.path());
        }
    }
}

impl Sink for StagingSink<'_> {
    fn emit(&mut self, env: Envelope) -> Result<(), CaptureError> {
        if !self.in_tx {
            self.index
                .conn()
                .execute_batch("BEGIN")
                .map_err(|e| CaptureError::Sink(e.to_string()))?;
            self.in_tx = true;
        }
        self.emitted += 1;
        let r = self
            .index
            .ingest(&env, false, None)
            .map_err(|e| CaptureError::Sink(e.to_string()))?;
        if r.new {
            self.journal.append(&env)?;
            self.new += 1;
            self.since_sync += 1;
        }
        if self.since_sync >= 500 {
            self.checkpoint()
                .map_err(|e| CaptureError::Sink(e.to_string()))?;
        }
        Ok(())
    }

    fn blob_known(&self, url_key: &str) -> bool {
        matches!(self.index.blob_by_key(url_key), Ok(Some(_)))
    }
}

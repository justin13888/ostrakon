//! Content-addressed blob store (FORMAT.md §6).

use std::fs;
use std::fs::File;
use std::io::Read;
use std::io::Write;
use std::path::Path;
use std::path::PathBuf;

use sha2::Digest;
use sha2::Sha256;

use crate::Error;
use crate::Result;
use crate::sha::is_sha256_hex;
use crate::sha::sha256_reader;

/// A stored blob.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredBlob {
    /// Hex SHA-256.
    pub sha256: String,
    /// Size in bytes.
    pub size: u64,
    /// True if the blob was already present.
    pub existed: bool,
}

/// The `blobs/` directory.
#[derive(Debug, Clone)]
pub struct BlobStore {
    root: PathBuf,
}

impl BlobStore {
    /// Open (and create) the store at `root` (the `blobs` directory).
    pub fn open(root: impl Into<PathBuf>) -> Result<Self> {
        let root = root.into();
        crate::bundle::create_dir_durable(&root.join("sha256"))?;
        Ok(Self { root })
    }

    /// The store at `root` as it is, creating nothing (read-only use).
    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// Path where blob `sha256` lives (whether or not it exists).
    pub fn path(&self, sha256: &str) -> PathBuf {
        let (a, b) = (
            &sha256[..2.min(sha256.len())],
            &sha256[2.min(sha256.len())..4.min(sha256.len())],
        );
        self.root.join("sha256").join(a).join(b).join(sha256)
    }

    /// True if the blob exists.
    pub fn contains(&self, sha256: &str) -> bool {
        is_sha256_hex(sha256) && self.path(sha256).is_file()
    }

    /// Store everything readable from `r`, streaming through a temporary file.
    pub fn put_reader(&self, mut r: impl Read) -> Result<StoredBlob> {
        let tmp_dir = self.root.join("tmp");
        fs::create_dir_all(&tmp_dir).map_err(|e| Error::io(&tmp_dir, e))?;
        let tmp_path = tmp_dir.join(format!("{}.part", ulid::Ulid::generate()));
        let mut tmp = File::create_new(&tmp_path).map_err(|e| Error::io(&tmp_path, e))?;
        let mut hasher = Sha256::new();
        let mut buf = vec![0u8; 1 << 16];
        let mut size = 0u64;
        let res: std::io::Result<()> = (|| {
            loop {
                let n = r.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                hasher.update(&buf[..n]);
                tmp.write_all(&buf[..n])?;
                size += n as u64;
            }
            tmp.sync_all()
        })();
        if let Err(e) = res {
            let _ = fs::remove_file(&tmp_path);
            return Err(Error::io(&tmp_path, e));
        }
        drop(tmp);
        let sha256 = hex::encode(hasher.finalize());
        let dest = self.path(&sha256);
        if dest.is_file() {
            let _ = fs::remove_file(&tmp_path);
            return Ok(StoredBlob {
                sha256,
                size,
                existed: true,
            });
        }
        if let Some(parent) = dest.parent() {
            crate::bundle::create_dir_durable(parent)?;
        }
        fs::rename(&tmp_path, &dest).map_err(|e| Error::io(&dest, e))?;
        if let Some(parent) = dest.parent() {
            crate::bundle::sync_dir(parent)?;
        }
        Ok(StoredBlob {
            sha256,
            size,
            existed: false,
        })
    }

    /// Store `bytes`.
    pub fn put_bytes(&self, bytes: &[u8]) -> Result<StoredBlob> {
        self.put_reader(bytes)
    }

    /// Re-hash a stored blob and confirm it matches its name.
    pub fn verify(&self, sha256: &str) -> Result<()> {
        let p = self.path(sha256);
        let f = File::open(&p).map_err(|e| Error::io(&p, e))?;
        let (actual, _) = sha256_reader(f).map_err(|e| Error::io(&p, e))?;
        if actual == sha256 {
            Ok(())
        } else {
            Err(Error::Integrity(format!(
                "blob {sha256} hashes to {actual}"
            )))
        }
    }

    /// Root directory.
    pub fn root(&self) -> &Path {
        &self.root
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn put_is_idempotent_and_verifiable() -> Result<()> {
        let dir = tempfile::tempdir().map_err(|e| Error::io("tmp", e))?;
        let store = BlobStore::open(dir.path().join("blobs"))?;
        let a = store.put_bytes(b"hello")?;
        assert!(!a.existed);
        assert_eq!(
            a.sha256,
            "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
        );
        let b = store.put_bytes(b"hello")?;
        assert!(b.existed);
        store.verify(&a.sha256)?;
        assert!(store.contains(&a.sha256));
        Ok(())
    }
}

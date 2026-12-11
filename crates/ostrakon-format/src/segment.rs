//! Record segments: Zstandard-compressed JSON Lines, rolled at a size limit.

use std::fs::File;
use std::io::BufRead;
use std::io::BufReader;
use std::io::BufWriter;
use std::io::Write;
use std::path::Path;
use std::path::PathBuf;

use crate::Error;
use crate::Result;
use crate::envelope::Envelope;
use crate::manifest::SegmentInfo;
use crate::sha::sha256_reader;

/// Default uncompressed size at which a new segment is started (64 MiB).
pub const DEFAULT_SEGMENT_BYTES: u64 = 64 << 20;

/// zstd level used for segments: good ratio, fast enough for interactive use.
const ZSTD_LEVEL: i32 = 9;

struct Open {
    path: PathBuf,
    enc: zstd::Encoder<'static, BufWriter<File>>,
    uncompressed: u64,
    records: u64,
}

/// Writes envelopes into numbered segment files in `dir`.
pub struct SegmentWriter {
    dir: PathBuf,
    max_bytes: u64,
    next_index: u32,
    open: Option<Open>,
    done: Vec<SegmentInfo>,
}

/// Name of segment number `i`.
pub fn segment_name(i: u32) -> String {
    format!("records-{i:05}.jsonl.zst")
}

impl SegmentWriter {
    /// Create a writer that rolls segments at `max_bytes` of uncompressed data.
    pub fn new(dir: impl Into<PathBuf>, max_bytes: u64) -> Self {
        Self {
            dir: dir.into(),
            max_bytes: max_bytes.max(1),
            next_index: 0,
            open: None,
            done: Vec::new(),
        }
    }

    /// Append one record.
    pub fn write(&mut self, env: &Envelope) -> Result<()> {
        let mut line = env.to_line()?;
        line.push('\n');
        if self.open.as_ref().is_some_and(|o| {
            o.uncompressed > 0 && o.uncompressed + line.len() as u64 > self.max_bytes
        }) {
            self.close_current()?;
        }
        if self.open.is_none() {
            let path = self.dir.join(segment_name(self.next_index));
            self.next_index += 1;
            let file = File::create_new(&path).map_err(|e| Error::io(&path, e))?;
            let mut enc = zstd::Encoder::new(BufWriter::new(file), ZSTD_LEVEL)
                .map_err(|e| Error::io(&path, e))?;
            enc.include_checksum(true)
                .map_err(|e| Error::io(&path, e))?;
            self.open = Some(Open {
                path,
                enc,
                uncompressed: 0,
                records: 0,
            });
        }
        if let Some(o) = self.open.as_mut() {
            o.enc
                .write_all(line.as_bytes())
                .map_err(|e| Error::io(&o.path, e))?;
            o.uncompressed += line.len() as u64;
            o.records += 1;
        }
        Ok(())
    }

    fn close_current(&mut self) -> Result<()> {
        if let Some(o) = self.open.take() {
            let mut w = o.enc.finish().map_err(|e| Error::io(&o.path, e))?;
            w.flush().map_err(|e| Error::io(&o.path, e))?;
            let file = w
                .into_inner()
                .map_err(|e| Error::io(&o.path, e.into_error()))?;
            file.sync_all().map_err(|e| Error::io(&o.path, e))?;
            let rf = File::open(&o.path).map_err(|e| Error::io(&o.path, e))?;
            let (sha256, bytes) = sha256_reader(rf).map_err(|e| Error::io(&o.path, e))?;
            let path = o
                .path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            self.done.push(SegmentInfo {
                path,
                sha256,
                records: o.records,
                bytes,
            });
        }
        Ok(())
    }

    /// Finish all segments and return their descriptions.
    pub fn finish(mut self) -> Result<Vec<SegmentInfo>> {
        self.close_current()?;
        Ok(self.done)
    }
}

/// Iterate the records of a segment file. Records of an unknown envelope
/// version are yielded as [`Error::UnsupportedVersion`] and reading continues.
///
/// The iterator ends after the first error: `BufRead::lines` repeats an I/O
/// error forever (it does not advance past corrupt data), so continuing would
/// spin and, for callers that collect errors, grow memory without bound.
pub fn read_segment(path: &Path) -> Result<impl Iterator<Item = Result<Envelope>> + use<>> {
    let file = File::open(path).map_err(|e| Error::io(path, e))?;
    let dec = zstd::Decoder::new(file).map_err(|e| Error::io(path, e))?;
    let mut lines = BufReader::new(dec).lines().enumerate();
    let path = path.to_path_buf();
    let mut failed = false;
    Ok(std::iter::from_fn(move || {
        if failed {
            return None;
        }
        loop {
            let (i, line) = lines.next()?;
            let item = match line {
                Ok(l) if l.is_empty() => continue,
                Ok(l) => Envelope::from_line(&l).map_err(|e| match e {
                    Error::UnsupportedVersion(v) => {
                        Error::UnsupportedVersion(format!("{}:{}: {v}", path.display(), i + 1))
                    },
                    e => Error::Integrity(format!("{}:{}: {e}", path.display(), i + 1)),
                }),
                Err(e) => Err(Error::io(&path, e)),
            };
            // A record of an unknown version is well-formed: report it and go on.
            failed = item.is_err() && !matches!(item, Err(Error::UnsupportedVersion(_)));
            return Some(item);
        }
    }))
}

//! Derived exports (flat message table) — never the archival copy.

use std::fs::File;
use std::io::BufWriter;
use std::io::Write;
use std::path::Path;

use ostrakon_index::MessageFilter;
use serde::Serialize;

use super::Workspace;

/// One flat message row.
#[derive(Debug, Serialize)]
pub struct FlatMessage {
    /// Id.
    pub id: String,
    /// Channel.
    pub channel_id: String,
    /// Author id.
    pub author_id: String,
    /// Author name.
    pub author: String,
    /// Timestamp.
    pub timestamp: String,
    /// Type.
    pub kind: u8,
    /// Text.
    pub content: String,
    /// Edited.
    pub edited: bool,
    /// Revisions captured.
    pub revisions: u32,
    /// Archived (sealed).
    pub archived: bool,
    /// Deletion state.
    pub deletion: Option<String>,
    /// Media sha256 list.
    pub media: Vec<String>,
}

fn rows(
    ws: &Workspace,
    archived_only: bool,
    mut f: impl FnMut(FlatMessage) -> anyhow::Result<()>,
) -> anyhow::Result<u64> {
    let filter = MessageFilter {
        sealed: archived_only,
        ..Default::default()
    };
    let mut before = None;
    let mut n = 0;
    loop {
        let page = ws.index.messages_before(before, &filter, 5000)?;
        let Some(last) = page.last() else { break };
        before = Some(last.id);
        for m in page {
            let media = ws
                .index
                .message_blobs(m.id)?
                .into_iter()
                .filter(|b| b.role != "avatar")
                .filter_map(|b| b.sha256)
                .collect();
            f(FlatMessage {
                id: m.id.to_string(),
                channel_id: m.channel_id.to_string(),
                author_id: m.author_id.to_string(),
                author: m.author_name,
                timestamp: m.ts,
                kind: m.kind,
                content: m.content,
                edited: m.edited,
                revisions: m.revisions,
                archived: m.sealed_any,
                deletion: m.deletion,
                media,
            })?;
            n += 1;
        }
    }
    Ok(n)
}

/// Export the current view of messages as JSON Lines.
pub fn export_jsonl(ws: &Workspace, out: &Path, archived_only: bool) -> anyhow::Result<u64> {
    let mut w = BufWriter::new(File::create(out)?);
    let n = rows(ws, archived_only, |r| {
        serde_json::to_writer(&mut w, &r)?;
        w.write_all(b"\n")?;
        Ok(())
    })?;
    w.flush()?;
    Ok(n)
}

/// Export the current view of messages as Parquet (zstd).
#[cfg(feature = "parquet")]
pub fn export_parquet(ws: &Workspace, out: &Path, archived_only: bool) -> anyhow::Result<u64> {
    use std::sync::Arc;

    use arrow::array::ArrayRef;
    use arrow::array::BooleanArray;
    use arrow::array::ListBuilder;
    use arrow::array::StringArray;
    use arrow::array::StringBuilder;
    use arrow::array::UInt8Array;
    use arrow::array::UInt32Array;
    use arrow::record_batch::RecordBatch;
    use parquet::arrow::ArrowWriter;
    use parquet::basic::Compression;
    use parquet::basic::ZstdLevel;
    use parquet::file::properties::WriterProperties;

    fn batch(all: &[FlatMessage]) -> anyhow::Result<RecordBatch> {
        let s = |f: &dyn Fn(&FlatMessage) -> String| -> ArrayRef {
            Arc::new(StringArray::from(all.iter().map(f).collect::<Vec<_>>()))
        };
        let mut media = ListBuilder::new(StringBuilder::new());
        for r in all {
            for m in &r.media {
                media.values().append_value(m);
            }
            media.append(true);
        }
        Ok(RecordBatch::try_from_iter_with_nullable(vec![
            ("id", s(&|r| r.id.clone()), false),
            ("channel_id", s(&|r| r.channel_id.clone()), false),
            ("author_id", s(&|r| r.author_id.clone()), false),
            ("author", s(&|r| r.author.clone()), false),
            ("timestamp", s(&|r| r.timestamp.clone()), false),
            (
                "kind",
                Arc::new(UInt8Array::from(
                    all.iter().map(|r| r.kind).collect::<Vec<_>>(),
                )) as ArrayRef,
                false,
            ),
            ("content", s(&|r| r.content.clone()), false),
            (
                "edited",
                Arc::new(BooleanArray::from(
                    all.iter().map(|r| r.edited).collect::<Vec<_>>(),
                )) as ArrayRef,
                false,
            ),
            (
                "revisions",
                Arc::new(UInt32Array::from(
                    all.iter().map(|r| r.revisions).collect::<Vec<_>>(),
                )) as ArrayRef,
                false,
            ),
            (
                "archived",
                Arc::new(BooleanArray::from(
                    all.iter().map(|r| r.archived).collect::<Vec<_>>(),
                )) as ArrayRef,
                false,
            ),
            (
                "deletion",
                Arc::new(StringArray::from(
                    all.iter().map(|r| r.deletion.clone()).collect::<Vec<_>>(),
                )) as ArrayRef,
                true,
            ),
            ("media_sha256", Arc::new(media.finish()) as ArrayRef, false),
        ])?)
    }

    const BATCH: usize = 50_000;
    let props = WriterProperties::builder()
        .set_compression(Compression::ZSTD(ZstdLevel::try_new(9)?))
        .build();
    let schema = batch(&[])?.schema();
    let mut w = ArrowWriter::try_new(File::create(out)?, schema, Some(props))?;
    let mut buf = Vec::with_capacity(BATCH);
    let n = rows(ws, archived_only, |r| {
        buf.push(r);
        if buf.len() >= BATCH {
            w.write(&batch(&buf)?)?;
            buf.clear();
        }
        Ok(())
    })?;
    if !buf.is_empty() {
        w.write(&batch(&buf)?)?;
    }
    w.close()?;
    Ok(n)
}

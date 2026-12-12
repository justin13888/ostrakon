//! Errata: known defects in records that are already sealed. Bundles are
//! never edited, so a correction is a new `note.erratum` record (FORMAT.md
//! §5.1) that is sealed with the next commit.

use jiff::Timestamp;
use ostrakon_discord::capture::Sink;
use ostrakon_discord::profile::DiscordNormalizer;
use ostrakon_format::envelope::Envelope;
use serde::Serialize;
use serde_json::json;

use super::Workspace;
use super::tool_id;

/// One erratum.
#[derive(Debug, Clone, Serialize)]
pub struct Erratum {
    /// Unique id of this note.
    pub event_id: String,
    /// The affected sealed bundle.
    pub bundle_id: String,
    /// Affected record type.
    pub record_type: String,
    /// Affected `source.representation`.
    pub representation: String,
    /// Affected envelope paths, e.g. `source.path`.
    pub fields: Vec<String>,
    /// What is wrong, in words.
    pub description: String,
    /// The build that fixed it.
    pub fixed_in: String,
}

/// Stage an erratum about `bundle_id` (which must exist) under `slug`.
pub fn record(
    ws: &Workspace,
    bundle_id: &str,
    slug: &str,
    record_type: &str,
    representation: &str,
    fields: Vec<String>,
    description: &str,
) -> anyhow::Result<()> {
    let (bundles, _) = ws.repo.bundle_scan()?;
    if !bundles.iter().any(|b| b.manifest.bundle_id == bundle_id) {
        anyhow::bail!("no sealed bundle {bundle_id}");
    }
    let e = Erratum {
        event_id: ulid::Ulid::generate().to_string(),
        bundle_id: bundle_id.to_owned(),
        record_type: record_type.to_owned(),
        representation: representation.to_owned(),
        fields,
        description: description.to_owned(),
        fixed_in: tool_id(),
    };
    let mut source =
        json!({"method": "-", "route": "-", "representation": "full", "tool": tool_id()});
    if let Some(a) = ws.me()? {
        source["account"] = json!(a.to_string());
    }
    let env = Envelope::from_value(
        &DiscordNormalizer,
        "note.erratum",
        format!("erratum:{bundle_id}:{slug}"),
        Timestamp::now(),
        source,
        &e,
    )?;
    let mut sink = ws.sink()?;
    sink.emit(env)?;
    sink.checkpoint()?;
    Ok(())
}

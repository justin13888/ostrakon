//! Bundle manifest (FORMAT.md §4.1) and repository descriptor (§3).

use std::collections::BTreeSet;

use jiff::Timestamp;
use serde::Deserialize;
use serde::Serialize;

/// `REPO.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepoDescriptor {
    /// Always `ostrakon-repo`.
    pub format: String,
    /// Format version.
    pub format_version: u32,
    /// Repository ULID.
    pub repo_id: String,
    /// Creation time.
    #[serde(with = "crate::envelope::fixed_ts")]
    pub created_at: Timestamp,
}

/// Tool provenance.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ToolInfo {
    /// Tool name.
    pub name: String,
    /// Tool version.
    pub version: String,
    /// Source commit, if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
}

/// One segment entry.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SegmentInfo {
    /// File name relative to the bundle directory.
    pub path: String,
    /// SHA-256 of the compressed file.
    pub sha256: String,
    /// Number of records.
    pub records: u64,
    /// Compressed size in bytes.
    pub bytes: u64,
}

/// `manifest.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Manifest {
    /// Always `ostrakon-bundle`.
    pub format: String,
    /// Format version.
    pub format_version: u32,
    /// Bundle ULID.
    pub bundle_id: String,
    /// `repo_id` of the repository the bundle was sealed in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_id: Option<String>,
    /// SHA-256 of the `FORMAT.md` copy inside the bundle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spec_sha256: Option<String>,
    /// When writing started.
    #[serde(with = "crate::envelope::fixed_ts")]
    pub created_at: Timestamp,
    /// When the bundle was sealed.
    #[serde(with = "crate::envelope::fixed_ts")]
    pub sealed_at: Timestamp,
    /// Writing tool.
    pub tool: ToolInfo,
    /// Platform name, e.g. `discord`.
    pub platform: String,
    /// Platform profile, e.g. `discord-v1`.
    pub profile: String,
    /// Capturing account id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    /// Free text.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
    /// The most recently sealed bundle(s) of the repository at seal time.
    #[serde(default)]
    pub parents: Vec<String>,
    /// Segments in order.
    pub segments: Vec<SegmentInfo>,
    /// Total records.
    pub record_count: u64,
    /// Referenced blobs.
    #[serde(default)]
    pub blob_refs: BTreeSet<String>,
}

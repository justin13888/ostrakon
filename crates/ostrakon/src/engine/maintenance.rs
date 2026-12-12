//! Verify, garbage-collect, pack, and import helpers.

use std::collections::HashSet;
use std::fs::File;
use std::path::Path;

use ostrakon_discord::Snowflake;
use ostrakon_discord::client::Client;

use super::Reporter;
use super::Workspace;

/// Verify every bundle (checksums, record hashes, blob presence, optionally
/// blob contents). Returns the list of problems.
pub fn verify(
    ws: &Workspace,
    rehash_blobs: bool,
    rep: &dyn Reporter,
) -> anyhow::Result<Vec<String>> {
    let (bundles, skipped) = ws.repo.bundle_scan()?;
    let mut problems: Vec<String> = skipped
        .into_iter()
        .map(|v| format!("not verified (written by a newer format; upgrade ostrakon): {v}"))
        .collect();
    let total = bundles.len() as u64;
    for (i, b) in bundles.iter().enumerate() {
        let r = b.verify(ws.repo.blobs(), rehash_blobs);
        rep.progress("bundles verified", i as u64 + 1, Some(total));
        problems.extend(
            r.problems
                .into_iter()
                .map(|p| format!("{}: {p}", b.manifest.bundle_id)),
        );
    }
    Ok(problems)
}

/// Refuse operations that need to understand every bundle.
fn require_all_bundles_supported(ws: &Workspace, what: &str) -> anyhow::Result<()> {
    let (_, skipped) = ws.repo.bundle_scan()?;
    if let Some(v) = skipped.first() {
        anyhow::bail!(
            "refusing to {what}: {} bundle(s) use a format this ostrakon does not know (e.g. {v}); upgrade ostrakon",
            skipped.len()
        );
    }
    Ok(())
}

/// Blobs referenced by sealed bundles or by unsealed records.
fn referenced_blobs(ws: &Workspace) -> anyhow::Result<HashSet<String>> {
    require_all_bundles_supported(ws, "collect garbage")?;
    let mut keep: HashSet<String> = ws.index.all_blob_shas()?;
    for b in ws.repo.bundles()? {
        keep.extend(b.manifest.blob_refs.iter().cloned());
    }
    Ok(keep)
}

/// Remove blobs no record references. Returns (files, bytes) removed.
pub fn gc(ws: &Workspace, dry_run: bool) -> anyhow::Result<(u64, u64)> {
    let keep = referenced_blobs(ws)?;
    let root = ws.repo.blobs().root().join("sha256");
    let (mut files, mut bytes) = (0, 0);
    for a in std::fs::read_dir(&root)?.flatten() {
        for b in std::fs::read_dir(a.path())?.flatten() {
            for f in std::fs::read_dir(b.path())?.flatten() {
                let name = f.file_name().to_string_lossy().into_owned();
                if !keep.contains(&name) {
                    files += 1;
                    bytes += f.metadata().map(|m| m.len()).unwrap_or(0);
                    if !dry_run {
                        std::fs::remove_file(f.path())?;
                    }
                }
            }
        }
    }
    Ok((files, bytes))
}

/// Write a `.tar.zst` of the archival parts only: REPO.json, FORMAT-v*.md,
/// sealed bundles, and the blobs they reference.
pub fn pack(ws: &Workspace, out: &Path, rep: &dyn Reporter) -> anyhow::Result<u64> {
    require_all_bundles_supported(ws, "pack")?;
    let enc = zstd::Encoder::new(File::create(out)?, 19)?.auto_finish();
    let mut tar = tar::Builder::new(enc);
    tar.follow_symlinks(false);
    let root = ws.repo.root();
    tar.append_path_with_name(root.join("REPO.json"), "REPO.json")?;
    for e in std::fs::read_dir(root)?.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with("FORMAT") && name.ends_with(".md") {
            tar.append_path_with_name(e.path(), &name)?;
        }
    }
    let mut blobs = std::collections::BTreeSet::new();
    let mut n = 0;
    for b in ws.repo.bundles()? {
        let name = b
            .dir
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        tar.append_dir_all(format!("bundles/{name}"), &b.dir)?;
        blobs.extend(b.manifest.blob_refs.iter().cloned());
        n += 1;
    }
    let total = blobs.len() as u64;
    for (i, sha) in blobs.iter().enumerate() {
        let p = ws.repo.blobs().path(sha);
        let rel = p.strip_prefix(root)?.to_path_buf();
        tar.append_path_with_name(&p, rel)?;
        if i % 100 == 0 {
            rep.progress("blobs packed", i as u64 + 1, Some(total));
        }
    }
    tar.into_inner()?;
    Ok(n)
}

/// Read channel ids from an extracted Discord data package
/// (`messages/index.json`) and fetch any channel not yet known (e.g. closed
/// DMs). Messages from the package itself are not imported: the live API is
/// the source of truth.
pub fn import_package(
    ws: &Workspace,
    client: &Client,
    dir: &Path,
    rep: &dyn Reporter,
) -> anyhow::Result<u64> {
    let idx_path = dir.join("messages").join("index.json");
    let text = std::fs::read_to_string(&idx_path)
        .map_err(|e| anyhow::anyhow!("{}: {e}", idx_path.display()))?;
    let map: serde_json::Map<String, serde_json::Value> = serde_json::from_str(&text)?;
    let cap = super::capturer(ws, client, ws.repo.blobs())?;
    let mut sink = ws.sink()?;
    let mut n = 0;
    let ids: Vec<Snowflake> = map.keys().filter_map(|k| k.parse().ok()).collect();
    let total = ids.len() as u64;
    for (i, id) in ids.into_iter().enumerate() {
        if ws.index.channel_view(id)?.is_some() {
            continue;
        }
        match cap.channel(id, &mut sink) {
            Ok(_) => n += 1,
            Err(e) if !e.is_fatal() => rep.log(format!("channel {id}: {e}")),
            Err(e) => return Err(e.into()),
        }
        sink.checkpoint()?;
        rep.progress("package channels", i as u64 + 1, Some(total));
    }
    ws.index
        .set_meta("package_imported_at", &jiff::Timestamp::now().to_string())?;
    Ok(n)
}

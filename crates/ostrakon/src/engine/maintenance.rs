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

/// What `import-package` did.
#[derive(Debug, Default)]
pub struct PackageReport {
    /// DMs and group DMs listed in the package.
    pub conversations: u64,
    /// Server channels and threads in the package (out of scope, not requested).
    pub server_channels: u64,
    /// Conversations that were unknown and are now captured.
    pub discovered: u64,
    /// Conversations Discord no longer lets you read (recorded): (channel, HTTP status).
    pub refused: Vec<(Snowflake, u16)>,
    /// Lookups that failed for another reason; run again to retry them.
    pub failed: u64,
}

/// `observation.absent` reason for a data-package conversation that Discord
/// no longer lets the account read (e.g. a group DM it left).
pub const PACKAGE_REFUSED: &str = "listed in the data package, but Discord refused it";

/// The channels of an extracted data package: `(id, type)`, from every
/// `c<id>/channel.json` and from `index.json`. `type` is Discord's name
/// (`DM`, `GROUP_DM`, `GUILD_TEXT`, ...), `None` if the package has none.
/// Discord has named the directory both `messages` and `Messages`.
pub fn package_channels(
    dir: &Path,
) -> anyhow::Result<std::collections::BTreeMap<Snowflake, Option<String>>> {
    let messages = package_dir(dir, "messages")?;
    let mut out = std::collections::BTreeMap::new();
    let index = messages.join("index.json");
    let text =
        std::fs::read_to_string(&index).map_err(|e| anyhow::anyhow!("{}: {e}", index.display()))?;
    let map: serde_json::Map<String, serde_json::Value> =
        serde_json::from_str(&text).map_err(|e| anyhow::anyhow!("{}: {e}", index.display()))?;
    for k in map.keys() {
        let id = k
            .parse()
            .map_err(|_| anyhow::anyhow!("{}: bad channel id {k:?}", index.display()))?;
        out.insert(id, None);
    }
    for e in std::fs::read_dir(&messages)? {
        let p = e?.path().join("channel.json");
        if !p.is_file() {
            continue;
        }
        #[derive(serde::Deserialize)]
        struct Chan {
            id: Snowflake,
            #[serde(default, rename = "type")]
            kind: Option<serde_json::Value>,
        }
        let c: Chan = serde_json::from_str(&std::fs::read_to_string(&p)?)
            .map_err(|e| anyhow::anyhow!("{}: {e}", p.display()))?;
        let kind = c.kind.map(|k| match k {
            // Older packages carry the type number.
            serde_json::Value::Number(n) if n.as_u64() == Some(1) => "DM".to_owned(),
            serde_json::Value::Number(n) if n.as_u64() == Some(3) => "GROUP_DM".to_owned(),
            serde_json::Value::String(s) => s,
            n => format!("GUILD_{n}"),
        });
        out.insert(c.id, kind);
    }
    Ok(out)
}

/// A top-level directory of a data package, by case-insensitive name.
pub fn package_dir(dir: &Path, name: &str) -> anyhow::Result<std::path::PathBuf> {
    for e in std::fs::read_dir(dir).map_err(|e| anyhow::anyhow!("{}: {e}", dir.display()))? {
        let e = e?;
        if e.file_name().to_string_lossy().eq_ignore_ascii_case(name) && e.path().is_dir() {
            return Ok(e.path());
        }
    }
    anyhow::bail!(
        "{}: no {name:?} directory; give the directory the package was extracted to",
        dir.display()
    )
}

/// True unless the package says the channel belongs to a server.
pub fn package_kind_in_scope(kind: Option<&str>) -> bool {
    kind.is_none_or(|k| !(k.starts_with("GUILD_") || k.ends_with("_THREAD")))
}

/// Fetch every DM and group DM of an extracted Discord data package that is
/// not known yet (closed DMs, group DMs you left). A conversation Discord
/// refuses is recorded, never just logged. Server channels are not
/// requested. Messages from the package itself are not imported: the live
/// API is the source of truth. Resumable.
pub fn import_package(
    ws: &Workspace,
    client: &Client,
    dir: &Path,
    rep: &dyn Reporter,
) -> anyhow::Result<PackageReport> {
    let mut out = PackageReport::default();
    let mut ids = Vec::new();
    for (id, kind) in package_channels(dir)? {
        if package_kind_in_scope(kind.as_deref()) {
            ids.push(id);
        } else {
            out.server_channels += 1;
        }
    }
    out.conversations = ids.len() as u64;
    let cap = super::capturer(ws, client, ws.repo.blobs())?;
    let mut sink = ws.sink()?;
    let names: Vec<String> = ids.iter().map(ToString::to_string).collect();
    let mut job = super::job::Job::open(
        ws,
        "import-package",
        &serde_json::json!({"channels": names}),
        rep,
    )?;
    let route = "/channels/{channel_id}";
    let total = ids.len() as u64;
    for (i, id) in ids.iter().enumerate() {
        if job.is_done(&format!("c:{id}")) || ws.index.channel_view(*id)?.is_some() {
            continue;
        }
        match cap.channel(*id, &mut sink) {
            Ok(_) => out.discovered += 1,
            Err(ostrakon_discord::capture::CaptureError::Client(e))
                if matches!(e.status(), Some(400 | 403 | 404)) =>
            {
                rep.log(format!("channel {id}: {e}"));
                cap.emit_absent(
                    format!("discord:channel:{id}"),
                    route,
                    PACKAGE_REFUSED,
                    &e,
                    &mut sink,
                )?;
                out.refused.push((*id, e.status().unwrap_or(0)));
            },
            Err(e) if !e.is_fatal() => {
                rep.log(format!("channel {id}: {e}"));
                out.failed += 1;
                continue;
            },
            Err(e) => return Err(e.into()),
        }
        sink.checkpoint()?;
        job.mark([format!("c:{id}")])?;
        rep.progress("package conversations", i as u64 + 1, Some(total));
    }
    if out.failed == 0 {
        ws.index
            .set_meta("package_imported_at", &jiff::Timestamp::now().to_string())?;
        job.finish()?;
    } else {
        rep.log(format!(
            "{} lookups failed; run again to retry only those",
            out.failed
        ));
    }
    Ok(out)
}

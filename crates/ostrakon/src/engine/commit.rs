//! Seal selected staged data into a new immutable bundle.

use std::collections::HashSet;

use ostrakon_discord::capture::BlobFetched;
use ostrakon_discord::profile::PROFILE;
use ostrakon_format::bundle::BundleMeta;
use ostrakon_format::envelope::Envelope;
use ostrakon_format::manifest::ToolInfo;
use ostrakon_format::repo::Journal;
use ostrakon_format::repo::list_journals;
use ostrakon_index::Mark;

use super::Reporter;
use super::Workspace;

/// Commit result.
#[derive(Debug, Default)]
pub struct CommitReport {
    /// New bundle id (None = nothing new to seal).
    pub bundle_id: Option<String>,
    /// Records sealed.
    pub records: u64,
    /// Selected messages sealed.
    pub messages: u64,
    /// Selected messages whose media is not (yet) fetched.
    pub missing_media: Vec<String>,
}

/// Tool provenance for manifests.
pub fn tool_info() -> ToolInfo {
    ToolInfo {
        name: "ostrakon".into(),
        version: env!("CARGO_PKG_VERSION").into(),
        commit: option_env!("OSTRAKON_GIT_COMMIT").map(str::to_owned),
    }
}

fn message_id_of(key: &str, prefix: &str) -> Option<u64> {
    let rest = key.strip_prefix(prefix)?;
    let mut it = rest.split(':');
    let _channel = it.next()?;
    it.next()?.parse().ok()
}

/// Seal: staged records of selected (archive-marked) messages, their
/// reactions and media, plus all staged non-message context (users,
/// channels, guilds, members, relationships, profiles, avatars, audit
/// records). Unselected messages stay staged.
pub fn commit(ws: &mut Workspace, note: &str, rep: &dyn Reporter) -> anyhow::Result<CommitReport> {
    commit_scoped(ws, note, None, rep)
}

/// Like [`commit`], but with `channel` set only that conversation's
/// selected messages (and their reactions and media) are sealed; staged
/// context is always included.
pub fn commit_scoped(
    ws: &mut Workspace,
    note: &str,
    channel: Option<ostrakon_discord::Snowflake>,
    rep: &dyn Reporter,
) -> anyhow::Result<CommitReport> {
    let mut selected: HashSet<u64> = ws
        .index
        .marked(Mark::Archive)?
        .into_iter()
        .map(|s| s.0)
        .collect();
    let (mut selected_blob_keys, mut missing_media) = ws.index.selected_blob_keys()?;
    if let Some(ch) = channel {
        let mut keep = HashSet::new();
        let mut keys = HashSet::new();
        for id in &selected {
            if let Some(m) = ws.index.message(ostrakon_discord::Snowflake(*id))?
                && m.channel_id == ch
            {
                keep.insert(*id);
                keys.extend(ws.index.message_blob_keys(m.id)?);
            }
        }
        selected = keep;
        selected_blob_keys.retain(|k| keys.contains(k));
        missing_media.retain(|m| {
            m.strip_prefix("message ")
                .and_then(|r| r.split(':').next())
                .and_then(|id| id.parse::<u64>().ok())
                .is_some_and(|id| selected.contains(&id))
        });
    }
    let mut out = CommitReport {
        missing_media,
        ..Default::default()
    };
    let me = ws.me()?;
    let mut w = ws.repo.begin_bundle(BundleMeta {
        tool: tool_info(),
        platform: "discord".into(),
        profile: PROFILE.into(),
        account_id: me.map(|m| m.to_string()),
        note: note.to_owned(),
    })?;
    let mut ids = Vec::new();
    let blobs = ws.repo.blobs().clone();
    let mut problem: Option<anyhow::Error> = None;
    ws.index.for_each_unsealed(|r| {
        let take = match r.record_type.as_str() {
            "discord.message" => {
                message_id_of(&r.key, "discord:message:").is_some_and(|m| selected.contains(&m))
            },
            "discord.reaction_users" => message_id_of(&r.key, "discord:reaction_users:")
                .is_some_and(|m| selected.contains(&m)),
            "discord.poll_voters" => {
                message_id_of(&r.key, "discord:poll_voters:").is_some_and(|m| selected.contains(&m))
            },
            "blob.fetched" => {
                let b: BlobFetched = Envelope::from_line(&r.line)?.data_as()?;
                !b.role.is_message_scoped() || selected_blob_keys.contains(&b.url_key)
            },
            _ => true,
        };
        if !take || problem.is_some() {
            return Ok(());
        }
        let env = Envelope::from_line(&r.line)?;
        if env.record_type == "blob.fetched" {
            let b: BlobFetched = env.data_as()?;
            if !blobs.contains(&b.sha256) {
                problem = Some(anyhow::anyhow!(
                    "blob {} for {} is missing from the blob store; re-fetch that channel",
                    b.sha256,
                    b.url_key
                ));
                return Ok(());
            }
        }
        if env.record_type == "discord.message" {
            out.messages += 1;
        }
        w.write(&env)?;
        ids.push(r.id);
        out.records += 1;
        Ok(())
    })?;
    if let Some(e) = problem {
        w.abort()?;
        return Err(e);
    }
    let Some(bundle) = w.seal(ws.repo.blobs())? else {
        rep.log("Nothing new to seal: every selected record is already archived.".into());
        return Ok(out);
    };
    let id = bundle.manifest.bundle_id.clone();
    ws.index.tx(|ix| ix.mark_sealed(&ids, &id))?;
    rep.log(format!(
        "Sealed bundle {id}: {} records ({} messages)",
        out.records, out.messages
    ));
    out.bundle_id = Some(id);
    compact_staging(ws)?;
    Ok(out)
}

/// Rewrite staging so it holds only records that are still unsealed. Crash
/// safe: the new journal is fsynced before old ones are removed, and
/// duplicate records across journals are harmless (identity dedup).
pub fn compact_staging(ws: &Workspace) -> anyhow::Result<()> {
    let old = list_journals(&ws.repo.staging_dir())?;
    // The index only holds what this build understands: never replace a
    // journal holding anything else.
    for p in &old {
        if !ostrakon_format::repo::journal_fully_readable(p)? {
            return Ok(());
        }
    }
    let mut j = Journal::create(&ws.repo.staging_dir())?;
    let mut n = 0u64;
    ws.index.for_each_unsealed(|r| {
        j.append(&Envelope::from_line(&r.line)?)?;
        n += 1;
        Ok(())
    })?;
    if n > 0 {
        j.sync()?;
        let keep = j.path().to_path_buf();
        drop(j);
        for p in old.into_iter().filter(|p| *p != keep) {
            std::fs::remove_file(&p)?;
        }
    } else {
        let empty = j.path().to_path_buf();
        drop(j);
        std::fs::remove_file(&empty)?;
        for p in old {
            std::fs::remove_file(&p)?;
        }
    }
    Ok(())
}

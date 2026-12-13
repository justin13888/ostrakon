//! Capture audit: everything in scope (DMs and group DMs) that is not yet
//! captured and sealed. The archive is complete when every section is empty.

use ostrakon_discord::Snowflake;
use ostrakon_discord::capture::user_profile_key;
use ostrakon_discord::model::view::channel_type;

use super::Workspace;

/// What is missing from the archive.
#[derive(Debug, Default)]
pub struct Audit {
    /// Conversations in scope.
    pub conversations: u64,
    /// Conversations not fully paged back to their first message, or whose
    /// last fetch failed: (channel, name, reason).
    pub conversations_incomplete: Vec<(Snowflake, String, String)>,
    /// Messages whose latest revision is not sealed.
    pub messages_unsealed: u64,
    /// Records not yet sealed, by type.
    pub unsealed: Vec<(String, u64)>,
    /// Message media not downloaded and not known to be gone:
    /// (message, url key, role).
    pub media_missing: Vec<(Snowflake, String, String)>,
    /// Message media the server refused (recorded): (message, url key, role).
    pub media_unavailable: Vec<(Snowflake, String, String)>,
    /// Messages with reactions.
    pub messages_with_reactions: u64,
    /// Reactor lists not captured completely: (message, problem).
    pub reactors_missing: Vec<(Snowflake, String)>,
    /// Reactor lists of messages already gone from Discord (deleted before
    /// they were captured): cannot be captured any more.
    pub reactors_lost: Vec<(Snowflake, String)>,
    /// People you talk to.
    pub people: u64,
    /// People with no profile and no record that Discord refused it.
    pub profiles_never_fetched: Vec<Snowflake>,
    /// People whose profile Discord refused (recorded).
    pub profiles_unavailable: Vec<Snowflake>,
    /// People whose current profile picture is not archived.
    pub avatars_missing: Vec<Snowflake>,
    /// Whether your private notes were captured.
    pub notes_captured: bool,
    /// When a Discord data package was imported (finds closed DMs).
    pub package_imported: Option<String>,
    /// When `find-closed-dms` last completed both lookups and the search.
    pub closed_dms_searched: Option<String>,
    /// Fields or types the strict models do not cover yet.
    pub model_gaps: u64,
    /// Jobs that were interrupted (or are running) and must be resumed.
    pub unfinished_jobs: Vec<ostrakon_index::JobRow>,
}

impl Audit {
    /// True when nothing in scope is missing. Media and profiles the
    /// server refused (and that refusal is recorded) are reported but do
    /// not count: they cannot be captured. A data package import is
    /// required, because only it reveals closed DMs.
    pub fn complete(&self) -> bool {
        self.conversations_incomplete.is_empty()
            && self.messages_unsealed == 0
            && self.unsealed.is_empty()
            && self.media_missing.is_empty()
            && self.reactors_missing.is_empty()
            && self.profiles_never_fetched.is_empty()
            && self.notes_captured
            && self.package_imported.is_some()
            && self.closed_dms_searched.is_some()
            && self.model_gaps == 0
            && self.unfinished_jobs.is_empty()
    }
}

/// Audit the archive. Read-only; no network.
pub fn audit(ws: &Workspace) -> anyhow::Result<Audit> {
    let mut a = Audit::default();
    let me = ws.me()?;
    for c in ws.index.channels()? {
        if !matches!(c.kind, channel_type::DM | channel_type::GROUP_DM) {
            continue;
        }
        a.conversations += 1;
        let reason = match (&c.error, c.backfill_done) {
            (Some(e), _) => Some(format!("last fetch failed: {e}")),
            (None, false) => Some("not paged back to the first message".to_owned()),
            (None, true) => None,
        };
        if let Some(r) = reason {
            a.conversations_incomplete
                .push((c.id, c.display.clone(), r));
        }
    }
    let stats = ws.index.stats()?;
    a.messages_unsealed = stats.messages - stats.messages_sealed;
    a.model_gaps = stats.gaps;
    a.unsealed = ws.index.unsealed_by_type()?;
    for (m, key, role) in ws.index.missing_media()? {
        if ws.index.absence(&format!("blob:{key}"))?.is_some() {
            a.media_unavailable.push((m, key, role));
        } else {
            a.media_missing.push((m, key, role));
        }
    }
    let reacted = ws.index.messages_with_reactions()?;
    a.messages_with_reactions = reacted.len() as u64;
    for (channel, id) in reacted {
        // Gone from Discord: its reactors can no longer be read.
        let gone = ws
            .index
            .absence(&format!("discord:message:{channel}:{id}"))?
            .is_some();
        for p in ws.index.reactor_gaps(channel, id)? {
            if gone {
                a.reactors_lost.push((id, p));
            } else {
                a.reactors_missing.push((id, p));
            }
        }
    }
    for id in ws.index.people()? {
        if Some(id) == me {
            continue;
        }
        a.people += 1;
        let p = ws.index.person(id)?;
        if !p.as_ref().is_some_and(|p| p.has_profile) {
            if ws.index.absence(&user_profile_key(me, id))?.is_some() {
                a.profiles_unavailable.push(id);
            } else {
                a.profiles_never_fetched.push(id);
            }
        }
        if p.is_some_and(|p| p.avatar_hash.is_some() && p.avatar_sha.is_none()) {
            a.avatars_missing.push(id);
        }
    }
    a.notes_captured = match me {
        Some(m) => ws
            .index
            .latest("discord.notes", &format!("discord:notes:{m}"))?
            .is_some(),
        None => false,
    };
    a.package_imported = ws.index.meta("package_imported_at")?;
    a.closed_dms_searched = ws.index.meta("closed_dms_searched_at")?;
    a.unfinished_jobs = ws.index.unfinished_jobs()?;
    Ok(a)
}

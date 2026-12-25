//! Capture audit: everything in scope (DMs and group DMs) that is not yet
//! captured and sealed. The archive is complete when every section is empty.

use ostrakon_discord::Snowflake;
use ostrakon_discord::capture::dm_lookup_key;
use ostrakon_discord::capture::user_asset_url;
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
    /// Message media the source does not deliver (recorded; see
    /// [`ostrakon_index::Index::blob_unavailable`]):
    /// (message, url key, role, why).
    pub media_unavailable: Vec<(Snowflake, String, String, String)>,
    /// Messages with reactions.
    pub messages_with_reactions: u64,
    /// Reactor and poll voter lists not captured completely: (message, problem).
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
    /// Current profile pictures, banners and group icons that are not
    /// archived and not known to be gone: (user or channel, what).
    pub pictures_missing: Vec<(Snowflake, &'static str)>,
    /// The same, but the source does not deliver them: (.., why).
    pub pictures_unavailable: Vec<(Snowflake, &'static str, String)>,
    /// People the archive mentions with no known DM who were never looked up
    /// (`find-closed-dms`): a closed DM with them would go unnoticed.
    pub dm_lookups_missing: Vec<Snowflake>,
    /// People for whom Discord refused to say whether a DM exists.
    pub dm_lookups_refused: Vec<(Snowflake, u64)>,
    /// Your messages that the DM-wide search returned but that were not
    /// captured: (channel, message).
    pub search_hits_missing: Vec<(Snowflake, Snowflake)>,
    /// Conversations in the data package that Discord refused (recorded):
    /// (channel, HTTP status).
    pub package_refused: Vec<(Snowflake, u64)>,
    /// Bundles this build cannot read.
    pub bundles_unreadable: Vec<String>,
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
    /// True when nothing in scope is missing. Media, profiles and
    /// conversations the server refused (and that refusal is recorded) are
    /// reported but do not count: they cannot be captured. A data package import is
    /// required, because only it reveals closed DMs.
    pub fn complete(&self) -> bool {
        self.conversations_incomplete.is_empty()
            && self.messages_unsealed == 0
            && self.unsealed.is_empty()
            && self.media_missing.is_empty()
            && self.reactors_missing.is_empty()
            && self.profiles_never_fetched.is_empty()
            && self.pictures_missing.is_empty()
            && self.dm_lookups_missing.is_empty()
            && self.search_hits_missing.is_empty()
            && self.bundles_unreadable.is_empty()
            && self.notes_captured
            && self.package_imported.is_some()
            && self.closed_dms_searched.is_some()
            && self.model_gaps == 0
            && self.unfinished_jobs.is_empty()
    }
}

/// File a picture that is not archived under missing or unavailable.
fn picture(
    ws: &Workspace,
    a: &mut Audit,
    id: Snowflake,
    what: &'static str,
    url: &str,
) -> anyhow::Result<()> {
    match ws.index.blob_unavailable(url)? {
        Some(why) => a.pictures_unavailable.push((id, what, why)),
        None => a.pictures_missing.push((id, what)),
    }
    Ok(())
}

/// Audit the archive. Read-only; no network.
pub fn audit(ws: &Workspace) -> anyhow::Result<Audit> {
    let mut a = Audit::default();
    let me = ws.me()?;
    let mut icons = Vec::new();
    for c in ws.index.channels()? {
        if !matches!(c.kind, channel_type::DM | channel_type::GROUP_DM) {
            continue;
        }
        a.conversations += 1;
        if let Some(h) = ws.index.channel_view(c.id)?.and_then(|v| v.icon) {
            icons.push((c.id, h));
        }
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
        match ws.index.blob_unavailable(&key)? {
            Some(why) => a.media_unavailable.push((m, key, role, why)),
            None => a.media_missing.push((m, key, role)),
        }
    }
    let reacted = ws.index.messages_with_reactions()?;
    a.messages_with_reactions = reacted.len() as u64;
    let mut voted: Vec<_> = reacted.into_iter().map(|(c, m)| (c, m, false)).collect();
    voted.extend(
        ws.index
            .messages_with_polls()?
            .into_iter()
            .map(|(c, m)| (c, m, true)),
    );
    for (channel, id, poll) in voted {
        // Gone from Discord: its reactors can no longer be read.
        let gone = ws
            .index
            .absence(&format!("discord:message:{channel}:{id}"))?
            .is_some();
        let gaps = if poll {
            ws.index.poll_gaps(channel, id)?
        } else {
            ws.index.reactor_gaps(channel, id)?
        };
        for p in gaps {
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
        for (what, kind, hash, sha) in p.into_iter().flat_map(|p| {
            [
                ("avatar", "avatars", p.avatar_hash, p.avatar_sha),
                ("banner", "banners", p.banner_hash, p.banner_sha),
            ]
        }) {
            if let (Some(hash), None) = (hash, sha) {
                picture(ws, &mut a, id, what, &user_asset_url(kind, id, &hash))?;
            }
        }
    }
    for (id, hash) in icons {
        let url = user_asset_url("channel-icons", id, &hash);
        if ws.index.blob_by_key(&url)?.is_none() {
            picture(ws, &mut a, id, "group icon", &url)?;
        }
    }
    let prefix = dm_lookup_key(me, Snowflake(0));
    let asked = ws
        .index
        .absences_with_prefix(prefix.trim_end_matches('0'))?;
    let partners = ws.index.dm_partners()?;
    for id in ws.index.known_user_ids()? {
        if Some(id) == me || partners.contains(&id) {
            continue;
        }
        match asked.get(&id.to_string()) {
            None => a.dm_lookups_missing.push(id),
            Some((_, Some(404))) => {},
            Some((_, status)) => a.dm_lookups_refused.push((id, status.unwrap_or(0))),
        }
    }
    a.search_hits_missing = ws.index.search_hits_not_captured()?;
    for (id, (_, status)) in ws.index.absences_with_prefix("discord:channel:")? {
        if let Ok(id) = id.parse::<Snowflake>()
            && ws.index.channel_view(id)?.is_none()
        {
            a.package_refused.push((id, status.unwrap_or(0)));
        }
    }
    a.bundles_unreadable = ws.repo.bundle_scan()?.1;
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

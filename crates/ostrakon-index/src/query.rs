//! Read-side queries for the CLI and TUI.

use ostrakon_discord::Snowflake;
use ostrakon_discord::capture::DOWNLOAD_FAILED;
use ostrakon_discord::capture::DOWNLOAD_REFUSED;
use ostrakon_discord::model::view::ChannelView;
use ostrakon_discord::model::view::MessageView;
use ostrakon_discord::model::view::channel_type;
use ostrakon_format::envelope::Envelope;
use rusqlite::OptionalExtension;
use rusqlite::params;
use rusqlite::types::Value as SqlValue;

use crate::Index;
use crate::Result;
use crate::sid;

/// How far apart (in seconds) two failed downloads must be before a file is
/// believed to be gone at the source rather than hit by an outage.
pub const SOURCE_FAILURE_SPREAD_SECS: i64 = 3600;

fn uid(v: i64) -> Snowflake {
    Snowflake(u64::try_from(v).unwrap_or(0))
}

/// A channel with counts, for the tree view.
#[derive(Debug, Clone)]
pub struct ChannelRow {
    /// Id.
    pub id: Snowflake,
    /// Type number.
    pub kind: u8,
    /// Guild.
    pub guild_id: Option<Snowflake>,
    /// Guild name.
    pub guild_name: Option<String>,
    /// Parent (category or thread parent).
    pub parent_id: Option<Snowflake>,
    /// Human name (DM: recipients).
    pub display: String,
    /// Sort position.
    pub position: i64,
    /// Messages indexed.
    pub messages: u64,
    /// Messages whose latest revision is not sealed.
    pub pending: u64,
    /// Messages with a sealed revision.
    pub sealed: u64,
    /// Marked for archive.
    pub marked_archive: u64,
    /// Marked for deletion.
    pub marked_delete: u64,
    /// Fetch state.
    pub backfill_done: bool,
    /// Last fetch error.
    pub error: Option<String>,
}

/// Message list filter.
#[derive(Debug, Clone, Default)]
pub struct MessageFilter {
    /// Only this author.
    pub author: Option<Snowflake>,
    /// Only messages with media.
    pub has_media: bool,
    /// FTS5 query on content.
    pub text: Option<String>,
    /// Only marked for archive.
    pub marked_archive: bool,
    /// Only marked for deletion.
    pub marked_delete: bool,
    /// Only messages with a pending (unsealed) latest revision.
    pub pending: bool,
    /// Only messages with a sealed revision.
    pub sealed: bool,
}

/// A message row.
#[derive(Debug, Clone)]
pub struct MessageRow {
    /// Id.
    pub id: Snowflake,
    /// Channel.
    pub channel_id: Snowflake,
    /// Author.
    pub author_id: Snowflake,
    /// Author display name.
    pub author_name: String,
    /// Message type.
    pub kind: u8,
    /// Timestamp (ISO 8601).
    pub ts: String,
    /// Content.
    pub content: String,
    /// Edited.
    pub edited: bool,
    /// Attachments.
    pub n_attach: u32,
    /// Message-scoped media items.
    pub n_media: u32,
    /// Distinct revisions captured.
    pub revisions: u32,
    /// Some revision sealed.
    pub sealed_any: bool,
    /// Latest revision unsealed.
    pub pending: bool,
    /// Marked for archive.
    pub mark_archive: bool,
    /// Marked for delete.
    pub mark_delete: bool,
    /// Last liveness check result.
    pub live: Option<bool>,
    /// Deletion state.
    pub deletion: Option<String>,
    /// The message this one replies to or forwards.
    pub ref_id: Option<Snowflake>,
}

/// A blob attached to a message.
#[derive(Debug, Clone)]
pub struct MessageBlob {
    /// Normalized URL.
    pub url_key: String,
    /// Role.
    pub role: String,
    /// Filename.
    pub filename: Option<String>,
    /// Stored hash, if fetched.
    pub sha256: Option<String>,
    /// MIME type.
    pub content_type: Option<String>,
    /// Size.
    pub size: Option<u64>,
}

/// A gap summary row.
#[derive(Debug, Clone)]
pub struct GapRow {
    /// Record type.
    pub record_type: String,
    /// JSON path.
    pub path: String,
    /// Message.
    pub message: String,
    /// Occurrences.
    pub count: u64,
    /// Example record key.
    pub example_key: String,
}

/// An unsealed record.
#[derive(Debug, Clone)]
pub struct UnsealedRecord {
    /// Row id.
    pub id: i64,
    /// Type.
    pub record_type: String,
    /// Key.
    pub key: String,
    /// Envelope line.
    pub line: String,
}

/// Overall counts.
#[derive(Debug, Clone, Default)]
pub struct Stats {
    /// Records indexed.
    pub records: u64,
    /// Unsealed records.
    pub unsealed: u64,
    /// Messages.
    pub messages: u64,
    /// Messages with a sealed revision.
    pub messages_sealed: u64,
    /// Channels.
    pub channels: u64,
    /// Users.
    pub users: u64,
    /// Blobs.
    pub blobs: u64,
    /// Distinct gap kinds.
    pub gaps: u64,
}

/// Which mark to set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    /// Archive selection.
    Archive,
    /// Delete selection.
    Delete,
}

impl Mark {
    fn col(self) -> &'static str {
        match self {
            Self::Archive => "archive",
            Self::Delete => "del",
        }
    }
}

fn filter_sql(f: &MessageFilter, args: &mut Vec<SqlValue>) -> String {
    let mut w = Vec::new();
    if let Some(a) = f.author {
        args.push(SqlValue::Integer(sid(a.0)));
        w.push(format!("m.author_id = ?{}", args.len()));
    }
    if f.has_media {
        w.push("m.n_media > 0".to_owned());
    }
    if let Some(t) = f.text.as_ref().filter(|t| !t.trim().is_empty()) {
        // Quote the query so user input is treated as a phrase, not FTS syntax.
        args.push(SqlValue::Text(format!("\"{}\"", t.replace('"', "\"\""))));
        w.push(format!(
            "m.id IN (SELECT rowid FROM messages_fts WHERE messages_fts MATCH ?{})",
            args.len()
        ));
    }
    if f.marked_archive {
        w.push("COALESCE(k.archive, 0) = 1".to_owned());
    }
    if f.marked_delete {
        w.push("COALESCE(k.del, 0) = 1".to_owned());
    }
    if f.pending {
        w.push("m.pending = 1".to_owned());
    }
    if f.sealed {
        w.push("m.sealed_any = 1".to_owned());
    }
    if w.is_empty() {
        String::new()
    } else {
        format!(" AND {}", w.join(" AND "))
    }
}

const MSG_COLS: &str = "m.id, m.channel_id, m.author_id, COALESCE(u.global_name, u.username, ''), m.kind, m.ts, m.content, m.edited,
    m.n_attach, m.n_media, m.revisions, m.sealed_any, m.pending, COALESCE(k.archive, 0), COALESCE(k.del, 0), l.live, d.state, m.ref_id";
const MSG_JOINS: &str = "FROM messages m LEFT JOIN users u ON u.id = m.author_id LEFT JOIN marks k ON k.message_id = m.id
    LEFT JOIN liveness l ON l.message_id = m.id LEFT JOIN deletions d ON d.message_id = m.id";

/// Everything known about a person, for display.
#[derive(Debug, Clone, Default)]
pub struct PersonRow {
    /// Id.
    pub id: Snowflake,
    /// Username (unique handle).
    pub username: Option<String>,
    /// Display name.
    pub global_name: Option<String>,
    /// Archived avatar blob.
    pub avatar_sha: Option<String>,
    /// Archived banner blob.
    pub banner_sha: Option<String>,
    /// Current avatar hash (CDN), if any.
    pub avatar_hash: Option<String>,
    /// Current banner hash (CDN), if any.
    pub banner_hash: Option<String>,
    /// Relationship type (1 friend, 2 blocked, 3 incoming request, 4 outgoing request).
    pub relationship: Option<u8>,
    /// Your private nickname for them.
    pub nickname: Option<String>,
    /// Relationship start.
    pub since: Option<String>,
    /// Your private note on them.
    pub note: Option<String>,
    /// Profile bio.
    pub bio: Option<String>,
    /// Pronouns.
    pub pronouns: Option<String>,
    /// Pre-2023 `name#1234` username.
    pub legacy_username: Option<String>,
    /// Connected accounts: (type, name, verified).
    pub connections: Vec<(String, String, bool)>,
    /// Mutual friends.
    pub mutual_friends: Option<i64>,
    /// Mutual servers.
    pub mutual_guilds: Option<i64>,
    /// True once a profile was captured.
    pub has_profile: bool,
}

impl PersonRow {
    /// Best human name: nickname, display name, then username.
    pub fn display(&self) -> String {
        self.nickname
            .clone()
            .or_else(|| self.global_name.clone())
            .or_else(|| self.username.clone())
            .unwrap_or_else(|| self.id.to_string())
    }
}

impl Index {
    /// Everything known about user `id`.
    pub fn person(&self, id: Snowflake) -> Result<Option<PersonRow>> {
        let row = self
            .conn
            .query_row(
                "SELECT u.username, u.global_name, u.avatar, r.kind, r.nickname, r.since, n.note,
                        p.bio, p.pronouns, p.legacy_username, p.banner, p.connections, p.mutual_friends, p.mutual_guilds,
                        p.user_id IS NOT NULL
                 FROM users u LEFT JOIN relationships r ON r.user_id = u.id LEFT JOIN notes n ON n.user_id = u.id
                 LEFT JOIN profiles p ON p.user_id = u.id WHERE u.id = ?1",
                [sid(id.0)],
                |r| {
                    Ok((
                        (r.get::<_, Option<String>>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, Option<String>>(2)?),
                        (r.get::<_, Option<i64>>(3)?, r.get::<_, Option<String>>(4)?, r.get::<_, Option<String>>(5)?),
                        r.get::<_, Option<String>>(6)?,
                        (r.get::<_, Option<String>>(7)?, r.get::<_, Option<String>>(8)?, r.get::<_, Option<String>>(9)?),
                        (r.get::<_, Option<String>>(10)?, r.get::<_, Option<String>>(11)?),
                        (r.get::<_, Option<i64>>(12)?, r.get::<_, Option<i64>>(13)?, r.get::<_, bool>(14)?),
                    ))
                },
            )
            .optional()?;
        let Some((
            (username, global_name, avatar),
            (rel, nickname, since),
            note,
            (bio, pronouns, legacy),
            (banner, conns),
            (mf, mg, has_profile),
        )) = row
        else {
            return Ok(None);
        };
        let sha = |kind: &str, hash: Option<String>| -> Result<Option<String>> {
            Ok(match hash {
                Some(h) => self
                    .blob_by_key(&ostrakon_discord::capture::user_asset_url(kind, id, &h))?
                    .map(|(s, _)| s),
                None => None,
            })
        };
        let connections = conns
            .and_then(|c| serde_json::from_str::<Vec<serde_json::Value>>(&c).ok())
            .unwrap_or_default()
            .into_iter()
            .map(|c| {
                (
                    c["type"].as_str().unwrap_or("?").to_owned(),
                    c["name"].as_str().unwrap_or("").to_owned(),
                    c["verified"].as_bool().unwrap_or(false),
                )
            })
            .collect();
        Ok(Some(PersonRow {
            id,
            username,
            global_name,
            avatar_sha: sha("avatars", avatar.clone())?,
            banner_sha: sha("banners", banner.clone())?,
            avatar_hash: avatar,
            banner_hash: banner,
            relationship: rel.and_then(|k| u8::try_from(k).ok()),
            nickname,
            since,
            note,
            bio,
            pronouns,
            legacy_username: legacy,
            connections,
            mutual_friends: mf,
            mutual_guilds: mg,
            has_profile,
        }))
    }

    /// The other people in a conversation: current recipients, then anyone
    /// else who wrote in it (e.g. left a group). Excludes `me`.
    pub fn channel_people(
        &self,
        channel: Snowflake,
        me: Option<Snowflake>,
    ) -> Result<Vec<Snowflake>> {
        let mut out: Vec<Snowflake> = self
            .channel_view(channel)?
            .map(|v| v.recipients.iter().map(|u| u.id).collect())
            .unwrap_or_default();
        let mut stmt = self
            .conn
            .prepare_cached("SELECT DISTINCT author_id FROM messages WHERE channel_id = ?1")?;
        for r in stmt.query_map([sid(channel.0)], |r| r.get::<_, i64>(0))? {
            let id = uid(r?);
            if !out.contains(&id) {
                out.push(id);
            }
        }
        out.retain(|u| Some(*u) != me);
        Ok(out)
    }

    /// Every user id the archive mentions: users seen anywhere (authors,
    /// recipients, friends, profiles), mutual friends listed in profiles,
    /// everyone in a reactor or poll voter list, and everyone mentioned in a
    /// message (which includes people added to or removed from a group DM).
    pub fn known_user_ids(&self) -> Result<Vec<Snowflake>> {
        let mut out = std::collections::BTreeSet::new();
        let mut stmt = self.conn.prepare("SELECT id FROM users")?;
        for r in stmt.query_map([], |r| r.get::<_, i64>(0))? {
            out.insert(uid(r?));
        }
        let mut stmt = self.conn.prepare(
            "SELECT line FROM records WHERE type IN ('discord.user_profile', 'discord.reaction_users', 'discord.poll_voters')
             UNION ALL SELECT r.line FROM messages m JOIN records r ON r.id = m.record_id JOIN channels c ON c.id = m.channel_id
             WHERE c.kind IN (1, 3) AND instr(r.line, '\"mentions\":[{') > 0",
        )?;
        for line in stmt.query_map([], |r| r.get::<_, String>(0))? {
            let env = Envelope::from_line(&line?)?;
            let v: serde_json::Value = serde_json::from_str(env.data.get())?;
            for list in ["mutual_friends", "users", "mentions"] {
                for u in v[list].as_array().into_iter().flatten() {
                    if let Some(id) = u["id"].as_str().and_then(|s| s.parse::<u64>().ok()) {
                        out.insert(Snowflake(id));
                    }
                }
            }
        }
        Ok(out.into_iter().collect())
    }

    /// Users you have a known one-to-one DM channel with.
    pub fn dm_partners(&self) -> Result<std::collections::BTreeSet<Snowflake>> {
        let mut out = std::collections::BTreeSet::new();
        for c in self.channels()? {
            if c.kind == channel_type::DM
                && let Some(v) = self.channel_view(c.id)?
            {
                out.extend(v.recipients.iter().map(|u| u.id));
            }
        }
        Ok(out)
    }

    /// Messages (in DMs and group DMs) whose latest revision has reactions.
    pub fn messages_with_reactions(&self) -> Result<Vec<(Snowflake, Snowflake)>> {
        let mut stmt = self.conn.prepare(
            "SELECT m.channel_id, m.id FROM messages m JOIN records r ON r.id = m.record_id
             JOIN channels c ON c.id = m.channel_id
             WHERE c.kind IN (1, 3) AND instr(r.line, '\"reactions\":[{') > 0 ORDER BY m.id",
        )?;
        let rows = stmt.query_map([], |r| Ok((uid(r.get(0)?), uid(r.get(1)?))))?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// Reactor lists that the latest revision of a message calls for but
    /// that are not captured completely and sealed: one line per problem.
    /// A list is complete when its latest record says `complete: true` and
    /// holds as many users as the message's `count_details` reports.
    pub fn reactor_gaps(&self, channel: Snowflake, id: Snowflake) -> Result<Vec<String>> {
        let Some((latest, _)) = self.message_revisions(channel, id)?.pop() else {
            return Ok(vec![]);
        };
        let v: serde_json::Value = serde_json::from_str(latest.data.get())?;
        let mut out = Vec::new();
        let Some(reactions) = v.get("reactions").and_then(|r| r.as_array()) else {
            return Ok(out);
        };
        let mut stmt = self.conn.prepare_cached(
            "SELECT line, sealed FROM records WHERE type = 'discord.reaction_users' AND key = ?1
             ORDER BY observed_at DESC, id DESC LIMIT 1",
        )?;
        for r in reactions {
            let e = &r["emoji"];
            let name = e["name"].as_str().unwrap_or("?").to_owned();
            let ident = match e["id"].as_str() {
                Some(i) => i.to_owned(),
                None => name.clone(),
            };
            let cd = &r["count_details"];
            let passes = [(false, cd["normal"].as_u64()), (true, cd["burst"].as_u64())];
            for (burst, expected) in passes {
                if expected == Some(0) {
                    continue;
                }
                let label = format!("{name}{}", if burst { " (super)" } else { "" });
                let key = format!(
                    "discord:reaction_users:{channel}:{id}:{ident}{}",
                    if burst { ":burst" } else { "" }
                );
                let row: Option<(String, bool)> = stmt
                    .query_row([&key], |r| Ok((r.get(0)?, r.get::<_, i64>(1)? != 0)))
                    .optional()?;
                let Some((line, sealed)) = row else {
                    // Without count_details a super-reaction list may simply be empty.
                    if !(burst && expected.is_none()) {
                        out.push(format!("{label}: reactors not captured"));
                    }
                    continue;
                };
                let env = Envelope::from_line(&line)?;
                let d: serde_json::Value = serde_json::from_str(env.data.get())?;
                let n = d["users"].as_array().map_or(0, Vec::len) as u64;
                if d["complete"].as_bool() != Some(true) {
                    out.push(format!("{label}: reactor list incomplete ({n} read)"));
                } else if expected.is_some_and(|x| x != n) {
                    out.push(format!(
                        "{label}: {n} reactors captured, message shows {}",
                        expected.unwrap_or(0)
                    ));
                } else if !sealed {
                    out.push(format!("{label}: reactors captured but not archived"));
                }
            }
        }
        Ok(out)
    }

    /// Polls in DMs and group DMs: (channel, message).
    pub fn messages_with_polls(&self) -> Result<Vec<(Snowflake, Snowflake)>> {
        let mut stmt = self.conn.prepare(
            "SELECT m.channel_id, m.id FROM messages m JOIN records r ON r.id = m.record_id
             JOIN channels c ON c.id = m.channel_id
             WHERE c.kind IN (1, 3) AND instr(r.line, '\"poll\":{') > 0 ORDER BY m.id",
        )?;
        let rows = stmt.query_map([], |r| Ok((uid(r.get(0)?), uid(r.get(1)?))))?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// Poll voter lists the latest revision of a message calls for but that
    /// are not captured completely and sealed: one line per problem.
    pub fn poll_gaps(&self, channel: Snowflake, id: Snowflake) -> Result<Vec<String>> {
        let Some((latest, _)) = self.message_revisions(channel, id)?.pop() else {
            return Ok(vec![]);
        };
        let Some(poll) = latest.data_as::<MessageView>()?.poll else {
            return Ok(vec![]);
        };
        let mut stmt = self.conn.prepare_cached(
            "SELECT line, sealed FROM records WHERE type = 'discord.poll_voters' AND key = ?1
             ORDER BY observed_at DESC, id DESC LIMIT 1",
        )?;
        let mut out = Vec::new();
        for (answer, expected) in poll.counts() {
            if expected == Some(0) {
                continue;
            }
            let label = format!("poll answer {answer}");
            let key = format!("discord:poll_voters:{channel}:{id}:{answer}");
            let row: Option<(String, bool)> = stmt
                .query_row([&key], |r| Ok((r.get(0)?, r.get::<_, i64>(1)? != 0)))
                .optional()?;
            let Some((line, sealed)) = row else {
                out.push(format!("{label}: voters not captured"));
                continue;
            };
            let d: serde_json::Value =
                serde_json::from_str(Envelope::from_line(&line)?.data.get())?;
            let n = d["users"].as_array().map_or(0, Vec::len) as u64;
            if d["complete"].as_bool() != Some(true) {
                out.push(format!("{label}: voter list incomplete ({n} read)"));
            } else if let Some(x) = expected.filter(|x| *x != n) {
                out.push(format!("{label}: {n} voters captured, message shows {x}"));
            } else if !sealed {
                out.push(format!("{label}: voters captured but not archived"));
            }
        }
        Ok(out)
    }

    /// Why media `url_key` cannot be downloaded, if the archive proves it:
    /// the server refused it (4xx), or it failed on every retry (5xx) in two
    /// attempts at least [`SOURCE_FAILURE_SPREAD_SECS`] apart. A single run of
    /// server errors is not proof: it may be an outage.
    pub fn blob_unavailable(&self, url_key: &str) -> Result<Option<String>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT line FROM records WHERE type = 'observation.absent' AND key = ?1 ORDER BY observed_at, id",
        )?;
        let mut failed: Vec<(jiff::Timestamp, u64)> = Vec::new();
        let mut refused = None;
        for l in stmt.query_map([format!("blob:{url_key}")], |r| r.get::<_, String>(0))? {
            let env = Envelope::from_line(&l?)?;
            let d: serde_json::Value = serde_json::from_str(env.data.get())?;
            let status = d["http_status"].as_u64().unwrap_or(0);
            match d["reason"].as_str() {
                // Older builds also recorded these as refusals; they are not.
                Some(DOWNLOAD_REFUSED) if !matches!(status, 408 | 425 | 429) => {
                    refused = Some(status);
                },
                Some(DOWNLOAD_FAILED) => failed.push((env.observed_at, status)),
                _ => {},
            }
        }
        if let Some(s) = refused {
            return Ok(Some(format!("HTTP {s}")));
        }
        Ok(match (failed.first(), failed.last()) {
            (Some((a, _)), Some((b, s)))
                if b.as_second() - a.as_second() >= SOURCE_FAILURE_SPREAD_SECS =>
            {
                Some(format!("HTTP {s} in {} attempts since {a}", failed.len()))
            },
            _ => None,
        })
    }

    /// Recorded absences whose key starts with `prefix`, newest per key:
    /// (rest of the key, reason, HTTP status).
    pub fn absences_with_prefix(
        &self,
        prefix: &str,
    ) -> Result<std::collections::BTreeMap<String, (String, Option<u64>)>> {
        let mut stmt = self.conn.prepare(
            "SELECT key, line FROM records WHERE type = 'observation.absent' AND substr(key, 1, ?2) = ?1
             ORDER BY observed_at, id",
        )?;
        let mut out = std::collections::BTreeMap::new();
        let len = i64::try_from(prefix.chars().count()).unwrap_or(i64::MAX);
        for r in stmt.query_map(params![prefix, len], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })? {
            let (key, line) = r?;
            let d: serde_json::Value =
                serde_json::from_str(Envelope::from_line(&line)?.data.get())?;
            out.insert(
                key[prefix.len()..].to_owned(),
                (
                    d["reason"].as_str().unwrap_or("").to_owned(),
                    d["http_status"].as_u64(),
                ),
            );
        }
        Ok(out)
    }

    /// Your messages that Discord's DM-wide search returned but that the
    /// archive does not hold and has not recorded as gone: (channel, message).
    /// The search is independent of paging, so this cross-checks both.
    pub fn search_hits_not_captured(&self) -> Result<Vec<(Snowflake, Snowflake)>> {
        let mut out = std::collections::BTreeSet::new();
        let mut stmt = self.conn.prepare(
            "SELECT line FROM records WHERE type = 'discord.response'
             AND key LIKE 'discord:response:/users/@me/messages/search/tabs%'",
        )?;
        let mut have = self
            .conn
            .prepare("SELECT EXISTS (SELECT 1 FROM messages WHERE id = ?1)")?;
        for l in stmt.query_map([], |r| r.get::<_, String>(0))? {
            let v: serde_json::Value = serde_json::from_str(Envelope::from_line(&l?)?.data.get())?;
            for hit in v["tabs"]["messages"]["messages"]
                .as_array()
                .into_iter()
                .flatten()
            {
                let group = match hit.as_array() {
                    Some(g) => g.as_slice(),
                    None => std::slice::from_ref(hit),
                };
                for m in group {
                    let id = |k: &str| m[k].as_str().and_then(|s| s.parse::<u64>().ok());
                    let (Some(c), Some(m)) = (id("channel_id"), id("id")) else {
                        continue;
                    };
                    let known: bool = have.query_row([sid(m)], |r| r.get(0))?;
                    if !known && self.absence(&format!("discord:message:{c}:{m}"))?.is_none() {
                        out.insert((Snowflake(c), Snowflake(m)));
                    }
                }
            }
        }
        Ok(out.into_iter().collect())
    }

    /// Media of DM / group-DM messages that was never downloaded:
    /// (message, url key, role).
    pub fn missing_media(&self) -> Result<Vec<(Snowflake, String, String)>> {
        let mut stmt = self.conn.prepare(
            "SELECT m.id, mb.url_key, mb.role FROM messages m JOIN message_blobs mb ON mb.message_id = m.id
             JOIN channels c ON c.id = m.channel_id LEFT JOIN blobs b ON b.url_key = mb.url_key
             WHERE c.kind IN (1, 3) AND mb.role != 'avatar' AND b.url_key IS NULL ORDER BY m.id",
        )?;
        let rows = stmt.query_map([], |r| Ok((uid(r.get(0)?), r.get(1)?, r.get(2)?)))?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// Downloaded media whose blob record is not yet sealed.
    pub fn unsealed_blobs(&self) -> Result<u64> {
        let n: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM blobs b JOIN records r ON r.id = b.record_id WHERE r.sealed = 0",
            [],
            |r| r.get(0),
        )?;
        Ok(n as u64)
    }

    /// Unsealed records by type.
    pub fn unsealed_by_type(&self) -> Result<Vec<(String, u64)>> {
        let mut stmt = self.conn.prepare(
            "SELECT type, COUNT(*) FROM records WHERE sealed = 0 GROUP BY type ORDER BY type",
        )?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get::<_, i64>(1)? as u64)))?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// The last recorded absence for `key`: (observed_at, reason).
    pub fn absence(&self, key: &str) -> Result<Option<(String, Option<String>)>> {
        Ok(self
            .conn
            .query_row(
                "SELECT observed_at, reason FROM absences WHERE key = ?1",
                [key],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
    }

    /// Ids of every bundle at least one indexed record came from.
    pub fn known_bundle_ids(&self) -> Result<std::collections::HashSet<String>> {
        let mut stmt = self
            .conn
            .prepare("SELECT DISTINCT bundle_id FROM records WHERE bundle_id IS NOT NULL")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Messages in `channels` with message-scoped media (anything but the
    /// author's avatar) that has not been downloaded.
    pub fn messages_missing_media(&self, channels: &[Snowflake]) -> Result<Vec<Snowflake>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT DISTINCT m.id FROM messages m JOIN message_blobs mb ON mb.message_id = m.id
             LEFT JOIN blobs b ON b.url_key = mb.url_key
             WHERE m.channel_id = ?1 AND mb.role != 'avatar' AND b.url_key IS NULL ORDER BY m.id",
        )?;
        let mut out = Vec::new();
        for c in channels {
            let rows = stmt.query_map([sid(c.0)], |r| r.get::<_, i64>(0))?;
            for r in rows {
                out.push(uid(r?));
            }
        }
        Ok(out)
    }

    /// Messages that reply to (or forward) `id`.
    pub fn referrers(&self, id: Snowflake) -> Result<Vec<MessageRow>> {
        let sql = format!("SELECT {MSG_COLS} {MSG_JOINS} WHERE m.ref_id = ?1 ORDER BY m.id");
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let rows = stmt.query_map([sid(id.0)], msg_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}

fn msg_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<MessageRow> {
    Ok(MessageRow {
        id: uid(r.get(0)?),
        channel_id: uid(r.get(1)?),
        author_id: uid(r.get(2)?),
        author_name: r.get(3)?,
        kind: u8::try_from(r.get::<_, i64>(4)?).unwrap_or(255),
        ts: r.get(5)?,
        content: r.get(6)?,
        edited: r.get::<_, i64>(7)? != 0,
        n_attach: u32::try_from(r.get::<_, i64>(8)?).unwrap_or(0),
        n_media: u32::try_from(r.get::<_, i64>(9)?).unwrap_or(0),
        revisions: u32::try_from(r.get::<_, i64>(10)?).unwrap_or(0),
        sealed_any: r.get::<_, i64>(11)? != 0,
        pending: r.get::<_, i64>(12)? != 0,
        mark_archive: r.get::<_, i64>(13)? != 0,
        mark_delete: r.get::<_, i64>(14)? != 0,
        live: r.get::<_, Option<i64>>(15)?.map(|v| v != 0),
        deletion: r.get(16)?,
        ref_id: r.get::<_, Option<i64>>(17)?.map(uid),
    })
}

impl Index {
    /// All channels with counts.
    pub fn channels(&self) -> Result<Vec<ChannelRow>> {
        let mut stmt = self.conn.prepare(
            "SELECT c.id, c.kind, c.guild_id, g.name, c.parent_id, c.name, COALESCE(c.position, 0), r.line,
                (SELECT COUNT(*) FROM messages m WHERE m.channel_id = c.id),
                (SELECT COUNT(*) FROM messages m WHERE m.channel_id = c.id AND m.pending = 1),
                (SELECT COUNT(*) FROM messages m WHERE m.channel_id = c.id AND m.sealed_any = 1),
                (SELECT COUNT(*) FROM messages m JOIN marks k ON k.message_id = m.id WHERE m.channel_id = c.id AND k.archive = 1),
                (SELECT COUNT(*) FROM messages m JOIN marks k ON k.message_id = m.id WHERE m.channel_id = c.id AND k.del = 1),
                COALESCE(s.backfill_done, 0), s.error
             FROM channels c LEFT JOIN guilds g ON g.id = c.guild_id JOIN records r ON r.id = c.record_id
             LEFT JOIN channel_state s ON s.channel_id = c.id
             ORDER BY c.guild_id IS NOT NULL, g.name, c.guild_id, COALESCE(c.position, 0), c.id",
        )?;
        let rows = stmt.query_map([], |r| {
            let line: String = r.get(7)?;
            Ok((
                ChannelRow {
                    id: uid(r.get(0)?),
                    kind: u8::try_from(r.get::<_, i64>(1)?).unwrap_or(255),
                    guild_id: r.get::<_, Option<i64>>(2)?.map(uid),
                    guild_name: r.get(3)?,
                    parent_id: r.get::<_, Option<i64>>(4)?.map(uid),
                    display: r.get::<_, Option<String>>(5)?.unwrap_or_default(),
                    position: r.get(6)?,
                    messages: r.get::<_, i64>(8)?.try_into().unwrap_or(0),
                    pending: r.get::<_, i64>(9)?.try_into().unwrap_or(0),
                    sealed: r.get::<_, i64>(10)?.try_into().unwrap_or(0),
                    marked_archive: r.get::<_, i64>(11)?.try_into().unwrap_or(0),
                    marked_delete: r.get::<_, i64>(12)?.try_into().unwrap_or(0),
                    backfill_done: r.get::<_, i64>(13)? != 0,
                    error: r.get(14)?,
                },
                line,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (mut c, line) = row?;
            if c.display.is_empty()
                && let Ok(env) = Envelope::from_line(&line)
                && let Ok(v) = env.data_as::<ChannelView>()
            {
                let names: Vec<&str> = v.recipients.iter().map(|u| u.display()).collect();
                c.display = if names.is_empty() {
                    format!("channel {}", c.id)
                } else {
                    names.join(", ")
                };
            }
            out.push(c);
        }
        Ok(out)
    }

    /// One channel's lenient view.
    pub fn channel_view(&self, id: Snowflake) -> Result<Option<ChannelView>> {
        let line: Option<String> = self
            .conn
            .query_row("SELECT r.line FROM channels c JOIN records r ON r.id = c.record_id WHERE c.id = ?1", [sid(id.0)], |r| r.get(0))
            .optional()?;
        Ok(line
            .and_then(|l| Envelope::from_line(&l).ok())
            .and_then(|e| e.data_as().ok()))
    }

    /// Latest record of `(type, key)`.
    pub fn latest(&self, record_type: &str, key: &str) -> Result<Option<Envelope>> {
        let line: Option<String> = self
            .conn
            .query_row(
                "SELECT line FROM records WHERE type = ?1 AND key = ?2 ORDER BY observed_at DESC, id DESC LIMIT 1",
                params![record_type, key],
                |r| r.get(0),
            )
            .optional()?;
        Ok(match line {
            Some(l) => Some(Envelope::from_line(&l)?),
            None => None,
        })
    }

    /// Messages in a channel (or all channels if `None`), newest first.
    pub fn messages(
        &self,
        channel: Option<Snowflake>,
        f: &MessageFilter,
        offset: u64,
        limit: u64,
    ) -> Result<Vec<MessageRow>> {
        let mut args = Vec::new();
        let chan = match channel {
            Some(c) => {
                args.push(SqlValue::Integer(sid(c.0)));
                "m.channel_id = ?1".to_owned()
            },
            None => "1 = 1".to_owned(),
        };
        let w = filter_sql(f, &mut args);
        args.push(SqlValue::Integer(i64::try_from(limit).unwrap_or(i64::MAX)));
        let lim = args.len();
        args.push(SqlValue::Integer(i64::try_from(offset).unwrap_or(0)));
        let off = args.len();
        let sql = format!(
            "SELECT {MSG_COLS} {MSG_JOINS} WHERE {chan}{w} ORDER BY m.id DESC LIMIT ?{lim} OFFSET ?{off}"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(args), msg_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Count messages matching.
    pub fn count_messages(&self, channel: Option<Snowflake>, f: &MessageFilter) -> Result<u64> {
        let mut args = Vec::new();
        let chan = match channel {
            Some(c) => {
                args.push(SqlValue::Integer(sid(c.0)));
                "m.channel_id = ?1".to_owned()
            },
            None => "1 = 1".to_owned(),
        };
        let w = filter_sql(f, &mut args);
        let sql = format!(
            "SELECT COUNT(*) FROM messages m LEFT JOIN marks k ON k.message_id = m.id WHERE {chan}{w}"
        );
        let n: i64 = self
            .conn
            .query_row(&sql, rusqlite::params_from_iter(args), |r| r.get(0))?;
        Ok(u64::try_from(n).unwrap_or(0))
    }

    /// Ids of all messages matching (for bulk marking).
    pub fn message_ids(
        &self,
        channel: Option<Snowflake>,
        f: &MessageFilter,
    ) -> Result<Vec<Snowflake>> {
        let mut args = Vec::new();
        let chan = match channel {
            Some(c) => {
                args.push(SqlValue::Integer(sid(c.0)));
                "m.channel_id = ?1".to_owned()
            },
            None => "1 = 1".to_owned(),
        };
        let w = filter_sql(f, &mut args);
        let sql = format!(
            "SELECT m.id FROM messages m LEFT JOIN marks k ON k.message_id = m.id WHERE {chan}{w} ORDER BY m.id"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(args), |r| r.get::<_, i64>(0))?;
        Ok(rows.map(|r| r.map(uid)).collect::<rusqlite::Result<_>>()?)
    }

    /// A single message row.
    pub fn message(&self, id: Snowflake) -> Result<Option<MessageRow>> {
        let sql = format!("SELECT {MSG_COLS} {MSG_JOINS} WHERE m.id = ?1");
        Ok(self.conn.query_row(&sql, [sid(id.0)], msg_row).optional()?)
    }

    /// Every captured revision of a message, oldest first, with sealed flags.
    pub fn message_revisions(
        &self,
        channel: Snowflake,
        id: Snowflake,
    ) -> Result<Vec<(Envelope, bool)>> {
        let mut stmt = self.conn.prepare(
            "SELECT line, sealed FROM records WHERE type = 'discord.message' AND key = ?1 ORDER BY observed_at, id",
        )?;
        let rows = stmt.query_map([format!("discord:message:{channel}:{id}")], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? != 0))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (line, sealed) = row?;
            out.push((Envelope::from_line(&line)?, sealed));
        }
        Ok(out)
    }

    /// Media referenced by a message and whether it has been fetched.
    pub fn message_blobs(&self, id: Snowflake) -> Result<Vec<MessageBlob>> {
        let mut stmt = self.conn.prepare(
            "SELECT mb.url_key, mb.role, COALESCE(mb.filename, b.filename), b.sha256, b.content_type, b.size
             FROM message_blobs mb LEFT JOIN blobs b ON b.url_key = mb.url_key WHERE mb.message_id = ?1 ORDER BY mb.role, mb.url_key",
        )?;
        let rows = stmt.query_map([sid(id.0)], |r| {
            Ok(MessageBlob {
                url_key: r.get(0)?,
                role: r.get(1)?,
                filename: r.get(2)?,
                sha256: r.get(3)?,
                content_type: r.get(4)?,
                size: r
                    .get::<_, Option<i64>>(5)?
                    .and_then(|s| u64::try_from(s).ok()),
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Reaction-user records for a message.
    pub fn reaction_records(&self, channel: Snowflake, id: Snowflake) -> Result<Vec<Envelope>> {
        let mut stmt = self.conn.prepare(
            "SELECT line FROM records WHERE type = 'discord.reaction_users' AND key LIKE ?1 ESCAPE '\\' ORDER BY observed_at",
        )?;
        let rows = stmt.query_map(
            [format!("discord:reaction\\_users:{channel}:{id}:%")],
            |r| r.get::<_, String>(0),
        )?;
        let mut out = Vec::new();
        for l in rows {
            out.push(Envelope::from_line(&l?)?);
        }
        Ok(out)
    }

    /// Set or clear a mark on messages.
    pub fn set_mark(&self, ids: &[Snowflake], mark: Mark, on: bool) -> Result<()> {
        let col = mark.col();
        let mut stmt = self.conn.prepare(&format!(
            "INSERT INTO marks (message_id, {col}) VALUES (?1, ?2) ON CONFLICT (message_id) DO UPDATE SET {col} = excluded.{col}"
        ))?;
        for id in ids {
            stmt.execute(params![sid(id.0), i64::from(on)])?;
        }
        Ok(())
    }

    /// Ids marked with `mark`.
    pub fn marked(&self, mark: Mark) -> Result<Vec<Snowflake>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT message_id FROM marks WHERE {} = 1 ORDER BY message_id",
            mark.col()
        ))?;
        let rows = stmt.query_map([], |r| r.get::<_, i64>(0))?;
        Ok(rows.map(|r| r.map(uid)).collect::<rusqlite::Result<_>>()?)
    }

    /// Up to `limit` unsealed records with row id > `after_id`, in id order
    /// (keyset pagination: memory stays bounded for any staging size).
    pub fn unsealed_page(&self, after_id: i64, limit: u32) -> Result<Vec<UnsealedRecord>> {
        let mut stmt = self.conn.prepare_cached("SELECT id, type, key, line FROM records WHERE sealed = 0 AND id > ?1 ORDER BY id LIMIT ?2")?;
        let rows = stmt.query_map(params![after_id, limit], |r| {
            Ok(UnsealedRecord {
                id: r.get(0)?,
                record_type: r.get(1)?,
                key: r.get(2)?,
                line: r.get(3)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Visit every unsealed record in id order, a page at a time.
    pub fn for_each_unsealed(
        &self,
        mut f: impl FnMut(&UnsealedRecord) -> Result<()>,
    ) -> Result<()> {
        let mut after = 0;
        loop {
            let page = self.unsealed_page(after, 2000)?;
            let Some(last) = page.last() else {
                return Ok(());
            };
            after = last.id;
            for r in &page {
                f(r)?;
            }
        }
    }

    /// Highest record row id (cheap progress counter).
    pub fn max_record_id(&self) -> Result<i64> {
        Ok(self
            .conn
            .query_row("SELECT COALESCE(MAX(id), 0) FROM records", [], |r| r.get(0))?)
    }

    /// Thread channels whose parent is `parent`.
    pub fn child_threads(&self, parent: Snowflake) -> Result<Vec<Snowflake>> {
        let mut stmt = self.conn.prepare(
            "SELECT id FROM channels WHERE parent_id = ?1 AND kind IN (10, 11, 12) ORDER BY id",
        )?;
        let rows = stmt.query_map([sid(parent.0)], |r| r.get::<_, i64>(0))?;
        Ok(rows.map(|r| r.map(uid)).collect::<rusqlite::Result<_>>()?)
    }

    /// Media url_keys referenced by archive-marked messages, and the
    /// message-scoped ones among them that are not fetched yet.
    pub fn selected_blob_keys(&self) -> Result<(std::collections::HashSet<String>, Vec<String>)> {
        let mut stmt = self.conn.prepare(
            "SELECT mb.message_id, mb.url_key, mb.role, b.sha256 FROM message_blobs mb JOIN marks k ON k.message_id = mb.message_id
             LEFT JOIN blobs b ON b.url_key = mb.url_key WHERE k.archive = 1",
        )?;
        let mut keys = std::collections::HashSet::new();
        let mut missing = Vec::new();
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<String>>(3)?,
            ))
        })?;
        for row in rows {
            let (mid, key, role, sha) = row?;
            if sha.is_none() && role != "avatar" {
                missing.push(format!("message {mid}: {key}"));
            }
            keys.insert(key);
        }
        Ok((keys, missing))
    }

    /// Page of messages strictly older than `before` (keyset, newest first).
    pub fn messages_before(
        &self,
        before: Option<Snowflake>,
        f: &MessageFilter,
        limit: u64,
    ) -> Result<Vec<MessageRow>> {
        let mut args = Vec::new();
        let cond = match before {
            Some(b) => {
                args.push(SqlValue::Integer(sid(b.0)));
                "m.id < ?1".to_owned()
            },
            None => "1 = 1".to_owned(),
        };
        let w = filter_sql(f, &mut args);
        args.push(SqlValue::Integer(i64::try_from(limit).unwrap_or(i64::MAX)));
        let lim = args.len();
        let sql = format!(
            "SELECT {MSG_COLS} {MSG_JOINS} WHERE {cond}{w} ORDER BY m.id DESC LIMIT ?{lim}"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(args), msg_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Blob `url_key`s referenced by a message.
    pub fn message_blob_keys(&self, id: Snowflake) -> Result<Vec<String>> {
        let mut stmt = self
            .conn
            .prepare("SELECT url_key FROM message_blobs WHERE message_id = ?1")?;
        let rows = stmt.query_map([sid(id.0)], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// `(sha256, sealed)` for a fetched blob url_key.
    pub fn blob_by_key(&self, url_key: &str) -> Result<Option<(String, bool)>> {
        Ok(self
            .conn
            .query_row(
                "SELECT b.sha256, r.sealed FROM blobs b JOIN records r ON r.id = b.record_id WHERE b.url_key = ?1",
                [url_key],
                |r| Ok((r.get(0)?, r.get::<_, i64>(1)? != 0)),
            )
            .optional()?)
    }

    /// Every sha256 referenced by any indexed `blob.fetched` record.
    pub fn all_blob_shas(&self) -> Result<std::collections::HashSet<String>> {
        let mut stmt = self.conn.prepare("SELECT DISTINCT sha256 FROM blobs")?;
        let rows = stmt.query_map([], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Gap summary.
    pub fn gaps(&self) -> Result<Vec<GapRow>> {
        let mut stmt = self.conn.prepare(
            "SELECT g.type, g.path, g.message, COUNT(*), MIN(r.key) FROM gaps g JOIN records r ON r.id = g.record_id
             GROUP BY g.type, g.path, g.message ORDER BY COUNT(*) DESC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(GapRow {
                record_type: r.get(0)?,
                path: r.get(1)?,
                message: r.get(2)?,
                count: r.get::<_, i64>(3)?.try_into().unwrap_or(0),
                example_key: r.get(4)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Overall statistics.
    pub fn stats(&self) -> Result<Stats> {
        let q = |sql: &str| -> Result<u64> {
            let n: i64 = self.conn.query_row(sql, [], |r| r.get(0))?;
            Ok(u64::try_from(n).unwrap_or(0))
        };
        Ok(Stats {
            records: q("SELECT COUNT(*) FROM records")?,
            unsealed: q("SELECT COUNT(*) FROM records WHERE sealed = 0")?,
            messages: q("SELECT COUNT(*) FROM messages")?,
            messages_sealed: q("SELECT COUNT(*) FROM messages WHERE sealed_any = 1")?,
            channels: q("SELECT COUNT(*) FROM channels")?,
            users: q("SELECT COUNT(*) FROM users")?,
            blobs: q("SELECT COUNT(*) FROM blobs")?,
            gaps: q("SELECT COUNT(DISTINCT type || path || message) FROM gaps")?,
        })
    }

    /// Fetch cursor of a channel: `(newest, oldest, backfill_done)`.
    pub fn channel_state(
        &self,
        id: Snowflake,
    ) -> Result<(Option<Snowflake>, Option<Snowflake>, bool)> {
        Ok(self
            .conn
            .query_row(
                "SELECT newest, oldest, backfill_done FROM channel_state WHERE channel_id = ?1",
                [sid(id.0)],
                |r| {
                    Ok((
                        r.get::<_, Option<i64>>(0)?.map(uid),
                        r.get::<_, Option<i64>>(1)?.map(uid),
                        r.get::<_, i64>(2)? != 0,
                    ))
                },
            )
            .optional()?
            .unwrap_or((None, None, false)))
    }

    /// Update a channel's fetch cursor.
    pub fn set_channel_state(
        &self,
        id: Snowflake,
        newest: Option<Snowflake>,
        oldest: Option<Snowflake>,
        backfill_done: bool,
        error: Option<&str>,
    ) -> Result<()> {
        self.conn.execute(
            "INSERT INTO channel_state (channel_id, newest, oldest, backfill_done, last_fetch, error) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT (channel_id) DO UPDATE SET newest = excluded.newest, oldest = excluded.oldest,
               backfill_done = excluded.backfill_done, last_fetch = excluded.last_fetch, error = excluded.error",
            params![
                sid(id.0),
                newest.map(|n| sid(n.0)),
                oldest.map(|o| sid(o.0)),
                i64::from(backfill_done),
                jiff::Timestamp::now().to_string(),
                error
            ],
        )?;
        Ok(())
    }

    /// Guild roles + own member roles, as raw records (for permission math).
    pub fn member_roles(
        &self,
        guild: Snowflake,
        user: Snowflake,
    ) -> Result<Option<Vec<Snowflake>>> {
        let roles: Option<String> = self
            .conn
            .query_row(
                "SELECT roles FROM members WHERE guild_id = ?1 AND user_id = ?2",
                [sid(guild.0), sid(user.0)],
                |r| r.get(0),
            )
            .optional()?;
        Ok(roles.and_then(|r| serde_json::from_str(&r).ok()))
    }

    /// Ids of users the account has a relationship with or shares a DM/group DM with.
    pub fn people(&self) -> Result<Vec<Snowflake>> {
        let mut out: Vec<Snowflake> = Vec::new();
        let mut stmt = self.conn.prepare("SELECT user_id FROM relationships")?;
        for r in stmt.query_map([], |r| r.get::<_, i64>(0))? {
            out.push(uid(r?));
        }
        for c in self.channels()? {
            if matches!(c.kind, channel_type::DM | channel_type::GROUP_DM)
                && let Some(v) = self.channel_view(c.id)?
            {
                out.extend(v.recipients.iter().map(|u| u.id));
            }
        }
        // Everyone who wrote in a conversation, including people who left.
        let mut stmt = self.conn.prepare(
            "SELECT DISTINCT m.author_id FROM messages m JOIN channels c ON c.id = m.channel_id WHERE c.kind IN (1, 3)",
        )?;
        for r in stmt.query_map([], |r| r.get::<_, i64>(0))? {
            out.push(uid(r?));
        }
        out.sort();
        out.dedup();
        Ok(out)
    }

    /// The newest record of `ty` whose key starts with `key_prefix`:
    /// `(observed_at, envelope line)`.
    pub fn newest_record_with_prefix(
        &self,
        ty: &str,
        key_prefix: &str,
    ) -> Result<Option<(String, String)>> {
        let pattern = format!(
            "{}%",
            key_prefix
                .replace('\\', "\\\\")
                .replace('%', "\\%")
                .replace('_', "\\_")
        );
        Ok(self
            .conn
            .query_row(
                "SELECT observed_at, line FROM records WHERE type = ?1 AND key LIKE ?2 ESCAPE '\\'
                 ORDER BY observed_at DESC, id DESC LIMIT 1",
                params![ty, pattern],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
    }

    /// Ids of messages in `channel` with `lo <= id < hi` (`hi` open when `None`).
    pub fn message_ids_between(
        &self,
        channel: Snowflake,
        lo: Snowflake,
        hi: Option<Snowflake>,
    ) -> Result<Vec<Snowflake>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT id FROM messages WHERE channel_id = ?1 AND id >= ?2 AND id < ?3 ORDER BY id",
        )?;
        let hi = hi.map_or(i64::MAX, |h| sid(h.0));
        let rows = stmt.query_map(params![sid(channel.0), sid(lo.0), hi], |r| {
            r.get::<_, i64>(0)
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(uid(r?));
        }
        Ok(out)
    }

    /// Known message ids in `channel` between `lo` and `hi` inclusive.
    pub fn message_ids_in_range(
        &self,
        channel: Snowflake,
        lo: Snowflake,
        hi: Snowflake,
    ) -> Result<u64> {
        let n: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM messages WHERE channel_id = ?1 AND id BETWEEN ?2 AND ?3",
            params![sid(channel.0), sid(lo.0), sid(hi.0)],
            |r| r.get(0),
        )?;
        Ok(u64::try_from(n).unwrap_or(0))
    }
}

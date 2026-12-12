//! Ingesting envelopes into the index.

use ostrakon_discord::Snowflake;
use ostrakon_discord::capture::BlobFetched;
use ostrakon_discord::capture::media_refs;
use ostrakon_discord::model::gaps::validate;
use ostrakon_discord::model::view::ChannelView;
use ostrakon_discord::model::view::GuildView;
use ostrakon_discord::model::view::MemberView;
use ostrakon_discord::model::view::MessageView;
use ostrakon_discord::model::view::RelationshipView;
use ostrakon_discord::model::view::UserView;
use ostrakon_format::envelope::Envelope;
use ostrakon_format::envelope::format_ts;
use rusqlite::OptionalExtension;
use rusqlite::params;
use serde::Deserialize;

use crate::Index;
use crate::Result;
use crate::sid;
use ostrakon_discord::profile::url_key;

/// Outcome of ingesting one record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ingested {
    /// Row id in `records`.
    pub record_id: i64,
    /// True if this identity was not in the index before.
    pub new: bool,
}

#[derive(Deserialize)]
struct DeleteAction {
    phase: String,
    ok: bool,
    #[serde(default)]
    detail: Option<String>,
    #[serde(default)]
    already_gone: bool,
}

#[derive(Deserialize)]
struct Absent {
    #[serde(default)]
    reason: Option<String>,
}

/// `action.*` and `observation.*` records are events: each one is kept.
fn is_event(record_type: &str) -> bool {
    record_type.starts_with("action.")
        || record_type.starts_with("observation.")
        || record_type.starts_with("note.")
}

/// `source.representation` (default `full`).
fn representation(env: &Envelope) -> String {
    env.source
        .get("representation")
        .and_then(|v| v.as_str())
        .unwrap_or("full")
        .to_owned()
}

/// Parse `discord:message:<channel>:<id>`.
pub fn parse_message_key(key: &str) -> Option<(Snowflake, Snowflake)> {
    let rest = key.strip_prefix("discord:message:")?;
    let (c, m) = rest.split_once(':')?;
    Some((c.parse().ok()?, m.parse().ok()?))
}

impl Index {
    /// Ingest one envelope. `sealed` = it comes from a sealed bundle.
    pub fn ingest(
        &self,
        env: &Envelope,
        sealed: bool,
        bundle_id: Option<&str>,
    ) -> Result<Ingested> {
        let observed = format_ts(env.observed_at);
        let rep = representation(env);
        let account = env
            .source
            .get("account")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_owned();
        // 1. The very same observation again (e.g. staged copy of a sealed record).
        let same: Option<(i64, bool)> = self
            .conn
            .query_row(
                "SELECT id, sealed FROM records WHERE type = ?1 AND key = ?2 AND fingerprint = ?3 AND observed_at = ?4 AND account = ?5",
                params![env.record_type, env.key, env.fingerprint, observed, account],
                |r| Ok((r.get(0)?, r.get::<_, i64>(1)? != 0)),
            )
            .optional()?;
        // 2. Unchanged since the previous observation of the same thing in the
        //    same representation by the same account (FORMAT.md §5.2). Events
        //    are never collapsed.
        let unchanged = if same.is_none() && !is_event(&env.record_type) {
            self.conn
                .query_row(
                    "SELECT id, sealed, fingerprint FROM records WHERE type = ?1 AND key = ?2 AND rep = ?3 AND account = ?5 AND observed_at <= ?4
                     ORDER BY observed_at DESC, id DESC LIMIT 1",
                    params![env.record_type, env.key, rep, observed, account],
                    |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)? != 0, r.get::<_, String>(2)?)),
                )
                .optional()?
                .filter(|(_, _, fp)| *fp == env.fingerprint)
                .map(|(id, sealed, _)| (id, sealed))
        } else {
            None
        };
        if let Some((id, was_sealed)) = same.or(unchanged) {
            if sealed && !was_sealed {
                self.conn.execute(
                    "UPDATE records SET sealed = 1, bundle_id = ?2 WHERE id = ?1",
                    params![id, bundle_id],
                )?;
                self.refresh_message_flags(&env.key)?;
            }
            return Ok(Ingested {
                record_id: id,
                new: false,
            });
        }
        let line = env.to_line()?;
        self.conn.execute(
            "INSERT INTO records (type, key, fingerprint, observed_at, rep, sealed, bundle_id, line, account) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![env.record_type, env.key, env.fingerprint, observed, rep, i64::from(sealed), bundle_id, line, account],
        )?;
        let id = self.conn.last_insert_rowid();
        if let Some(g) = validate(&env.record_type, env.data.get()) {
            self.conn.execute(
                "INSERT OR REPLACE INTO gaps (record_id, type, path, message) VALUES (?1, ?2, ?3, ?4)",
                params![id, g.record_type, g.path, g.message],
            )?;
        }
        if self.is_latest(&env.record_type, &env.key, id)? {
            self.project(env, id)?;
        }
        if env.record_type == "discord.message" {
            self.refresh_message_flags(&env.key)?;
        }
        Ok(Ingested {
            record_id: id,
            new: true,
        })
    }

    /// True if record `id` is the current view of `(type, key)`: the newest
    /// `full` observation if there is one, else the newest of any kind (§8).
    fn is_latest(&self, record_type: &str, key: &str, id: i64) -> Result<bool> {
        let newest: i64 = self.conn.query_row(
            "SELECT id FROM records WHERE type = ?1 AND key = ?2 ORDER BY rep = 'full' DESC, observed_at DESC, id DESC LIMIT 1",
            params![record_type, key],
            |r| r.get(0),
        ).optional()?.unwrap_or(id);
        Ok(newest == id)
    }

    fn refresh_message_flags(&self, key: &str) -> Result<()> {
        let Some((_, mid)) = parse_message_key(key) else {
            return Ok(());
        };
        self.conn.execute(
            "UPDATE messages SET
               revisions = (SELECT COUNT(DISTINCT fingerprint) FROM records WHERE type = 'discord.message' AND key = ?2),
               sealed_any = EXISTS (SELECT 1 FROM records WHERE type = 'discord.message' AND key = ?2 AND sealed = 1),
               pending = (SELECT sealed = 0 FROM records WHERE id = messages.record_id)
             WHERE id = ?1",
            params![sid(mid.0), key],
        )?;
        Ok(())
    }

    fn project(&self, env: &Envelope, id: i64) -> Result<()> {
        let data = env.data.get();
        match env.record_type.as_str() {
            "discord.user" => {
                if let Ok(u) = serde_json::from_str::<UserView>(data) {
                    self.upsert_user(&u, id)?;
                }
            },
            "discord.relationship" => {
                if let Ok(r) = serde_json::from_str::<RelationshipView>(data) {
                    self.upsert_user(&r.user, id)?;
                    self.conn.execute(
                        "INSERT OR REPLACE INTO relationships (user_id, kind, nickname, since) VALUES (?1, ?2, ?3, ?4)",
                        params![sid(r.id.0), r.kind, r.nickname, r.since],
                    )?;
                }
            },
            "discord.user_profile" => {
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(data) {
                    self.project_profile(&v, id)?;
                }
            },
            "discord.notes" => {
                if let Ok(serde_json::Value::Object(map)) =
                    serde_json::from_str::<serde_json::Value>(data)
                {
                    // A notes record is the whole map: it replaces the previous one.
                    self.conn.execute("DELETE FROM notes", [])?;
                    for (user, note) in map {
                        if let (Ok(u), Some(n)) = (user.parse::<u64>(), note.as_str()) {
                            self.conn.execute(
                                "INSERT OR REPLACE INTO notes (user_id, note) VALUES (?1, ?2)",
                                params![sid(u), n],
                            )?;
                        }
                    }
                }
            },
            "discord.guild" => {
                if let Ok(g) = serde_json::from_str::<GuildView>(data) {
                    self.conn.execute(
                        "INSERT OR REPLACE INTO guilds (id, name, owner_id, record_id) VALUES (?1, ?2, ?3, ?4)",
                        params![sid(g.id.0), g.name, g.owner_id.map(|o| sid(o.0)), id],
                    )?;
                }
            },
            "discord.member" => {
                let mut parts = env.key.trim_start_matches("discord:member:").split(':');
                if let (Some(g), Some(u), Ok(m)) = (
                    parts.next(),
                    parts.next(),
                    serde_json::from_str::<MemberView>(data),
                ) {
                    let roles = serde_json::to_string(&m.roles)?;
                    if let (Ok(g), Ok(u)) = (g.parse::<u64>(), u.parse::<u64>()) {
                        self.conn.execute(
                            "INSERT OR REPLACE INTO members (guild_id, user_id, roles) VALUES (?1, ?2, ?3)",
                            params![sid(g), sid(u), roles],
                        )?;
                    }
                }
            },
            "discord.channel" => {
                if let Ok(c) = serde_json::from_str::<ChannelView>(data) {
                    for r in &c.recipients {
                        self.upsert_user_if_absent(r, id)?;
                    }
                    self.conn.execute(
                        "INSERT OR REPLACE INTO channels (id, kind, guild_id, parent_id, name, position, last_message_id, record_id)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                        params![
                            sid(c.id.0), c.kind, c.guild_id.map(|g| sid(g.0)), c.parent_id.map(|p| sid(p.0)), c.name,
                            c.position, c.last_message_id.map(|m| sid(m.0)), id
                        ],
                    )?;
                }
            },
            "discord.message" => {
                if let Ok(m) = serde_json::from_str::<MessageView>(data) {
                    self.project_message(&m, id)?;
                }
            },
            "blob.fetched" => {
                if let Ok(b) = serde_json::from_str::<BlobFetched>(data) {
                    self.conn.execute(
                        "INSERT OR REPLACE INTO blobs (url_key, sha256, size, content_type, filename, role, record_id)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                        params![b.url_key, b.sha256, i64::try_from(b.size).unwrap_or(i64::MAX), b.content_type, b.filename, b.role.as_str(), id],
                    )?;
                }
            },
            "observation.absent" => {
                let a: Absent = serde_json::from_str(data).unwrap_or(Absent { reason: None });
                self.conn.execute(
                    "INSERT OR REPLACE INTO absences (key, observed_at, reason) VALUES (?1, ?2, ?3)",
                    params![env.key, format_ts(env.observed_at), a.reason],
                )?;
                if let Some((_, m)) = parse_message_key(&env.key) {
                    self.set_liveness(m, false, &format_ts(env.observed_at))?;
                }
            },
            "action.delete" => {
                if let (Ok(a), Some((_, m))) = (
                    serde_json::from_str::<DeleteAction>(data),
                    parse_message_key(&env.key),
                ) {
                    let state = match (a.phase.as_str(), a.ok, a.already_gone) {
                        ("intent", _, _) => "intent",
                        (_, true, true) => "already_gone",
                        (_, true, false) => "deleted",
                        _ => "failed",
                    };
                    let current: Option<String> = self
                        .conn
                        .query_row(
                            "SELECT state FROM deletions WHERE message_id = ?1",
                            [sid(m.0)],
                            |r| r.get(0),
                        )
                        .optional()?;
                    // An intent never overwrites a recorded result.
                    if !(state == "intent" && current.as_deref().is_some_and(|c| c != "intent")) {
                        self.conn.execute(
                            "INSERT OR REPLACE INTO deletions (message_id, state, at, detail) VALUES (?1, ?2, ?3, ?4)",
                            params![sid(m.0), state, format_ts(env.observed_at), a.detail],
                        )?;
                    }
                    if matches!(state, "deleted" | "already_gone") {
                        self.set_liveness(m, false, &format_ts(env.observed_at))?;
                    }
                }
            },
            _ => {},
        }
        Ok(())
    }

    fn project_profile(&self, v: &serde_json::Value, id: i64) -> Result<()> {
        let Some(user) = v
            .get("user")
            .and_then(|u| serde_json::from_value::<UserView>(u.clone()).ok())
        else {
            return Ok(());
        };
        self.upsert_user(&user, id)?;
        let s = |p: &str| {
            v.pointer(p)
                .and_then(|x| x.as_str())
                .filter(|x| !x.is_empty())
        };
        let connections: Vec<serde_json::Value> = v
            .get("connected_accounts")
            .and_then(|c| c.as_array())
            .map(|a| {
                a.iter()
                    .map(|c| {
                        serde_json::json!({"type": c.get("type"), "name": c.get("name"), "verified": c.get("verified")})
                    })
                    .collect()
            })
            .unwrap_or_default();
        self.conn.execute(
            "INSERT OR REPLACE INTO profiles (user_id, bio, pronouns, legacy_username, banner, connections, mutual_friends, mutual_guilds, record_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                sid(user.id.0),
                s("/user_profile/bio").or_else(|| s("/user/bio")),
                s("/user_profile/pronouns"),
                s("/legacy_username"),
                s("/user/banner"),
                serde_json::to_string(&connections)?,
                v.get("mutual_friends_count")
                    .and_then(|x| x.as_i64())
                    .or_else(|| v.get("mutual_friends").and_then(|x| x.as_array()).map(|a| a.len() as i64)),
                v.get("mutual_guilds").and_then(|x| x.as_array()).map(|a| a.len() as i64),
                id
            ],
        )?;
        Ok(())
    }

    fn upsert_user(&self, u: &UserView, id: i64) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO users (id, username, global_name, avatar, record_id) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![sid(u.id.0), u.username, u.global_name, u.avatar, id],
        )?;
        Ok(())
    }

    fn upsert_user_if_absent(&self, u: &UserView, id: i64) -> Result<()> {
        self.conn.execute(
            "INSERT OR IGNORE INTO users (id, username, global_name, avatar, record_id) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![sid(u.id.0), u.username, u.global_name, u.avatar, id],
        )?;
        Ok(())
    }

    fn project_message(&self, m: &MessageView, id: i64) -> Result<()> {
        self.upsert_user_if_absent(&m.author, id)?;
        let refs = media_refs(m);
        let mid = sid(m.id.0);
        let old: Option<String> = self
            .conn
            .query_row("SELECT content FROM messages WHERE id = ?1", [mid], |r| {
                r.get(0)
            })
            .optional()?;
        if let Some(old) = old {
            self.conn.execute(
                "INSERT INTO messages_fts (messages_fts, rowid, content) VALUES ('delete', ?1, ?2)",
                params![mid, old],
            )?;
        }
        let n_media = refs.iter().filter(|r| r.role.is_message_scoped()).count();
        self.conn.execute(
            "INSERT INTO messages (id, channel_id, author_id, kind, ts, content, edited, n_attach, n_media, record_id, ref_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
             ON CONFLICT (id) DO UPDATE SET channel_id = excluded.channel_id, author_id = excluded.author_id, kind = excluded.kind,
               ts = excluded.ts, content = excluded.content, edited = excluded.edited, n_attach = excluded.n_attach,
               n_media = excluded.n_media, record_id = excluded.record_id, ref_id = excluded.ref_id",
            params![
                mid, sid(m.channel_id.0), sid(m.author.id.0), m.kind, m.timestamp, m.content,
                i64::from(m.edited_timestamp.is_some()), m.attachments.len() as i64, n_media as i64, id,
                m.reference_id().map(|r| sid(r.0))
            ],
        )?;
        self.conn.execute(
            "INSERT INTO messages_fts (rowid, content) VALUES (?1, ?2)",
            params![mid, m.content],
        )?;
        self.conn
            .execute("DELETE FROM message_blobs WHERE message_id = ?1", [mid])?;
        for r in refs {
            self.conn.execute(
                "INSERT OR IGNORE INTO message_blobs (message_id, url_key, role, filename) VALUES (?1, ?2, ?3, ?4)",
                params![mid, url_key(&r.url), r.role.as_str(), r.filename],
            )?;
        }
        Ok(())
    }

    /// Record a liveness observation for a message.
    pub fn set_liveness(&self, message: Snowflake, live: bool, at: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO liveness (message_id, live, checked_at) VALUES (?1, ?2, ?3)
             ON CONFLICT (message_id) DO UPDATE SET live = excluded.live, checked_at = excluded.checked_at
             WHERE excluded.checked_at >= liveness.checked_at",
            params![sid(message.0), i64::from(live), at],
        )?;
        Ok(())
    }

    /// Mark records as sealed in `bundle_id`.
    pub fn mark_sealed(&self, record_ids: &[i64], bundle_id: &str) -> Result<()> {
        let mut stmt = self
            .conn
            .prepare("UPDATE records SET sealed = 1, bundle_id = ?2 WHERE id = ?1 RETURNING key")?;
        for id in record_ids {
            let key: Option<String> = stmt
                .query_row(params![id, bundle_id], |r| r.get(0))
                .optional()?;
            if let Some(k) = key {
                self.refresh_message_flags(&k)?;
            }
        }
        Ok(())
    }
}

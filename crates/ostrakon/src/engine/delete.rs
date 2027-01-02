//! Selective deletion with the archive-before-delete invariant.

use std::collections::BTreeMap;

use ostrakon_discord::Snowflake;
use ostrakon_discord::capture::Capturer;
use ostrakon_discord::capture::Sink;
use ostrakon_discord::client::Client;
use ostrakon_discord::model::deletability::Deletability;
use ostrakon_discord::model::deletability::deletability;
use ostrakon_discord::model::view::channel_type;
use ostrakon_index::Mark;
use ostrakon_index::MessageRow;

use super::Reporter;
use super::StagingSink;
use super::Workspace;
use super::commit::commit_scoped;
use super::fetch::FetchOptions;
use super::fetch::fetch_channel;
use super::fetch::fetch_missing_media;
use super::live::check_live_now;

/// Why a message is (not) eligible.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Will be deleted.
    Delete(Deletability),
    /// Blocked.
    Blocked(String),
    /// Already deleted / gone.
    AlreadyGone,
}

/// Work done before deleting a planned message (in its conversation's cycle).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Prepare {
    /// A revision newer than the archived one will be archived.
    NewerRevision,
    /// Media will be fetched and/or archived.
    Media,
    /// This reply to the message will be archived.
    Reply(Snowflake),
}

/// One planned item.
#[derive(Debug, Clone)]
pub struct PlanItem {
    /// Message.
    pub message: MessageRow,
    /// Verdict.
    pub verdict: Verdict,
    /// What will be archived first (deletable items only).
    pub prepare: Vec<Prepare>,
}

/// Deletion plan.
#[derive(Debug, Default)]
pub struct Plan {
    /// Items.
    pub items: Vec<PlanItem>,
}

impl Plan {
    /// Items that will be deleted.
    pub fn deletable(&self) -> impl Iterator<Item = &PlanItem> {
        self.items
            .iter()
            .filter(|i| matches!(i.verdict, Verdict::Delete(_)))
    }

    /// Counts by verdict label.
    pub fn summary(&self) -> Vec<(String, u64)> {
        let mut m = std::collections::BTreeMap::<String, u64>::new();
        for i in &self.items {
            let k = match &i.verdict {
                Verdict::Delete(d) => format!("delete ({})", d.label()),
                Verdict::Blocked(r) => format!("blocked: {r}"),
                Verdict::AlreadyGone => "already gone".into(),
            };
            *m.entry(k).or_default() += 1;
            for p in &i.prepare {
                let k = match p {
                    Prepare::NewerRevision => "first: archive newer revision",
                    Prepare::Media => "first: archive media",
                    Prepare::Reply(_) => "first: archive a reply",
                };
                *m.entry(k.to_owned()).or_default() += 1;
            }
        }
        m.into_iter().collect()
    }
}

/// Replies (or forwards) of `m` that are still on Discord as far as we know
/// and whose latest captured revision is not sealed. Deleting `m` before they
/// are archived would lose the copy of `m` Discord embeds in them.
pub fn unarchived_replies(ws: &Workspace, m: &MessageRow) -> anyhow::Result<Vec<Snowflake>> {
    Ok(ws
        .index
        .referrers(m.id)?
        .into_iter()
        .filter(|r| {
            let gone = r.live == Some(false)
                || matches!(r.deletion.as_deref(), Some("deleted" | "already_gone"));
            !gone && (!r.sealed_any || r.pending)
        })
        .map(|r| r.id)
        .collect())
}

/// Check the archive-before-delete invariant for one message, immediately
/// before deleting it: its latest captured revision is sealed, every
/// message-scoped blob it references is sealed and re-hashes correctly (or is
/// proven gone at the source), and every known reply to it is archived
/// (ADR 0006).
pub fn archive_invariant(ws: &Workspace, m: &MessageRow) -> anyhow::Result<Result<(), String>> {
    if !m.sealed_any {
        return Ok(Err("not archived".into()));
    }
    if m.pending {
        return Ok(Err("latest revision not archived".into()));
    }
    for b in ws.index.message_blobs(m.id)? {
        if b.role == "avatar" {
            continue;
        }
        match ws.index.blob_by_key(&b.url_key)? {
            // Gone at the source, and the archive holds the proof: keeping the
            // message on Discord would not bring the file back.
            None if ws.index.blob_unavailable(&b.url_key)?.is_some() => {},
            None => {
                return Ok(Err(format!(
                    "media not fetched: {}",
                    b.filename.unwrap_or(b.url_key)
                )));
            },
            Some((_, false)) => return Ok(Err("media not archived".into())),
            Some((sha, true)) => {
                if let Err(e) = ws.repo.blobs().verify(&sha) {
                    return Ok(Err(format!("archived media failed verification: {e}")));
                }
            },
        }
    }
    if let Some(r) = unarchived_replies(ws, m)?.first() {
        return Ok(Err(format!("reply {r} is not archived")));
    }
    if let Some(p) = ws.index.reactor_gaps(m.channel_id, m.id)?.first() {
        return Ok(Err(format!("who reacted is not archived: {p}")));
    }
    if let Some(p) = ws.index.poll_gaps(m.channel_id, m.id)?.first() {
        return Ok(Err(format!("who voted is not archived: {p}")));
    }
    Ok(Ok(()))
}

/// Build a plan for `ids`. Only DMs and group DMs are in scope.
///
/// A message is planned for deletion once some revision of it is archived and
/// Discord allows the deletion. Work that `execute` does first, per
/// conversation, is reported in [`PlanItem::prepare`]: archiving a newer
/// revision, its media, and any replies to it.
pub fn plan(ws: &Workspace, ids: &[Snowflake], allow_moderation: bool) -> anyhow::Result<Plan> {
    let me = ws
        .me()?
        .ok_or_else(|| anyhow::anyhow!("run `discover` first"))?;
    let mut plan = Plan::default();
    for id in ids {
        let Some(m) = ws.index.message(*id)? else {
            continue;
        };
        let channel = ws.index.channel_view(m.channel_id)?;
        let ckind = channel.as_ref().map_or(255, |c| c.kind);
        let mut prepare = Vec::new();
        let verdict = if matches!(m.deletion.as_deref(), Some("deleted" | "already_gone")) {
            Verdict::AlreadyGone
        } else if !matches!(ckind, channel_type::DM | channel_type::GROUP_DM) {
            Verdict::Blocked("not a DM or group DM (out of scope)".into())
        } else if !m.sealed_any {
            Verdict::Blocked("not archived".into())
        } else if let Some(p) = ws.index.reactor_gaps(m.channel_id, m.id)?.first() {
            // Reactor lists are fetched by `fetch --refresh --reactions`,
            // not by the deletion cycle: block until they are archived.
            Verdict::Blocked(format!("who reacted is not archived: {p}"))
        } else if let Some(p) = ws.index.poll_gaps(m.channel_id, m.id)?.first() {
            Verdict::Blocked(format!("who voted is not archived: {p}"))
        } else {
            let d = deletability(me.0, m.author_id.0, m.kind, ckind, false);
            if d.allowed(allow_moderation) {
                if m.pending {
                    prepare.push(Prepare::NewerRevision);
                }
                let mut media_pending = false;
                for b in ws.index.message_blobs(m.id)? {
                    if b.role == "avatar" {
                        continue;
                    }
                    media_pending |= match ws.index.blob_by_key(&b.url_key)? {
                        Some((_, sealed)) => !sealed,
                        None => ws.index.blob_unavailable(&b.url_key)?.is_none(),
                    };
                }
                if media_pending {
                    prepare.push(Prepare::Media);
                }
                prepare.extend(unarchived_replies(ws, &m)?.into_iter().map(Prepare::Reply));
                Verdict::Delete(d)
            } else {
                Verdict::Blocked(format!("not deletable: {}", d.label()))
            }
        };
        plan.items.push(PlanItem {
            message: m,
            verdict,
            prepare,
        });
    }
    Ok(plan)
}

/// Delete summary.
#[derive(Debug, Default, Clone, Copy)]
pub struct DeleteReport {
    /// Deleted now.
    pub deleted: u64,
    /// Were already gone.
    pub already_gone: u64,
    /// Failed (non-fatal).
    pub failed: u64,
    /// Skipped at the last check (invariant not met).
    pub skipped: u64,
    /// Replies archived automatically before deleting what they reply to.
    pub replies_archived: u64,
    /// Conversations processed.
    pub conversations: u64,
}

/// Execute a plan, one conversation at a time (and at most [`SHARD_MAX`]
/// messages per cycle). Reading and deleting cannot be atomic, so each
/// conversation gets its own short cycle:
///
/// 1. catch up on new messages and re-read the targets (edits, deletions);
/// 2. archive what deleting would otherwise lose: newer revisions of the
///    targets, their media, and every reply to them; seal;
/// 3. delete each target only if [`archive_invariant`] holds right then,
///    with an `action.delete` intent made durable before the request and a
///    result after;
/// 4. catch up again and archive replies that raced with the deletes; seal
///    (including the audit records).
///
/// Stops on breaker/cancel/budget.
pub fn execute(
    ws: &Workspace,
    client: &Client,
    plan: &Plan,
    rep: &dyn Reporter,
) -> anyhow::Result<DeleteReport> {
    let repo = ws.repo.clone();
    let cap = super::capturer(ws, client, repo.blobs())?;
    let mut sealer = ws.second_handle()?;
    let mut out = DeleteReport::default();
    let mut shards: BTreeMap<Snowflake, Vec<Snowflake>> = BTreeMap::new();
    for item in plan.deletable() {
        shards
            .entry(item.message.channel_id)
            .or_default()
            .push(item.message.id);
    }
    let catch_up = FetchOptions {
        threads: false,
        ..FetchOptions::default()
    };
    let total: u64 = shards.values().map(|v| v.len() as u64).sum();
    let mut done = 0u64;
    let shards = shards.into_iter().flat_map(|(channel, ids)| {
        ids.chunks(SHARD_MAX)
            .map(|c| (channel, c.to_vec()))
            .collect::<Vec<_>>()
    });
    let mut last_channel = None;
    for (channel, targets) in shards {
        if last_channel != Some(channel) {
            out.conversations += 1;
            last_channel = Some(channel);
        }
        let name = ws
            .index
            .channel_view(channel)?
            .and_then(|c| c.name)
            .unwrap_or_else(|| channel.to_string());
        rep.log(format!("conversation {name}: {} to delete", targets.len()));

        // 1. Catch up and re-read.
        fetch_channel(ws, &cap, channel, &catch_up, rep)?;
        check_live_now(ws, client, &targets, rep)?;
        fetch_missing_media(ws, &cap, &targets, rep)?;

        // 2. Archive everything deleting could lose, then seal.
        let replies = archive_context(ws, &targets)?;
        out.replies_archived += replies;
        commit_scoped(
            &mut sealer,
            &format!("before deleting in {name}"),
            Some(channel),
            rep,
        )?;

        // 3. Delete, re-checking each message immediately before.
        let mut sink = ws.sink()?;
        for id in &targets {
            done += 1;
            let Some(m) = ws.index.message(*id)? else {
                continue;
            };
            if m.live == Some(false)
                || matches!(m.deletion.as_deref(), Some("deleted" | "already_gone"))
            {
                out.already_gone += 1;
                continue;
            }
            if let Err(reason) = archive_invariant(ws, &m)? {
                out.skipped += 1;
                rep.log(format!("skip {}: {reason}", m.id));
                continue;
            }
            delete_one(&cap, &mut sink, &m, &mut out, rep)?;
            rep.progress("deleted", done, Some(total));
        }
        drop(sink);

        // 4. Catch up again: archive replies that raced with the deletes.
        fetch_channel(ws, &cap, channel, &catch_up, rep)?;
        let late = archive_context(ws, &targets)?;
        if late > 0 {
            rep.log(format!(
                "  {late} replies arrived during deletion; archived"
            ));
        }
        out.replies_archived += late;
        commit_scoped(
            &mut sealer,
            &format!("deleted in {name} (audit)"),
            Some(channel),
            rep,
        )?;
    }
    Ok(out)
}

/// Most messages deleted per read-archive-delete cycle, so the gap between
/// re-reading a conversation and deleting from it stays a few minutes.
pub const SHARD_MAX: usize = 100;

/// Mark targets and their unarchived replies for archiving; returns the
/// number of replies marked.
fn archive_context(ws: &Workspace, targets: &[Snowflake]) -> anyhow::Result<u64> {
    let mut mark = Vec::new();
    let mut replies = 0;
    for id in targets {
        if let Some(m) = ws.index.message(*id)? {
            mark.push(m.id);
            let r = unarchived_replies(ws, &m)?;
            replies += r.len() as u64;
            mark.extend(r);
        }
    }
    ws.index.set_mark(&mark, Mark::Archive, true)?;
    Ok(replies)
}

fn delete_one(
    cap: &Capturer<'_>,
    sink: &mut StagingSink<'_>,
    m: &MessageRow,
    out: &mut DeleteReport,
    rep: &dyn Reporter,
) -> anyhow::Result<()> {
    let key = format!("discord:message:{}:{}", m.channel_id, m.id);
    let route = "/channels/{channel_id}/messages/{message_id}";
    // One id per attempt; the result carries it as `intent_id`.
    let attempt = ulid::Ulid::generate().to_string();
    sink.emit(cap.authored(
        "action.delete",
        key.clone(),
        route,
        &serde_json::json!({"event_id": attempt.clone(), "phase": "intent", "ok": false}),
    )?)?;
    sink.checkpoint()?;
    let result = cap.delete_message(m.channel_id, m.id);
    let mut data = match &result {
        Ok(true) => {
            out.deleted += 1;
            serde_json::json!({"phase": "result", "ok": true, "http_status": 204})
        },
        Ok(false) => {
            out.already_gone += 1;
            serde_json::json!({"phase": "result", "ok": true, "already_gone": true, "http_status": 404, "code": 10008})
        },
        Err(e) => {
            out.failed += 1;
            serde_json::json!({"phase": "result", "ok": false, "http_status": e.status(), "code": e.code(), "detail": e.to_string()})
        },
    };
    data["event_id"] = serde_json::json!(ulid::Ulid::generate().to_string());
    data["intent_id"] = serde_json::json!(attempt);
    sink.emit(cap.authored("action.delete", key, route, &data)?)?;
    sink.checkpoint()?;
    if let Err(e) = result {
        if e.is_fatal() {
            return Err(e.into());
        }
        rep.log(format!("delete {} failed: {e}", m.id));
    }
    Ok(())
}

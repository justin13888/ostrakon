//! Selective deletion with the archive-before-delete invariant.

use ostrakon_discord::Snowflake;
use ostrakon_discord::capture::Capturer;
use ostrakon_discord::capture::Sink;
use ostrakon_discord::client::Client;
use ostrakon_discord::model::deletability::Deletability;
use ostrakon_discord::model::deletability::deletability;
use ostrakon_discord::model::permissions;
use ostrakon_index::MessageRow;

use super::Reporter;
use super::Workspace;
use super::discover::channel_perms;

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

/// One planned item.
#[derive(Debug, Clone)]
pub struct PlanItem {
    /// Message.
    pub message: MessageRow,
    /// Verdict.
    pub verdict: Verdict,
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
        }
        m.into_iter().collect()
    }
}

/// Check the archive-before-delete invariant for one message: its latest
/// captured revision is sealed, and every message-scoped blob it references
/// is sealed and re-hashes correctly.
pub fn archive_invariant(ws: &Workspace, m: &MessageRow) -> anyhow::Result<Result<(), String>> {
    if !m.sealed_any {
        return Ok(Err("not archived".into()));
    }
    if m.pending {
        return Ok(Err("latest revision not archived (commit first)".into()));
    }
    for b in ws.index.message_blobs(m.id)? {
        if b.role == "avatar" {
            continue;
        }
        match ws.index.blob_by_key(&b.url_key)? {
            None => {
                return Ok(Err(format!(
                    "media not fetched: {}",
                    b.filename.unwrap_or(b.url_key)
                )));
            },
            Some((_, false)) => return Ok(Err("media not archived (commit first)".into())),
            Some((sha, true)) => {
                if let Err(e) = ws.repo.blobs().verify(&sha) {
                    return Ok(Err(format!("archived media failed verification: {e}")));
                }
            },
        }
    }
    Ok(Ok(()))
}

/// Build a plan for `ids`.
pub fn plan(ws: &Workspace, ids: &[Snowflake], allow_moderation: bool) -> anyhow::Result<Plan> {
    let me = ws
        .me()?
        .ok_or_else(|| anyhow::anyhow!("run `discover` first"))?;
    let mut plan = Plan::default();
    for id in ids {
        let Some(m) = ws.index.message(*id)? else {
            continue;
        };
        let verdict = if matches!(m.deletion.as_deref(), Some("deleted" | "already_gone")) {
            Verdict::AlreadyGone
        } else if let Err(reason) = archive_invariant(ws, &m)? {
            Verdict::Blocked(reason)
        } else {
            let channel = ws.index.channel_view(m.channel_id)?;
            let ckind = channel.as_ref().map_or(255, |c| c.kind);
            let manage = match &channel {
                Some(c) => {
                    channel_perms(ws, c)?.is_some_and(|p| p & permissions::MANAGE_MESSAGES != 0)
                },
                None => false,
            };
            let d = deletability(me.0, m.author_id.0, m.kind, ckind, manage);
            if d.allowed(allow_moderation) {
                Verdict::Delete(d)
            } else if d == Deletability::OthersViaManageMessages {
                Verdict::Blocked("someone else's message (pass --allow-moderation-deletes)".into())
            } else {
                Verdict::Blocked(format!("not deletable: {}", d.label()))
            }
        };
        plan.items.push(PlanItem {
            message: m,
            verdict,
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
}

/// Execute a plan. Writes an `action.delete` intent before and a result
/// after each DELETE (journal fsynced around the call), so a crash leaves an
/// exact record. Stops on breaker/cancel/budget.
pub fn execute(
    ws: &Workspace,
    client: &Client,
    plan: &Plan,
    rep: &dyn Reporter,
) -> anyhow::Result<DeleteReport> {
    let cap = Capturer::new(client, ws.repo.blobs()).with_account(ws.me()?);
    let mut sink = ws.sink()?;
    let mut out = DeleteReport::default();
    let items: Vec<&PlanItem> = plan.deletable().collect();
    let total = items.len() as u64;
    for (i, item) in items.into_iter().enumerate() {
        let m = &item.message;
        // Re-check the invariant right before acting.
        if let Err(reason) = archive_invariant(ws, m)? {
            rep.log(format!("skip {}: {reason}", m.id));
            continue;
        }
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
        let data = match &result {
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
        let mut data = data;
        data["event_id"] = serde_json::json!(ulid::Ulid::generate().to_string());
        data["intent_id"] = serde_json::json!(attempt);
        sink.emit(cap.authored("action.delete", key, route, &data)?)?;
        sink.checkpoint()?;
        rep.progress("deleted", i as u64 + 1, Some(total));
        if let Err(e) = result {
            if e.is_fatal() {
                return Err(e.into());
            }
            rep.log(format!("delete {} failed: {e}", m.id));
        }
    }
    Ok(out)
}

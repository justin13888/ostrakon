//! Check whether archived messages still exist on Discord.

use std::collections::BTreeMap;
use std::collections::HashSet;

use ostrakon_discord::Snowflake;
use ostrakon_discord::capture::Cursor;
use ostrakon_discord::capture::Sink;
use ostrakon_discord::client::Client;

use super::Reporter;
use super::Workspace;
use super::job::Job;

/// Liveness summary.
#[derive(Debug, Default, Clone, Copy)]
pub struct LiveReport {
    /// Still on Discord.
    pub live: u64,
    /// Gone.
    pub gone: u64,
    /// Requests spent.
    pub requests: u64,
    /// Checked by the interrupted run this one resumed (not re-checked).
    pub checked_before: u64,
}

/// Check `ids`. Per channel, either probe each message (`around=`) or, when
/// cheaper, page once through the id range and diff. Resumable: an
/// interrupted check of the same ids skips messages already checked.
pub fn check_live(
    ws: &Workspace,
    client: &Client,
    ids: &[Snowflake],
    rep: &dyn Reporter,
) -> anyhow::Result<LiveReport> {
    let mut sorted: Vec<String> = ids.iter().map(ToString::to_string).collect();
    sorted.sort();
    let mut job = Job::open(ws, "check-live", &serde_json::json!({"ids": sorted}), rep)?;
    let r = check_live_in(ws, client, ids, Some(&mut job), rep)?;
    job.finish()?;
    Ok(r)
}

/// [`check_live`] without saved progress (the deletion cycle re-checks
/// right before deleting, so it never reuses an older check).
pub fn check_live_now(
    ws: &Workspace,
    client: &Client,
    ids: &[Snowflake],
    rep: &dyn Reporter,
) -> anyhow::Result<LiveReport> {
    check_live_in(ws, client, ids, None, rep)
}

fn record(
    ws: &Workspace,
    cap: &ostrakon_discord::capture::Capturer<'_>,
    sink: &mut super::StagingSink<'_>,
    channel: Snowflake,
    m: Snowflake,
    live: bool,
    out: &mut LiveReport,
) -> anyhow::Result<()> {
    if live {
        out.live += 1;
        ws.index
            .set_liveness(m, true, &jiff::Timestamp::now().to_string())?;
    } else {
        out.gone += 1;
        let env = cap.authored(
            "observation.absent",
            format!("discord:message:{channel}:{m}"),
            "/channels/{channel_id}/messages",
            &serde_json::json!({"event_id": ulid::Ulid::generate().to_string(), "reason": "liveness check: not found", "http_status": 200}),
        )?;
        sink.emit(env)?;
    }
    Ok(())
}

fn check_live_in(
    ws: &Workspace,
    client: &Client,
    ids: &[Snowflake],
    mut job: Option<&mut Job<'_>>,
    rep: &dyn Reporter,
) -> anyhow::Result<LiveReport> {
    let cap = super::capturer(ws, client, ws.repo.blobs())?;
    let mut by_channel: BTreeMap<Snowflake, Vec<Snowflake>> = BTreeMap::new();
    let mut skipped = 0u64;
    for id in ids {
        if job.as_ref().is_some_and(|j| j.is_done(&format!("m:{id}"))) {
            skipped += 1;
            continue;
        }
        if let Some(m) = ws.index.message(*id)? {
            by_channel.entry(m.channel_id).or_default().push(*id);
        }
    }
    let start = client.requests_sent();
    let mut out = LiveReport::default();
    let total = ids.len() as u64;
    let mut done = skipped;
    for (channel, mut msgs) in by_channel {
        msgs.sort();
        let (lo, hi) = (msgs[0], msgs[msgs.len() - 1]);
        let range_pages = ws
            .index
            .message_ids_in_range(channel, lo, hi)?
            .div_ceil(100)
            + 1;
        let mut sink = ws.sink()?;
        if range_pages < msgs.len() as u64 {
            let mut present = HashSet::new();
            let mut cursor = Cursor::After(Snowflake(lo.0.saturating_sub(1)));
            loop {
                let page = cap.message_page(channel, cursor, &mut sink)?;
                present.extend(page.messages.iter().map(|m| m.id).filter(|id| *id <= hi));
                match page.newest() {
                    Some(n) if n < hi && page.messages.len() == 100 => cursor = Cursor::After(n),
                    _ => break,
                }
            }
            for m in &msgs {
                record(
                    ws,
                    &cap,
                    &mut sink,
                    channel,
                    *m,
                    present.contains(m),
                    &mut out,
                )?;
            }
            sink.checkpoint()?;
            if let Some(j) = job.as_deref_mut() {
                j.mark(msgs.iter().map(|m| format!("m:{m}")))?;
            }
            done += msgs.len() as u64;
        } else {
            for m in &msgs {
                let live = cap.message_exists(channel, *m, &mut sink)?;
                record(ws, &cap, &mut sink, channel, *m, live, &mut out)?;
                sink.checkpoint()?;
                if let Some(j) = job.as_deref_mut() {
                    j.mark([format!("m:{m}")])?;
                }
                done += 1;
                rep.progress("checked", done, Some(total));
            }
        }
        rep.progress("checked", done, Some(total));
    }
    out.requests = client.requests_sent() - start;
    out.checked_before = skipped;
    Ok(out)
}

//! Check whether archived messages still exist on Discord.

use std::collections::BTreeMap;
use std::collections::HashSet;

use ostrakon_discord::Snowflake;
use ostrakon_discord::capture::Capturer;
use ostrakon_discord::capture::Cursor;
use ostrakon_discord::capture::Sink;
use ostrakon_discord::client::Client;

use super::Reporter;
use super::Workspace;

/// Liveness summary.
#[derive(Debug, Default, Clone, Copy)]
pub struct LiveReport {
    /// Still on Discord.
    pub live: u64,
    /// Gone.
    pub gone: u64,
    /// Requests spent.
    pub requests: u64,
}

/// Check `ids`. Per channel, either probe each message (`around=`) or, when
/// cheaper, page once through the id range and diff.
pub fn check_live(
    ws: &Workspace,
    client: &Client,
    ids: &[Snowflake],
    rep: &dyn Reporter,
) -> anyhow::Result<LiveReport> {
    let cap = Capturer::new(client, ws.repo.blobs()).with_account(ws.me()?);
    let mut by_channel: BTreeMap<Snowflake, Vec<Snowflake>> = BTreeMap::new();
    for id in ids {
        if let Some(m) = ws.index.message(*id)? {
            by_channel.entry(m.channel_id).or_default().push(*id);
        }
    }
    let start = client.requests_sent();
    let mut out = LiveReport::default();
    let total = ids.len() as u64;
    let mut done = 0u64;
    for (channel, mut msgs) in by_channel {
        msgs.sort();
        let (lo, hi) = (msgs[0], msgs[msgs.len() - 1]);
        let range_pages = ws
            .index
            .message_ids_in_range(channel, lo, hi)?
            .div_ceil(100)
            + 1;
        let mut sink = ws.sink()?;
        let present: HashSet<Snowflake> = if range_pages < msgs.len() as u64 {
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
            present
        } else {
            let mut present = HashSet::new();
            for m in &msgs {
                if cap.message_exists(channel, *m, &mut sink)? {
                    present.insert(*m);
                }
                done += 1;
                rep.progress("checked", done, Some(total));
            }
            present
        };
        let now = jiff::Timestamp::now().to_string();
        for m in &msgs {
            if present.contains(m) {
                out.live += 1;
                ws.index.set_liveness(*m, true, &now)?;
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
        }
        sink.checkpoint()?;
        done = done.max(out.live + out.gone);
        rep.progress("checked", done, Some(total));
    }
    out.requests = client.requests_sent() - start;
    Ok(out)
}

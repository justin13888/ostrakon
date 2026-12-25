//! Incremental, resumable message fetching into staging.

use ostrakon_discord::Snowflake;
use ostrakon_discord::capture::Capturer;
use ostrakon_discord::capture::Cursor;
use ostrakon_discord::capture::MediaOptions;
use ostrakon_discord::capture::MessagePage;
use ostrakon_discord::capture::SearchScope;
use ostrakon_discord::client::Client;
use ostrakon_discord::model::view::ChannelView;
use ostrakon_discord::model::view::MessageView;
use ostrakon_discord::model::view::channel_type;

use super::Reporter;
use super::StagingSink;
use super::Workspace;
use super::discover::can_read;
use super::job::Job;

/// Fetch options.
#[derive(Debug, Clone, Copy)]
pub struct FetchOptions {
    /// Media to download.
    pub media: MediaOptions,
    /// Fetch media at all.
    pub fetch_media: bool,
    /// Fetch full reactor lists (one+ request per reaction).
    pub reactions: bool,
    /// Also discover and fetch archived threads of fetched channels.
    pub threads: bool,
    /// Re-page the whole channel to capture edits and detect deletions.
    pub refresh: bool,
    /// Stop backfilling at messages older than this.
    pub since: Option<Snowflake>,
    /// Stop after this many pages per channel (preview mode).
    pub max_pages: Option<u32>,
}

impl Default for FetchOptions {
    fn default() -> Self {
        Self {
            media: MediaOptions::default(),
            fetch_media: true,
            reactions: false,
            threads: true,
            refresh: false,
            since: None,
            max_pages: None,
        }
    }
}

/// Fetch summary.
#[derive(Debug, Default, Clone, Copy)]
pub struct FetchReport {
    /// Channels processed.
    pub channels: u64,
    /// Messages seen.
    pub messages: u64,
    /// New records staged.
    pub new_records: u64,
    /// Channels that failed (non-fatal).
    pub failed: u64,
}

fn after_page(
    cap: &Capturer<'_>,
    page: &MessagePage,
    opts: &FetchOptions,
    sink: &mut StagingSink<'_>,
    rep: &dyn Reporter,
) -> anyhow::Result<()> {
    for (i, m) in page.messages.iter().enumerate() {
        if opts.fetch_media {
            for w in cap.message_media(m, opts.media, sink)? {
                rep.log(format!("  warning: {w}"));
            }
        }
        if opts.reactions {
            for emoji in page.reaction_emoji.get(i).into_iter().flatten() {
                if let Err(e) = cap.reaction_users(m.channel_id, m.id, emoji, sink) {
                    if e.is_fatal() {
                        return Err(e.into());
                    }
                    rep.log(format!("  reactions on {}: {e}", m.id));
                }
            }
            for (answer, votes) in m.poll.iter().flat_map(|p| p.counts()) {
                if votes == Some(0) {
                    continue;
                }
                if let Err(e) = cap.poll_voters(m.channel_id, m.id, answer, sink) {
                    if e.is_fatal() {
                        return Err(e.into());
                    }
                    rep.log(format!("  poll voters on {}: {e}", m.id));
                }
            }
        }
    }
    sink.checkpoint()?;
    Ok(())
}

/// Fetch one channel incrementally. Returns messages seen.
pub fn fetch_channel(
    ws: &Workspace,
    cap: &Capturer<'_>,
    channel: Snowflake,
    opts: &FetchOptions,
    rep: &dyn Reporter,
) -> anyhow::Result<u64> {
    fetch_channel_in(ws, cap, channel, opts, None, rep)
}

/// Re-page a whole channel, newest first. Each page covers the ids from its
/// oldest message up to the previous page's oldest; anything held in that
/// range but not returned is recorded as absent, page by page, so a resumed
/// refresh needs nothing from the interrupted one but its position.
fn refresh_channel(
    ws: &Workspace,
    cap: &Capturer<'_>,
    channel: Snowflake,
    opts: &FetchOptions,
    mut job: Option<&mut Job<'_>>,
    rep: &dyn Reporter,
) -> anyhow::Result<u64> {
    let mut sink = ws.sink()?;
    let key = channel.to_string();
    let mut cursor = match &job {
        Some(j) => j.state()?["refresh_at"][&key]
            .as_str()
            .and_then(|s| s.parse::<u64>().ok())
            .map_or(Cursor::Latest, |b| Cursor::Before(Snowflake(b))),
        None => Cursor::Latest,
    };
    if let Cursor::Before(b) = cursor {
        rep.log(format!("  continuing refresh below message {b}"));
    }
    let mut seen = 0u64;
    let mut pages = 0u32;
    loop {
        let page = cap.message_page(channel, cursor, &mut sink)?;
        pages += 1;
        seen += page.messages.len() as u64;
        after_page(cap, &page, opts, &mut sink, rep)?;
        // An empty page is the end of the history: anything still held below
        // the cursor is gone too.
        let end = page.messages.is_empty();
        let o = page.oldest().unwrap_or(Snowflake(0));
        let hi = match cursor {
            Cursor::Before(b) => Some(b),
            _ => None,
        };
        let present: std::collections::HashSet<Snowflake> =
            page.messages.iter().map(|m| m.id).collect();
        for id in ws
            .index
            .message_ids_between(channel, o, hi)?
            .into_iter()
            .filter(|id| !present.contains(id))
        {
            let env = cap.authored(
                "observation.absent",
                format!("discord:message:{channel}:{id}"),
                "/channels/{channel_id}/messages",
                &serde_json::json!({"event_id": ulid::Ulid::generate().to_string(), "reason": "not returned by full channel re-page", "http_status": 200}),
            )?;
            ostrakon_discord::capture::Sink::emit(&mut sink, env)?;
        }
        sink.checkpoint()?;
        if end {
            break;
        }
        cursor = Cursor::Before(o);
        if let Some(j) = job.as_deref_mut() {
            let mut st = j.state()?;
            st["refresh_at"][&key] = serde_json::json!(o.to_string());
            j.save(&st)?;
        }
        rep.progress("refresh", seen, None);
        if opts.max_pages.is_some_and(|m| pages >= m) || opts.since.is_some_and(|s| o < s) {
            break;
        }
    }
    Ok(seen)
}

/// Channel error while a fetch is under way. It stays if the fetch is
/// interrupted, so an audit never takes a half-read conversation for a
/// complete one (`backfill_done` alone says nothing about newer messages).
const UNFINISHED: &str = "interrupted before reaching the newest message";

/// Incremental fetch. A list ends at an empty page, not at a short one:
/// Discord does not promise full pages.
fn fetch_channel_in(
    ws: &Workspace,
    cap: &Capturer<'_>,
    channel: Snowflake,
    opts: &FetchOptions,
    job: Option<&mut Job<'_>>,
    rep: &dyn Reporter,
) -> anyhow::Result<u64> {
    if opts.refresh {
        return refresh_channel(ws, cap, channel, opts, job, rep);
    }
    let mut sink = ws.sink()?;
    let (mut newest, mut oldest, mut done) = ws.index.channel_state(channel)?;
    let mut seen = 0u64;
    let mut pages = 0u32;
    let limit_hit = |pages: u32| opts.max_pages.is_some_and(|m| pages >= m);
    ws.index
        .set_channel_state(channel, newest, oldest, done, Some(UNFINISHED))?;
    let mut caught_up = false;

    // 1. Initial page.
    if newest.is_none() {
        let page = cap.message_page(channel, Cursor::Latest, &mut sink)?;
        pages += 1;
        seen += page.messages.len() as u64;
        after_page(cap, &page, opts, &mut sink, rep)?;
        newest = page.newest();
        oldest = page.oldest();
        done = page.messages.is_empty();
        caught_up = done;
        ws.index
            .set_channel_state(channel, newest, oldest, done, Some(UNFINISHED))?;
    }
    // 2. Backfill older history.
    while !done && !limit_hit(pages) {
        let Some(o) = oldest else { break };
        if opts.since.is_some_and(|s| o < s) {
            break;
        }
        let page = cap.message_page(channel, Cursor::Before(o), &mut sink)?;
        pages += 1;
        seen += page.messages.len() as u64;
        after_page(cap, &page, opts, &mut sink, rep)?;
        oldest = page.oldest().map_or(oldest, |p| Some(p.min(o)));
        done = page.messages.is_empty();
        ws.index
            .set_channel_state(channel, newest, oldest, done, Some(UNFINISHED))?;
        rep.progress("backfill", seen, None);
    }
    // 3. Catch up on newer messages.
    while let Some(n) = newest {
        if limit_hit(pages) {
            break;
        }
        let page = cap.message_page(channel, Cursor::After(n), &mut sink)?;
        pages += 1;
        seen += page.messages.len() as u64;
        after_page(cap, &page, opts, &mut sink, rep)?;
        newest = page.newest().map_or(newest, |p| Some(p.max(n)));
        ws.index
            .set_channel_state(channel, newest, oldest, done, Some(UNFINISHED))?;
        if page.messages.is_empty() {
            caught_up = true;
            break;
        }
    }
    if caught_up {
        ws.index
            .set_channel_state(channel, newest, oldest, done, None)?;
    }
    Ok(seen)
}

/// Fetch several channels (and their archived threads), continuing past
/// per-channel failures and stopping on fatal ones.
pub fn fetch_channels(
    ws: &Workspace,
    client: &Client,
    channels: &[Snowflake],
    opts: &FetchOptions,
    rep: &dyn Reporter,
) -> anyhow::Result<FetchReport> {
    let cap = super::capturer(ws, client, ws.repo.blobs())?;
    let mut out = FetchReport::default();
    // A refresh re-reads everything, so it is a job: an interrupted one
    // resumes at the channel and page where it stopped. (Incremental fetches
    // resume by themselves from each channel's saved position.)
    let mut job = if opts.refresh {
        let mut ids: Vec<String> = channels.iter().map(ToString::to_string).collect();
        ids.sort();
        let params = serde_json::json!({
            "channels": ids,
            "reactions": opts.reactions,
            "media": opts.fetch_media,
            "threads": opts.threads,
            "since": opts.since.map(|s| s.to_string()),
            "max_pages": opts.max_pages,
        });
        Some(Job::open(ws, "fetch-refresh", &params, rep)?)
    } else {
        None
    };
    let mut queue: Vec<Snowflake> = channels.to_vec();
    let mut visited = std::collections::HashSet::new();
    let mut members_tried = std::collections::HashSet::new();
    let mut i = 0;
    while i < queue.len() {
        let id = queue[i];
        i += 1;
        if !visited.insert(id) {
            continue;
        }
        let item = format!("c:{id}");
        if job.as_ref().is_some_and(|j| j.is_done(&item)) {
            // Finished before the interruption; its threads may not be.
            queue.extend(ws.index.child_threads(id)?);
            continue;
        }
        let view: Option<ChannelView> = ws.index.channel_view(id)?;
        let name = view
            .as_ref()
            .and_then(|v| v.name.clone())
            .unwrap_or_else(|| id.to_string());
        if let Some(v) = &view {
            if !channel_type::has_messages(v.kind) && !channel_type::has_threads(v.kind) {
                continue;
            }
            if let Some(g) = v.guild_id
                && members_tried.insert(g)
            {
                super::discover::ensure_my_member(ws, &cap, g, rep)?;
            }
            if !can_read(ws, v)? {
                rep.log(format!("skip #{name}: no permission to read history"));
                continue;
            }
        }
        rep.progress(&format!("#{name}"), i as u64, Some(queue.len() as u64));
        out.channels += 1;
        let before = ws.index.max_record_id()?;
        let res = (|| -> anyhow::Result<u64> {
            let mut n = 0;
            if view
                .as_ref()
                .is_none_or(|v| channel_type::has_messages(v.kind))
            {
                n += fetch_channel_in(ws, &cap, id, opts, job.as_mut(), rep)?;
                if opts.fetch_media
                    && let Some(v) = &view
                {
                    let mut sink = ws.sink()?;
                    for w in cap.channel_icon(v, &mut sink)? {
                        rep.log(format!("  warning: {w}"));
                    }
                    sink.checkpoint()?;
                }
            }
            if opts.threads
                && view
                    .as_ref()
                    .is_some_and(|v| channel_type::has_threads(v.kind))
            {
                let mut sink = ws.sink()?;
                for t in cap.archived_threads(id, &mut sink)? {
                    queue.push(t.id);
                }
                if view
                    .as_ref()
                    .is_some_and(|v| !channel_type::has_messages(v.kind))
                {
                    for t in cap.active_forum_threads(id, &mut sink)? {
                        queue.push(t.id);
                    }
                }
                sink.checkpoint()?;
                queue.extend(ws.index.child_threads(id)?);
            }
            Ok(n)
        })();
        match res {
            Ok(n) => {
                out.messages += n;
                if let Some(j) = job.as_mut() {
                    j.mark([item])?;
                }
            },
            Err(e) => {
                let fatal = e
                    .downcast_ref::<ostrakon_discord::capture::CaptureError>()
                    .is_some_and(|c| c.is_fatal())
                    || e.downcast_ref::<ostrakon_discord::client::ClientError>()
                        .is_some_and(|c| c.is_fatal());
                if fatal {
                    return Err(e);
                }
                out.failed += 1;
                let (n, o, d) = ws.index.channel_state(id)?;
                ws.index
                    .set_channel_state(id, n, o, d, Some(&e.to_string()))?;
                rep.log(format!("#{name}: {e}"));
            },
        }
        out.new_records +=
            u64::try_from(ws.index.max_record_id()?.saturating_sub(before)).unwrap_or(0);
    }
    if let Some(j) = job {
        if out.failed == 0 {
            j.finish()?;
        } else {
            rep.log(format!(
                "{} channels failed; run the same command again to retry only those",
                out.failed
            ));
        }
    }
    Ok(out)
}

/// Find this account's own messages in a guild or DM via search (no full
/// crawl), then fetch their media.
pub fn fetch_mine(
    ws: &Workspace,
    client: &Client,
    scope: SearchScope,
    opts: &FetchOptions,
    rep: &dyn Reporter,
) -> anyhow::Result<u64> {
    let me = ws
        .me()?
        .ok_or_else(|| anyhow::anyhow!("run `discover` first"))?;
    let cap = super::capturer(ws, client, ws.repo.blobs())?;
    let mut sink = ws.sink()?;
    let scope_s = match scope {
        SearchScope::Guild(g) => format!("guild:{g}"),
        SearchScope::Channel(c) => format!("channel:{c}"),
    };
    let mut job = Job::open(
        ws,
        "fetch-mine",
        &serde_json::json!({"scope": scope_s, "since": opts.since.map(|s| s.to_string()), "media": opts.fetch_media}),
        rep,
    )?;
    let mut st = job.state()?;
    let mut found: u64 = st["found"].as_u64().unwrap_or(0);
    // Search pages; the position is saved after each page is durable.
    if !st["search_done"].as_bool().unwrap_or(false) {
        let mut max_id = st["max_id"]
            .as_str()
            .and_then(|s| s.parse::<u64>().ok())
            .map(Snowflake);
        loop {
            let (page, next) = cap.search_author_page(scope, me, max_id, &mut sink)?;
            sink.checkpoint()?;
            found += page.len() as u64;
            // Hits whose media is still to be fetched.
            job.mark(
                page.iter()
                    .map(|m| format!("hit:{}:{}", m.channel_id, m.id)),
            )?;
            rep.progress("own messages found", found, None);
            let stop = next.is_none() || opts.since.is_some_and(|s| page.iter().all(|m| m.id < s));
            max_id = next;
            st["max_id"] = serde_json::json!(max_id.map(|m| m.to_string()));
            st["found"] = serde_json::json!(found);
            st["search_done"] = serde_json::json!(stop);
            job.save(&st)?;
            if stop {
                break;
            }
        }
    }
    if opts.fetch_media {
        let hits: Vec<(Snowflake, Snowflake)> = job
            .done_with_prefix("hit:")
            .filter_map(|h| {
                let (c, m) = h.split_once(':')?;
                Some((Snowflake(c.parse().ok()?), Snowflake(m.parse().ok()?)))
            })
            .filter(|(_, m)| !job.is_done(&format!("media:{m}")))
            .collect();
        let total = hits.len() as u64;
        for (i, (c, m)) in hits.into_iter().enumerate() {
            let key = format!("discord:message:{c}:{m}");
            if let Some(env) = ws.index.latest("discord.message", &key)? {
                let view: MessageView = env.data_as()?;
                for w in cap.message_media(&view, opts.media, &mut sink)? {
                    rep.log(format!("  warning: {w}"));
                }
            }
            sink.checkpoint()?;
            job.mark([format!("media:{m}")])?;
            rep.progress("media", i as u64 + 1, Some(total));
        }
    }
    job.finish()?;
    Ok(found)
}

/// Download media of `targets` that was never fetched (or failed before).
/// Expired attachment links are re-signed on the way. Returns the number of
/// downloads that still failed.
pub fn fetch_missing_media(
    ws: &Workspace,
    cap: &Capturer<'_>,
    targets: &[Snowflake],
    rep: &dyn Reporter,
) -> anyhow::Result<u64> {
    let mut sink = ws.sink()?;
    let mut failed = 0;
    for id in targets {
        let Some(m) = ws.index.message(*id)? else {
            continue;
        };
        let missing = ws.index.message_blobs(m.id)?.into_iter().any(|b| {
            b.role != "avatar" && ws.index.blob_by_key(&b.url_key).ok().flatten().is_none()
        });
        if !missing {
            continue;
        }
        let key = format!("discord:message:{}:{}", m.channel_id, m.id);
        if let Some(env) = ws.index.latest("discord.message", &key)? {
            let view: MessageView = env.data_as()?;
            for w in cap.message_media(&view, MediaOptions::default(), &mut sink)? {
                failed += 1;
                rep.log(format!("  warning: {w}"));
            }
        }
    }
    sink.checkpoint()?;
    Ok(failed)
}

/// Retry media that was never downloaded for every message in `channels`.
/// Returns (messages with missing media, downloads that still failed).
pub fn retry_media(
    ws: &Workspace,
    client: &Client,
    channels: &[Snowflake],
    rep: &dyn Reporter,
) -> anyhow::Result<(u64, u64)> {
    let cap = super::capturer(ws, client, ws.repo.blobs())?;
    let all = ws.index.messages_missing_media(channels)?;
    let mut chans: Vec<String> = channels.iter().map(ToString::to_string).collect();
    chans.sort();
    let mut job = Job::open(
        ws,
        "retry-media",
        &serde_json::json!({"channels": chans}),
        rep,
    )?;
    let total = all.len() as u64;
    let ids: Vec<Snowflake> = all
        .into_iter()
        .filter(|id| !job.is_done(&format!("m:{id}")))
        .collect();
    rep.log(format!(
        "{total} messages have media that was never downloaded ({} left to try)",
        ids.len()
    ));
    let mut failed = 0;
    let mut tried = total - ids.len() as u64;
    for id in ids {
        failed += fetch_missing_media(ws, &cap, &[id], rep)?;
        job.mark([format!("m:{id}")])?;
        tried += 1;
        if tried.is_multiple_of(25) || tried == total {
            rep.progress("messages", tried, Some(total));
        }
    }
    job.finish()?;
    Ok((total, failed))
}

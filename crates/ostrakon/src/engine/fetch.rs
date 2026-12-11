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
use ostrakon_index::MessageFilter;

use super::Reporter;
use super::StagingSink;
use super::Workspace;
use super::discover::can_read;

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
    let mut sink = ws.sink()?;
    let (mut newest, mut oldest, mut done) = ws.index.channel_state(channel)?;
    let mut seen = 0u64;
    let mut pages = 0u32;
    let limit_hit = |pages: u32| opts.max_pages.is_some_and(|m| pages >= m);

    if opts.refresh {
        // Re-page everything we hold, newest first; anything known in that
        // range that is not seen is recorded as absent.
        let mut cursor = Cursor::Latest;
        let mut present = std::collections::HashSet::new();
        let mut lowest = None;
        loop {
            let page = cap.message_page(channel, cursor, &mut sink)?;
            pages += 1;
            seen += page.messages.len() as u64;
            present.extend(page.messages.iter().map(|m| m.id));
            after_page(cap, &page, opts, &mut sink, rep)?;
            rep.progress("refresh", seen, None);
            let Some(o) = page.oldest() else { break };
            lowest = Some(o);
            if page.messages.len() < 100 || limit_hit(pages) || opts.since.is_some_and(|s| o < s) {
                break;
            }
            cursor = Cursor::Before(o);
        }
        if let Some(lo) = lowest
            && !limit_hit(pages)
        {
            let known = ws
                .index
                .message_ids(Some(channel), &MessageFilter::default())?;
            for id in known
                .into_iter()
                .filter(|id| *id >= lo && !present.contains(id))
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
        }
        return Ok(seen);
    }

    // 1. Initial page.
    if newest.is_none() {
        let page = cap.message_page(channel, Cursor::Latest, &mut sink)?;
        pages += 1;
        seen += page.messages.len() as u64;
        after_page(cap, &page, opts, &mut sink, rep)?;
        newest = page.newest();
        oldest = page.oldest();
        done = page.messages.len() < 100;
        ws.index
            .set_channel_state(channel, newest, oldest, done, None)?;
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
        done = page.messages.len() < 100;
        ws.index
            .set_channel_state(channel, newest, oldest, done, None)?;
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
            .set_channel_state(channel, newest, oldest, done, None)?;
        if page.messages.len() < 100 {
            break;
        }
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
    let cap = Capturer::new(client, ws.repo.blobs()).with_account(ws.me()?);
    let mut out = FetchReport::default();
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
                n += fetch_channel(ws, &cap, id, opts, rep)?;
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
            Ok(n) => out.messages += n,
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
    let cap = Capturer::new(client, ws.repo.blobs()).with_account(ws.me()?);
    let mut sink = ws.sink()?;
    let mut found = Vec::new();
    cap.search_author(scope, me, &mut sink, &mut |page| {
        found.extend_from_slice(page);
        rep.progress("own messages found", found.len() as u64, None);
        !opts.since.is_some_and(|s| page.iter().all(|m| m.id < s))
    })?;
    sink.checkpoint()?;
    if opts.fetch_media {
        for (i, m) in found.iter().enumerate() {
            for w in cap.message_media(m, opts.media, &mut sink)? {
                rep.log(format!("  warning: {w}"));
            }
            if i % 25 == 0 {
                sink.checkpoint()?;
                rep.progress("media", i as u64 + 1, Some(found.len() as u64));
            }
        }
        sink.checkpoint()?;
    }
    Ok(found.len() as u64)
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
    let cap = Capturer::new(client, ws.repo.blobs()).with_account(ws.me()?);
    let ids = ws.index.messages_missing_media(channels)?;
    rep.log(format!(
        "{} messages have media that was never downloaded",
        ids.len()
    ));
    let mut failed = 0;
    for (n, chunk) in ids.chunks(50).enumerate() {
        failed += fetch_missing_media(ws, &cap, chunk, rep)?;
        rep.progress(
            "messages",
            ((n + 1) * 50).min(ids.len()) as u64,
            Some(ids.len() as u64),
        );
    }
    Ok((ids.len() as u64, failed))
}

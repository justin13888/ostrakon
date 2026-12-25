//! Capture pipelines: call the API, split list responses into per-object
//! records with verbatim bytes, and fetch referenced media into blobs.

use jiff::Timestamp;
use ostrakon_format::blob::BlobStore;
use ostrakon_format::envelope::Envelope;
use reqwest::Method;
use serde::Deserialize;
use serde::Serialize;
use serde_json::Value;
use serde_json::json;
use serde_json::value::RawValue;

use crate::API_VERSION;
use crate::Snowflake;
use crate::client::Class;
use crate::client::Client;
use crate::client::ClientError;
use crate::model::view::ChannelView;
use crate::model::view::EmojiView;
use crate::model::view::GuildView;
use crate::model::view::MessageView;
use crate::model::view::SearchResponse;
use crate::model::view::ThreadListResponse;
use crate::model::view::UserView;
use crate::profile::DiscordNormalizer;
use crate::profile::url_key;

/// Capture errors.
#[derive(Debug, thiserror::Error)]
pub enum CaptureError {
    /// API failure.
    #[error(transparent)]
    Client(#[from] ClientError),
    /// Archive failure.
    #[error(transparent)]
    Format(#[from] ostrakon_format::Error),
    /// Sink failure.
    #[error("{0}")]
    Sink(String),
}

impl CaptureError {
    /// True if the whole run must stop (breaker, cancel, budget, storage).
    pub fn is_fatal(&self) -> bool {
        match self {
            Self::Client(e) => e.is_fatal(),
            Self::Format(_) | Self::Sink(_) => true,
        }
    }
}

/// Result alias.
pub type Result<T, E = CaptureError> = std::result::Result<T, E>;

/// Where captured records go.
pub trait Sink {
    /// Receive one record.
    fn emit(&mut self, env: Envelope) -> Result<()>;
    /// True if a blob with this `url_key` has already been fetched.
    fn blob_known(&self, url_key: &str) -> bool;
}

/// Role of a downloaded blob.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlobRole {
    /// Message attachment.
    Attachment,
    /// Embed image / thumbnail / video.
    EmbedMedia,
    /// Sticker image.
    Sticker,
    /// Custom emoji.
    Emoji,
    /// User avatar.
    Avatar,
    /// User banner.
    Banner,
    /// Guild or group-DM icon.
    Icon,
}

/// `blob.fetched` record data (FORMAT.md §5.1).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BlobFetched {
    /// URL as fetched.
    pub url: String,
    /// Normalized URL.
    pub url_key: String,
    /// Content hash.
    pub sha256: String,
    /// Size in bytes.
    pub size: u64,
    /// Content type from the server.
    pub content_type: Option<String>,
    /// Original filename, if known.
    pub filename: Option<String>,
    /// Role.
    pub role: BlobRole,
    /// The CDN response's status and headers (absent in records captured
    /// before 2026-12-12).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http: Option<crate::client::DownloadMeta>,
}

/// Media options.
#[derive(Debug, Clone, Copy)]
pub struct MediaOptions {
    /// Download attachments.
    pub attachments: bool,
    /// Download embed images/thumbnails/videos hosted by Discord's proxy.
    pub embeds: bool,
    /// Download stickers, custom emoji, avatars.
    pub assets: bool,
    /// Skip single files larger than this.
    pub max_bytes: u64,
}

impl Default for MediaOptions {
    fn default() -> Self {
        Self {
            attachments: true,
            embeds: true,
            assets: true,
            max_bytes: 2 << 30,
        }
    }
}

/// Capture context.
pub struct Capturer<'a> {
    client: &'a Client,
    blobs: &'a BlobStore,
    normalizer: DiscordNormalizer,
    account: std::cell::Cell<Option<Snowflake>>,
    tool: Option<String>,
    /// URLs whose download failed in this run (not retried on every page).
    failed: std::cell::RefCell<std::collections::HashSet<String>>,
}

/// The request that produced a record (FORMAT.md §5 `source`). Every
/// envelope built from an API response takes the context of that exact
/// request, so provenance can never come from a different request.
#[derive(Debug, Clone)]
pub struct ReqCtx {
    method: &'static str,
    route: String,
    path: String,
    status: u16,
    date: Option<String>,
    /// Every page's path, for records assembled from several requests.
    pages: Vec<String>,
    /// JSON request body, for requests that send one (`source.body`).
    body: Option<Value>,
}

impl ReqCtx {
    /// Combine the contexts of the pages one record was assembled from:
    /// the first page's path, the last page's status and date, all paths.
    fn merged(pages: &[ReqCtx]) -> Option<ReqCtx> {
        let first = pages.first()?;
        let last = pages.last()?;
        Some(ReqCtx {
            method: first.method,
            route: first.route.clone(),
            path: first.path.clone(),
            status: last.status,
            date: last.date.clone(),
            pages: if pages.len() > 1 {
                pages.iter().map(|p| p.path.clone()).collect()
            } else {
                Vec::new()
            },
            body: first.body.clone(),
        })
    }
}

/// How completely a record's `data` represents the thing (FORMAT.md §5,
/// `source.representation`). The current view prefers `full`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Representation {
    /// The object as returned by its own endpoint or a full listing.
    Full,
    /// A reduced form from a listing (e.g. guilds in `/users/@me/guilds`).
    Partial,
    /// A sub-object copied verbatim out of another record's data.
    Embedded,
    /// An element of a search result.
    SearchHit,
}

impl Representation {
    /// Wire name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Partial => "partial",
            Self::Embedded => "embedded",
            Self::SearchHit => "search_hit",
        }
    }
}

fn split_list(body: &[u8], route: &str) -> Result<Vec<Box<RawValue>>> {
    serde_json::from_slice(body).map_err(|e| {
        CaptureError::Client(ClientError::Decode {
            route: route.into(),
            message: e.to_string(),
        })
    })
}

fn view<T: for<'de> Deserialize<'de>>(raw: &RawValue, route: &str) -> Result<T> {
    serde_json::from_str(raw.get()).map_err(|e| {
        CaptureError::Client(ClientError::Decode {
            route: route.into(),
            message: e.to_string(),
        })
    })
}

fn raw_of(body: Vec<u8>, route: &str) -> Result<Box<RawValue>> {
    let s = String::from_utf8(body).map_err(|e| {
        CaptureError::Client(ClientError::Decode {
            route: route.into(),
            message: e.to_string(),
        })
    })?;
    RawValue::from_string(s).map_err(|e| {
        CaptureError::Client(ClientError::Decode {
            route: route.into(),
            message: e.to_string(),
        })
    })
}

/// A page of messages.
#[derive(Debug)]
pub struct MessagePage {
    /// Messages in this page (any order).
    pub messages: Vec<MessageView>,
    /// Per message (same order), its reactions.
    pub reaction_emoji: Vec<Vec<ReactionRef>>,
}

impl MessagePage {
    /// Smallest id in the page.
    pub fn oldest(&self) -> Option<Snowflake> {
        self.messages.iter().map(|m| m.id).min()
    }
    /// Largest id in the page.
    pub fn newest(&self) -> Option<Snowflake> {
        self.messages.iter().map(|m| m.id).max()
    }
}

/// Pagination direction for message listing.
#[derive(Debug, Clone, Copy)]
pub enum Cursor {
    /// Newest messages.
    Latest,
    /// Older than this id.
    Before(Snowflake),
    /// Newer than this id.
    After(Snowflake),
}

impl<'a> Capturer<'a> {
    /// Create a capturer.
    pub fn new(client: &'a Client, blobs: &'a BlobStore) -> Self {
        Self {
            client,
            blobs,
            normalizer: DiscordNormalizer,
            account: std::cell::Cell::new(None),
            tool: None,
            failed: std::cell::RefCell::new(std::collections::HashSet::new()),
        }
    }

    /// Set the capturing account (recorded in every envelope's `source`;
    /// also set automatically by [`Capturer::me`]).
    pub fn with_account(self, account: Option<Snowflake>) -> Self {
        self.account.set(account);
        self
    }

    /// Record the capturing tool build in every envelope's `source.tool`
    /// (e.g. `ostrakon 0.1.0+3f2a9c1`).
    pub fn with_tool(mut self, tool: impl Into<String>) -> Self {
        self.tool = Some(tool.into());
        self
    }

    /// The capturing account, if known.
    pub fn account(&self) -> Option<Snowflake> {
        self.account.get()
    }

    fn source(
        &self,
        method: &str,
        route: &str,
        req: Option<&ReqCtx>,
        rep: Representation,
        extra: Option<(&str, &str)>,
    ) -> Value {
        let mut v = json!({"method": method, "route": route, "api": API_VERSION, "representation": rep.as_str()});
        if let Some(ctx) = req {
            v["path"] = json!(ctx.path);
            v["http_status"] = json!(ctx.status);
            if let Some(d) = &ctx.date {
                v["date"] = json!(d);
            }
            if let Some(b) = &ctx.body {
                v["body"] = b.clone();
            }
            if !ctx.pages.is_empty() {
                v["pages"] = json!(ctx.pages);
            }
        }
        if let Some(a) = self.account.get() {
            v["account"] = json!(a.to_string());
        }
        if let Some(t) = &self.tool {
            v["tool"] = json!(t);
        }
        if let Some((parent, pointer)) = extra {
            v["embedded_in"] = json!(parent);
            v["pointer"] = json!(pointer);
        }
        v
    }

    fn request(
        &self,
        method: Method,
        path: &str,
        route: &str,
        class: Class,
        body: Option<&Value>,
    ) -> Result<(Vec<u8>, ReqCtx)> {
        let name = match method {
            Method::GET => "GET",
            Method::POST => "POST",
            Method::PATCH => "PATCH",
            Method::PUT => "PUT",
            Method::DELETE => "DELETE",
            _ => "OTHER",
        };
        let r = self.client.api(method, path, route, class, body)?;
        let ctx = ReqCtx {
            method: name,
            route: route.to_owned(),
            path: path.to_owned(),
            status: r.status,
            date: r.date,
            pages: Vec::new(),
            body: body.cloned(),
        };
        Ok((r.body, ctx))
    }

    fn get_json<T: for<'de> Deserialize<'de>>(
        &self,
        path: &str,
        route: &str,
        class: Class,
    ) -> std::result::Result<(T, Box<RawValue>, ReqCtx), ClientError> {
        let (body, ctx) = match self.request(Method::GET, path, route, class, None) {
            Ok(b) => b,
            Err(CaptureError::Client(e)) => return Err(e),
            Err(e) => {
                return Err(ClientError::Decode {
                    route: route.into(),
                    message: e.to_string(),
                });
            },
        };
        let decode = |m: String| ClientError::Decode {
            route: route.into(),
            message: m,
        };
        let text = String::from_utf8(body).map_err(|e| decode(e.to_string()))?;
        let raw = RawValue::from_string(text).map_err(|e| decode(e.to_string()))?;
        let t = serde_json::from_str(raw.get()).map_err(|e| decode(e.to_string()))?;
        Ok((t, raw, ctx))
    }

    /// The client.
    pub fn client(&self) -> &Client {
        self.client
    }

    /// Build an envelope (full representation) around the response of `req`.
    pub fn envelope(
        &self,
        record_type: &str,
        key: String,
        req: &ReqCtx,
        data: Box<RawValue>,
    ) -> Result<Envelope> {
        self.envelope_as(record_type, key, req, Representation::Full, None, data)
    }

    /// Build an envelope with an explicit representation; `embedded` names
    /// the parent record key and JSON pointer for embedded sub-objects.
    pub fn envelope_as(
        &self,
        record_type: &str,
        key: String,
        req: &ReqCtx,
        rep: Representation,
        embedded: Option<(&str, &str)>,
        data: Box<RawValue>,
    ) -> Result<Envelope> {
        Ok(Envelope::new(
            &self.normalizer,
            record_type,
            key,
            Timestamp::now(),
            self.source(req.method, &req.route, Some(req), rep, embedded),
            data,
        )?)
    }

    /// Record a whole wrapper response verbatim (`discord.response`), so
    /// fields around the extracted objects (totals, members, cursors) are kept.
    fn emit_response(&self, req: &ReqCtx, raw: Box<RawValue>, sink: &mut dyn Sink) -> Result<()> {
        sink.emit(self.envelope(
            "discord.response",
            format!("discord:response:{}", req.path),
            req,
            raw,
        )?)
    }

    /// Build an envelope around tool-authored data.
    pub fn authored<T: Serialize>(
        &self,
        record_type: &str,
        key: String,
        route: &str,
        data: &T,
    ) -> Result<Envelope> {
        Ok(Envelope::from_value(
            &self.normalizer,
            record_type,
            key,
            Timestamp::now(),
            self.source("-", route, None, Representation::Full, None),
            data,
        )?)
    }

    fn get_raw(&self, path: &str, route: &str, class: Class) -> Result<(Box<RawValue>, ReqCtx)> {
        let (body, ctx) = self.request(Method::GET, path, route, class, None)?;
        Ok((raw_of(body, route)?, ctx))
    }

    fn get_list(
        &self,
        path: &str,
        route: &str,
        class: Class,
    ) -> Result<(Vec<Box<RawValue>>, ReqCtx)> {
        let (body, ctx) = self.request(Method::GET, path, route, class, None)?;
        Ok((split_list(&body, route)?, ctx))
    }

    /// `GET /users/@me`.
    pub fn me(&self, sink: &mut dyn Sink) -> Result<UserView> {
        let route = "/users/@me";
        let (raw, req) = self.get_raw(route, route, Class::Read)?;
        let me: UserView = view(&raw, route)?;
        self.account.set(Some(me.id));
        sink.emit(self.envelope("discord.user", format!("discord:user:{}", me.id), &req, raw)?)?;
        Ok(me)
    }

    /// `GET /users/@me/channels`: DMs and group DMs.
    pub fn private_channels(&self, sink: &mut dyn Sink) -> Result<Vec<ChannelView>> {
        let route = "/users/@me/channels";
        let mut out = Vec::new();
        let (list, req) = self.get_list(route, route, Class::Read)?;
        for raw in list {
            let c: ChannelView = view(&raw, route)?;
            sink.emit(self.envelope(
                "discord.channel",
                format!("discord:channel:{}", c.id),
                &req,
                raw,
            )?)?;
            out.push(c);
        }
        Ok(out)
    }

    /// `GET /channels/{id}` (e.g. closed DMs discovered from a data package).
    pub fn channel(&self, id: Snowflake, sink: &mut dyn Sink) -> Result<ChannelView> {
        let route = "/channels/{channel_id}";
        let (raw, req) = self.get_raw(&format!("/channels/{id}"), route, Class::Read)?;
        let c: ChannelView = view(&raw, route)?;
        sink.emit(self.envelope(
            "discord.channel",
            format!("discord:channel:{}", c.id),
            &req,
            raw,
        )?)?;
        Ok(c)
    }

    /// `GET /users/@me/relationships`.
    pub fn relationships(
        &self,
        sink: &mut dyn Sink,
    ) -> Result<Vec<crate::model::view::RelationshipView>> {
        let route = "/users/@me/relationships";
        let mut out = Vec::new();
        let (list, req) = self.get_list(route, route, Class::Read)?;
        for raw in list {
            let r: crate::model::view::RelationshipView = view(&raw, route)?;
            sink.emit(self.envelope(
                "discord.relationship",
                relationship_key(self.account(), r.id),
                &req,
                raw,
            )?)?;
            out.push(r);
        }
        Ok(out)
    }

    /// `GET /users/@me/guilds` (paginated) then `GET /guilds/{id}` for each.
    pub fn guilds(&self, sink: &mut dyn Sink) -> Result<Vec<GuildView>> {
        let list_route = "/users/@me/guilds";
        let mut partial = Vec::new();
        let mut after: Option<Snowflake> = None;
        loop {
            let path = match after {
                Some(a) => format!("{list_route}?limit=200&after={a}"),
                None => format!("{list_route}?limit=200"),
            };
            let (page, page_req) = self.get_list(&path, list_route, Class::Read)?;
            let n = page.len();
            for raw in page {
                let g: GuildView = view(&raw, list_route)?;
                after = Some(after.map_or(g.id, |a| a.max(g.id)));
                partial.push((g, raw, page_req.clone()));
            }
            if n < 200 {
                break;
            }
        }
        let route = "/guilds/{guild_id}";
        let mut out = Vec::new();
        for (g, partial_raw, list_req) in partial {
            // The listing element carries viewer-specific fields (e.g.
            // `permissions`) that the full object lacks: keep it too.
            sink.emit(self.envelope_as(
                "discord.guild",
                format!("discord:guild:{}", g.id),
                &list_req,
                Representation::Partial,
                None,
                partial_raw,
            )?)?;
            match self.get_raw(&format!("/guilds/{}", g.id), route, Class::Read) {
                Ok((raw, req)) => {
                    let full: GuildView = view(&raw, route)?;
                    sink.emit(self.envelope(
                        "discord.guild",
                        format!("discord:guild:{}", g.id),
                        &req,
                        raw,
                    )?)?;
                    out.push(full);
                },
                Err(e) if !e.is_fatal() => {
                    tracing::warn!(guild = %g.id, error = %e, "full guild unavailable; keeping partial");
                    out.push(g);
                },
                Err(e) => return Err(e),
            }
        }
        Ok(out)
    }

    /// `GET /users/@me/guilds/{id}/member`: own roles in a guild.
    pub fn my_member(
        &self,
        guild: Snowflake,
        me: Snowflake,
        sink: &mut dyn Sink,
    ) -> Result<crate::model::view::MemberView> {
        let route = "/users/@me/guilds/{guild_id}/member";
        let (raw, req) = self.get_raw(
            &format!("/users/@me/guilds/{guild}/member"),
            route,
            Class::Read,
        )?;
        let m = view(&raw, route)?;
        sink.emit(self.envelope(
            "discord.member",
            format!("discord:member:{guild}:{me}"),
            &req,
            raw,
        )?)?;
        Ok(m)
    }

    /// `GET /guilds/{id}/channels`.
    pub fn guild_channels(
        &self,
        guild: Snowflake,
        sink: &mut dyn Sink,
    ) -> Result<Vec<ChannelView>> {
        let route = "/guilds/{guild_id}/channels";
        let mut out = Vec::new();
        let (list, req) =
            self.get_list(&format!("/guilds/{guild}/channels"), route, Class::Read)?;
        for raw in list {
            let c: ChannelView = view(&raw, route)?;
            sink.emit(self.envelope(
                "discord.channel",
                format!("discord:channel:{}", c.id),
                &req,
                raw,
            )?)?;
            out.push(c);
        }
        Ok(out)
    }

    /// Archived threads of `channel`: public, private, and joined private.
    pub fn archived_threads(
        &self,
        channel: Snowflake,
        sink: &mut dyn Sink,
    ) -> Result<Vec<ChannelView>> {
        let mut out = Vec::new();
        for (path, route) in [
            (
                format!("/channels/{channel}/threads/archived/public"),
                "/channels/{channel_id}/threads/archived/public",
            ),
            (
                format!("/channels/{channel}/threads/archived/private"),
                "/channels/{channel_id}/threads/archived/private",
            ),
            (
                format!("/channels/{channel}/users/@me/threads/archived/private"),
                "/channels/{channel_id}/users/@me/threads/archived/private",
            ),
        ] {
            let mut before: Option<String> = None;
            loop {
                let p = match &before {
                    Some(b) => format!("{path}?limit=100&before={b}"),
                    None => format!("{path}?limit=100"),
                };
                let (page, whole, req): (ThreadListResponse, _, _) =
                    match self.get_json(&p, route, Class::Read) {
                        Ok(p) => p,
                        Err(e) if matches!(e.status(), Some(403 | 404)) => break,
                        Err(e) => return Err(e.into()),
                    };
                self.emit_response(&req, whole, sink)?;
                let mut last = None;
                for raw in page.threads {
                    let t: ChannelView = view(&raw, route)?;
                    last = t
                        .thread_metadata
                        .as_ref()
                        .and_then(|m| m.get("archive_timestamp"))
                        .and_then(|v| v.as_str())
                        .map(str::to_owned);
                    sink.emit(self.envelope(
                        "discord.channel",
                        format!("discord:channel:{}", t.id),
                        &req,
                        raw,
                    )?)?;
                    out.push(t);
                }
                if !page.has_more || last.is_none() || last == before {
                    break;
                }
                before = last;
            }
        }
        Ok(out)
    }

    /// Active (non-archived) threads of a forum or media channel, via the
    /// user-client search (`GET /channels/{id}/threads/search`). Active threads
    /// of text channels are found from their starter messages instead
    /// (`/guilds/{id}/threads/active` is bot-only).
    pub fn active_forum_threads(
        &self,
        channel: Snowflake,
        sink: &mut dyn Sink,
    ) -> Result<Vec<ChannelView>> {
        let route = "/channels/{channel_id}/threads/search";
        let mut out = Vec::new();
        let mut offset = 0usize;
        loop {
            let path = format!(
                "/channels/{channel}/threads/search?archived=false&sort_by=last_message_time&sort_order=desc&limit=25&offset={offset}"
            );
            let (page, whole, req): (ThreadListResponse, _, _) =
                match self.get_json(&path, route, Class::Read) {
                    Ok(p) => p,
                    Err(e) if matches!(e.status(), Some(403 | 404)) => break,
                    Err(e) => return Err(e.into()),
                };
            self.emit_response(&req, whole, sink)?;
            let n = page.threads.len();
            for raw in page.threads {
                let t: ChannelView = view(&raw, route)?;
                sink.emit(self.envelope(
                    "discord.channel",
                    format!("discord:channel:{}", t.id),
                    &req,
                    raw,
                )?)?;
                out.push(t);
            }
            offset += n;
            if !page.has_more || n == 0 || offset >= 10_000 {
                break;
            }
        }
        Ok(out)
    }

    /// One page (≤100) of messages, emitted as records. Media is not fetched
    /// here. An empty page is recorded too, as a `discord.response`.
    pub fn message_page(
        &self,
        channel: Snowflake,
        cursor: Cursor,
        sink: &mut dyn Sink,
    ) -> Result<MessagePage> {
        let route = "/channels/{channel_id}/messages";
        let path = match cursor {
            Cursor::Latest => format!("/channels/{channel}/messages?limit=100"),
            Cursor::Before(b) => format!("/channels/{channel}/messages?limit=100&before={b}"),
            Cursor::After(a) => format!("/channels/{channel}/messages?limit=100&after={a}"),
        };
        let mut messages = Vec::new();
        let mut reaction_emoji = Vec::new();
        let (list, req) = self.get_list(&path, route, Class::Read)?;
        if list.is_empty() {
            // The end of the list, in Discord's own words: the only proof in
            // the archive that nothing lies beyond the cursor.
            self.emit_response(&req, raw_of(b"[]".to_vec(), route)?, sink)?;
        }
        let count = list.len();
        for (index, raw) in list.into_iter().enumerate() {
            let m: MessageView = view(&raw, route)?;
            let thread = embedded_thread(&raw, route)?;
            let emojis = reaction_emojis(&raw, route)?;
            let key = format!("discord:message:{}:{}", m.channel_id, m.id);
            let mut env = self.envelope("discord.message", key.clone(), &req, raw)?;
            // Where in the response it was: if a message were ever dropped
            // between Discord and the archive, its place would be missing.
            env.source["item"] = json!({"index": index, "count": count});
            sink.emit(env)?;
            if let Some(t) = thread {
                // A thread started from this message: Discord embeds the
                // thread channel object; record those bytes as a channel.
                let tv: ChannelView = view(&t, route)?;
                sink.emit(self.envelope_as(
                    "discord.channel",
                    format!("discord:channel:{}", tv.id),
                    &req,
                    Representation::Embedded,
                    Some((&key, "/thread")),
                    t,
                )?)?;
            }
            reaction_emoji.push(emojis);
            messages.push(m);
        }
        Ok(MessagePage {
            messages,
            reaction_emoji,
        })
    }

    /// Whether `message` still exists (`?around=id&limit=1`), recording the
    /// fresh copy if it does.
    pub fn message_exists(
        &self,
        channel: Snowflake,
        message: Snowflake,
        sink: &mut dyn Sink,
    ) -> Result<bool> {
        let route = "/channels/{channel_id}/messages";
        let (list, req) = match self.get_list(
            &format!("/channels/{channel}/messages?around={message}&limit=1"),
            route,
            Class::Read,
        ) {
            Ok(l) => l,
            Err(CaptureError::Client(e)) if e.status() == Some(404) => return Ok(false),
            Err(e) => return Err(e),
        };
        for raw in list {
            let m: MessageView = view(&raw, route)?;
            if m.id == message {
                sink.emit(self.envelope(
                    "discord.message",
                    format!("discord:message:{channel}:{message}"),
                    &req,
                    raw,
                )?)?;
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// `GET /users/@me/dms/{user_id}`: the DM channel with `user` if one
    /// exists, open or closed. Read-only (unlike `POST /users/@me/channels`,
    /// which reopens or creates a DM). `Ok(None)` if there is none, or if
    /// Discord refuses to say; both are recorded (`observation.absent` under
    /// [`dm_lookup_key`]), so an audit can tell who was looked up.
    pub fn dm_with(&self, user: Snowflake, sink: &mut dyn Sink) -> Result<Option<ChannelView>> {
        let route = "/users/@me/dms/{user_id}";
        match self.get_raw(&format!("/users/@me/dms/{user}"), route, Class::Read) {
            Ok((raw, req)) => {
                let c: ChannelView = view(&raw, route)?;
                sink.emit(self.envelope(
                    "discord.channel",
                    format!("discord:channel:{}", c.id),
                    &req,
                    raw,
                )?)?;
                Ok(Some(c))
            },
            Err(CaptureError::Client(e)) if matches!(e.status(), Some(400 | 403 | 404)) => {
                let reason = if e.status() == Some(404) {
                    "no DM channel"
                } else {
                    "DM lookup refused"
                };
                self.emit_absent(dm_lookup_key(self.account(), user), route, reason, &e, sink)?;
                Ok(None)
            },
            Err(e) => Err(e),
        }
    }

    /// Record that `key` was looked for and not obtained, with the HTTP
    /// status and Discord error code of the refusal.
    pub fn emit_absent(
        &self,
        key: String,
        route: &str,
        reason: &str,
        error: &ClientError,
        sink: &mut dyn Sink,
    ) -> Result<()> {
        let mut data = json!({
            "event_id": ulid::Ulid::generate().to_string(),
            "reason": reason,
            "http_status": error.status(),
        });
        if let Some(c) = error.code() {
            data["code"] = json!(c);
        }
        sink.emit(self.authored("observation.absent", key, route, &data)?)
    }

    /// One page of the DM-wide search (`POST /users/@me/messages/search/tabs`,
    /// the apps' "search all DMs") for messages by `author`, newest first.
    /// Read-only. Returns the channel ids of the hits, the cursor for the
    /// next page (`None` at the end) and Discord's total, if sent. The whole
    /// response is kept as a `discord.response` record.
    pub fn search_dms_page(
        &self,
        author: Snowflake,
        cursor: Option<&Value>,
        sink: &mut dyn Sink,
    ) -> Result<(Vec<Snowflake>, Option<Value>, Option<u64>)> {
        let route = "/users/@me/messages/search/tabs";
        let mut tab = serde_json::json!({
            "author_id": [author.to_string()],
            "sort_by": "timestamp",
            "sort_order": "desc",
            "limit": 25
        });
        if let Some(c) = cursor {
            tab["cursor"] = c.clone();
        }
        let body = serde_json::json!({"tabs": {"messages": tab}, "track_exact_total_hits": true});
        let (bytes, req) = self.request(Method::POST, route, route, Class::Search, Some(&body))?;
        let v: Value = serde_json::from_slice(&bytes).map_err(|e| {
            CaptureError::Client(ClientError::Decode {
                route: route.into(),
                message: e.to_string(),
            })
        })?;
        let raw =
            serde_json::value::to_raw_value(&v).map_err(|e| CaptureError::Sink(e.to_string()))?;
        // The request body (in `source.body`) is part of what was asked;
        // key each page by its cursor so pages are not revisions of one another.
        let page_key = match cursor {
            Some(c) => format!("discord:response:{route}?author_id={author}&cursor={c}"),
            None => format!("discord:response:{route}?author_id={author}"),
        };
        let t = &v["tabs"]["messages"];
        // A response without a result list, or from an index Discord is still
        // building, must never pass for "no more results".
        if !t["messages"].is_array() || v["doing_deep_historical_index"].as_bool() == Some(true) {
            return Err(CaptureError::Client(ClientError::Decode {
                route: route.into(),
                message: "search results are not complete yet; run the command again later".into(),
            }));
        }
        sink.emit(self.envelope("discord.response", page_key, &req, raw)?)?;
        let mut channels = Vec::new();
        let mut push = |id: Option<&str>| {
            if let Some(id) = id.and_then(|s| s.parse::<u64>().ok()).map(Snowflake)
                && !channels.contains(&id)
            {
                channels.push(id);
            }
        };
        for hit in t["messages"].as_array().into_iter().flatten() {
            // A hit is a message, or a group of messages (hit plus context).
            match hit.as_array() {
                Some(group) => group.iter().for_each(|m| push(m["channel_id"].as_str())),
                None => push(hit["channel_id"].as_str()),
            }
        }
        for c in t["channels"].as_array().into_iter().flatten() {
            push(c["id"].as_str());
        }
        let next = t
            .get("cursor")
            .filter(|c| !c.is_null() && c.as_object().is_none_or(|o| !o.is_empty()))
            .cloned();
        Ok((channels, next, t["total_results"].as_u64()))
    }

    /// Search own (or any author's) messages in a guild or DM channel, newest
    /// first, 25 per page; calls `on_page` after each page. Stops when
    /// `on_page` returns false.
    pub fn search_author(
        &self,
        scope: SearchScope,
        author: Snowflake,
        sink: &mut dyn Sink,
        on_page: &mut dyn FnMut(&[MessageView]) -> bool,
    ) -> Result<u64> {
        let mut max_id: Option<Snowflake> = None;
        let mut total = 0u64;
        loop {
            let (page, next) = self.search_author_page(scope, author, max_id, sink)?;
            total += page.len() as u64;
            if next.is_none() || !on_page(&page) {
                break;
            }
            max_id = next;
        }
        Ok(total)
    }

    /// One page of [`Self::search_author`]: hits at or below `max_id`
    /// (newest first). Returns the hits and the `max_id` of the next page
    /// (`None` at the end).
    pub fn search_author_page(
        &self,
        scope: SearchScope,
        author: Snowflake,
        max_id: Option<Snowflake>,
        sink: &mut dyn Sink,
    ) -> Result<(Vec<MessageView>, Option<Snowflake>)> {
        let (base, route) = match scope {
            SearchScope::Guild(g) => (
                format!("/guilds/{g}/messages/search"),
                "/guilds/{guild_id}/messages/search",
            ),
            SearchScope::Channel(c) => (
                format!("/channels/{c}/messages/search"),
                "/channels/{channel_id}/messages/search",
            ),
        };
        let mut path = format!(
            "{base}?author_id={author}&sort_by=timestamp&sort_order=desc&include_nsfw=true"
        );
        if let Some(m) = max_id {
            path.push_str(&format!("&max_id={m}"));
        }
        let (resp, whole, req): (SearchResponse, _, _) =
            self.get_json(&path, route, Class::Search)?;
        self.emit_response(&req, whole, sink)?;
        let mut page = Vec::new();
        for group in resp.messages {
            for raw in group {
                let m: MessageView = view(&raw, route)?;
                if m.author.id != author {
                    continue;
                }
                sink.emit(self.envelope_as(
                    "discord.message",
                    format!("discord:message:{}:{}", m.channel_id, m.id),
                    &req,
                    Representation::SearchHit,
                    None,
                    raw,
                )?)?;
                page.push(m);
            }
        }
        for raw in resp.threads {
            let t: ChannelView = view(&raw, route)?;
            sink.emit(self.envelope_as(
                "discord.channel",
                format!("discord:channel:{}", t.id),
                &req,
                Representation::SearchHit,
                None,
                raw,
            )?)?;
        }
        let next = page
            .iter()
            .map(|m| m.id)
            .min()
            .map(|o| Snowflake(o.0.saturating_sub(1)));
        Ok((page, next))
    }

    /// Every user who reacted with an emoji on a message (normal and burst).
    /// `emoji_raw` is the message's verbatim `reactions[].emoji` object.
    pub fn reaction_users(
        &self,
        channel: Snowflake,
        message: Snowflake,
        reaction: &ReactionRef,
        sink: &mut dyn Sink,
    ) -> Result<()> {
        let route = "/channels/{channel_id}/messages/{message_id}/reactions/{emoji}";
        let emoji_raw: &RawValue = &reaction.emoji;
        let emoji: EmojiView = view(emoji_raw, route)?;
        let seg = encode_path_segment(&emoji.route_segment());
        // A list whose count Discord reports as zero is empty: skip asking.
        // Without count_details, ask for both.
        let passes = [(false, reaction.normal), (true, reaction.burst)];
        for burst in passes
            .into_iter()
            .filter(|(_, n)| *n != Some(0))
            .map(|(b, _)| b)
        {
            let mut users: Vec<Box<RawValue>> = Vec::new();
            let mut after: Option<Snowflake> = None;
            let mut complete = true;
            let mut pages: Vec<ReqCtx> = Vec::new();
            loop {
                let mut path = format!(
                    "/channels/{channel}/messages/{message}/reactions/{seg}?limit=100&type={}",
                    u8::from(burst)
                );
                if let Some(a) = after {
                    path.push_str(&format!("&after={a}"));
                }
                let page = match self.get_list(&path, route, Class::Read) {
                    Ok((p, req)) => {
                        pages.push(req);
                        p
                    },
                    Err(CaptureError::Client(e))
                        if matches!(e.status(), Some(400 | 403 | 404)) && !users.is_empty() =>
                    {
                        // A failure after the first page: record what was
                        // read, marked partial.
                        complete = false;
                        break;
                    },
                    // A failure on the first page leaves nothing to record;
                    // report it rather than imply there were no reactors.
                    Err(e) => return Err(e),
                };
                let n = page.len();
                for raw in page {
                    let u: UserView = view(&raw, route)?;
                    after = Some(after.map_or(u.id, |a| a.max(u.id)));
                    users.push(raw);
                }
                if n < 100 {
                    break;
                }
            }
            let Some(req) = ReqCtx::merged(&pages) else {
                continue;
            };
            if users.is_empty() {
                continue;
            }
            let users_raw: Vec<&str> = users.iter().map(|u| u.get()).collect();
            let data = format!(
                r#"{{"emoji":{},"burst":{burst},"complete":{complete},"users":[{}]}}"#,
                emoji_raw.get(),
                users_raw.join(",")
            );
            let raw = RawValue::from_string(data).map_err(|e| CaptureError::Sink(e.to_string()))?;
            // Custom emoji by id (names can change); unicode emoji by itself.
            let ident = match emoji.id {
                Some(id) => id.to_string(),
                None => emoji.name.clone().unwrap_or_default(),
            };
            let key = format!(
                "discord:reaction_users:{channel}:{message}:{ident}{}",
                if burst { ":burst" } else { "" }
            );
            sink.emit(self.envelope("discord.reaction_users", key, &req, raw)?)?;
        }
        Ok(())
    }

    /// Everyone who voted for one poll answer, as one `discord.poll_voters`
    /// record. A failure on a later page is recorded as `complete: false`.
    pub fn poll_voters(
        &self,
        channel: Snowflake,
        message: Snowflake,
        answer: u32,
        sink: &mut dyn Sink,
    ) -> Result<()> {
        #[derive(Deserialize)]
        struct Voters {
            users: Vec<Box<RawValue>>,
        }
        let route = "/channels/{channel_id}/polls/{message_id}/answers/{answer_id}";
        let mut users: Vec<Box<RawValue>> = Vec::new();
        let mut pages: Vec<ReqCtx> = Vec::new();
        let mut after: Option<Snowflake> = None;
        let mut complete = true;
        loop {
            let mut path =
                format!("/channels/{channel}/polls/{message}/answers/{answer}?limit=100");
            if let Some(a) = after {
                path.push_str(&format!("&after={a}"));
            }
            let page: Voters = match self.get_json(&path, route, Class::Read) {
                Ok((p, _, req)) => {
                    pages.push(req);
                    p
                },
                Err(e) if matches!(e.status(), Some(400 | 403 | 404)) && !users.is_empty() => {
                    complete = false;
                    break;
                },
                Err(e) => return Err(e.into()),
            };
            let n = page.users.len();
            for raw in page.users {
                let u: UserView = view(&raw, route)?;
                after = Some(after.map_or(u.id, |a| a.max(u.id)));
                users.push(raw);
            }
            if n < 100 {
                break;
            }
        }
        let Some(req) = ReqCtx::merged(&pages) else {
            return Ok(());
        };
        let list: Vec<&str> = users.iter().map(|u| u.get()).collect();
        let data = format!(
            r#"{{"answer_id":{answer},"complete":{complete},"users":[{}]}}"#,
            list.join(",")
        );
        let raw = RawValue::from_string(data).map_err(|e| CaptureError::Sink(e.to_string()))?;
        let key = format!("discord:poll_voters:{channel}:{message}:{answer}");
        sink.emit(self.envelope("discord.poll_voters", key, &req, raw)?)
    }

    /// `GET /users/{id}/profile`. Returns `Ok(None)` when captured, or the
    /// HTTP status when Discord refused it (400, 403, 404).
    pub fn user_profile(&self, user: Snowflake, sink: &mut dyn Sink) -> Result<Option<u16>> {
        let route = "/users/{user_id}/profile";
        match self.get_raw(
            &format!("/users/{user}/profile?with_mutual_guilds=true&with_mutual_friends=true"),
            route,
            Class::Read,
        ) {
            Ok((raw, req)) => {
                sink.emit(self.envelope(
                    "discord.user_profile",
                    user_profile_key(self.account(), user),
                    &req,
                    raw,
                )?)?;
                Ok(None)
            },
            Err(CaptureError::Client(e)) if matches!(e.status(), Some(400 | 403 | 404)) => {
                Ok(e.status())
            },
            Err(e) => Err(e),
        }
    }

    /// `GET /users/@me/notes`: the account's private notes on other users,
    /// recorded whole as `discord.notes`. Returns `false` if unavailable.
    pub fn notes(&self, sink: &mut dyn Sink) -> Result<bool> {
        let route = "/users/@me/notes";
        match self.get_raw(route, route, Class::Read) {
            Ok((raw, req)) => {
                let key = match self.account() {
                    Some(a) => format!("discord:notes:{a}"),
                    None => "discord:notes:unknown".to_owned(),
                };
                sink.emit(self.envelope("discord.notes", key, &req, raw)?)?;
                Ok(true)
            },
            Err(CaptureError::Client(e)) if matches!(e.status(), Some(400 | 403 | 404)) => {
                Ok(false)
            },
            Err(e) => Err(e),
        }
    }

    /// `DELETE /channels/{c}/messages/{m}`. `Ok(true)` = deleted, `Ok(false)` = already gone (10008).
    pub fn delete_message(
        &self,
        channel: Snowflake,
        message: Snowflake,
    ) -> std::result::Result<bool, ClientError> {
        let route = "/channels/{channel_id}/messages/{message_id}";
        match self.client.api(
            Method::DELETE,
            &format!("/channels/{channel}/messages/{message}"),
            route,
            Class::Write,
            None,
        ) {
            Ok(_) => Ok(true),
            Err(e) if e.status() == Some(404) && e.code() == Some(10008) => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// `POST /attachments/refresh-urls`: re-sign expired CDN URLs.
    pub fn refresh_urls(&self, urls: &[String]) -> Result<Vec<(String, String)>> {
        #[derive(Deserialize)]
        struct Refreshed {
            original: String,
            refreshed: String,
        }
        #[derive(Deserialize)]
        struct Resp {
            refreshed_urls: Vec<Refreshed>,
        }
        let route = "/attachments/refresh-urls";
        let (body, _) = self.request(
            Method::POST,
            route,
            route,
            Class::Write,
            Some(&json!({"attachment_urls": urls})),
        )?;
        let resp: Resp = serde_json::from_slice(&body).map_err(|e| ClientError::Decode {
            route: route.into(),
            message: e.to_string(),
        })?;
        Ok(resp
            .refreshed_urls
            .into_iter()
            .map(|r| (r.original, r.refreshed))
            .collect())
    }

    /// Download `url` into the blob store (unless already known) and emit `blob.fetched`.
    pub fn fetch_blob(
        &self,
        url: &str,
        role: BlobRole,
        filename: Option<&str>,
        sink: &mut dyn Sink,
    ) -> Result<Option<String>> {
        let key = url_key(url);
        if sink.blob_known(&key) || self.failed.borrow().contains(&key) {
            return Ok(None);
        }
        let res = self.fetch_blob_inner(url, &key, role, filename, sink);
        if let Err(e) = &res
            && !e.is_fatal()
        {
            // Record the server's answer, so "unavailable at the source" is
            // distinguishable from "never tried". A server error is only a
            // failed attempt: it may be temporary, so an audit needs several,
            // spread out, before it believes the source is gone. Rate limits
            // and timeouts say nothing about the file.
            if let CaptureError::Client(ce) = e
                && let Some(reason) = match ce.status() {
                    Some(408 | 425 | 429) => None,
                    Some(400..=499) => Some(DOWNLOAD_REFUSED),
                    Some(500..=599) => Some(DOWNLOAD_FAILED),
                    _ => None,
                }
            {
                self.emit_absent(format!("blob:{key}"), "cdn", reason, ce, sink)?;
            }
            self.failed.borrow_mut().insert(key);
        }
        res
    }

    fn fetch_blob_inner(
        &self,
        url: &str,
        key: &str,
        role: BlobRole,
        filename: Option<&str>,
        sink: &mut dyn Sink,
    ) -> Result<Option<String>> {
        let key = key.to_owned();
        let blobs = self.blobs;
        let attempt = |u: &str| {
            self.client
                .download(u, |r| blobs.put_reader(r).map_err(std::io::Error::other))
        };
        let (stored, meta, fetched_url) = match attempt(url) {
            Ok((s, meta)) => (s, meta, url.to_owned()),
            Err(e) if matches!(e.status(), Some(403 | 404)) && role == BlobRole::Attachment => {
                // A failure to re-sign the link is not the file being gone.
                let refreshed = self.refresh_urls(&[url.to_owned()]).map_err(|e| {
                    if e.is_fatal() {
                        e
                    } else {
                        CaptureError::Client(ClientError::Transport {
                            route: "/attachments/refresh-urls".into(),
                            message: e.to_string(),
                        })
                    }
                })?;
                let Some((_, fresh)) = refreshed.into_iter().next() else {
                    return Err(e.into());
                };
                let (s, meta) = attempt(&fresh)?;
                (s, meta, fresh)
            },
            Err(e) => return Err(e.into()),
        };
        let data = BlobFetched {
            url: fetched_url,
            url_key: key.clone(),
            sha256: stored.sha256.clone(),
            size: stored.size,
            content_type: meta.content_type.clone(),
            filename: filename.map(str::to_owned),
            role,
            http: Some(meta.clone()),
        };
        let req = ReqCtx {
            method: "GET",
            route: "cdn".into(),
            path: key.clone(),
            status: meta.status,
            date: meta.date,
            pages: Vec::new(),
            body: None,
        };
        sink.emit(Envelope::from_value(
            &self.normalizer,
            "blob.fetched",
            format!("blob:{key}"),
            Timestamp::now(),
            self.source("GET", "cdn", Some(&req), Representation::Full, None),
            &data,
        )?)?;
        Ok(Some(stored.sha256))
    }

    /// Fetch every piece of media a message references. Non-fatal failures are
    /// returned as warnings so one dead link never stops an archive run.
    pub fn message_media(
        &self,
        m: &MessageView,
        opts: MediaOptions,
        sink: &mut dyn Sink,
    ) -> Result<Vec<String>> {
        let mut warnings = Vec::new();
        let mut want = Vec::new();
        for r in media_refs(m) {
            let enabled = match r.role {
                BlobRole::Attachment => opts.attachments,
                BlobRole::EmbedMedia => opts.embeds,
                _ => opts.assets,
            };
            if !enabled {
                continue;
            }
            if r.size.is_some_and(|s| s > opts.max_bytes) {
                warnings.push(format!(
                    "{} ({} bytes) exceeds size limit",
                    r.filename.as_deref().unwrap_or(&r.url),
                    r.size.unwrap_or(0)
                ));
                continue;
            }
            want.push((r.url, r.role, r.filename));
        }
        for (url, role, name) in want {
            match self.fetch_blob(&url, role, name.as_deref(), sink) {
                Ok(_) => {},
                Err(e) if !e.is_fatal() => warnings.push(format!("{url}: {e}")),
                Err(e) => return Err(e),
            }
        }
        Ok(warnings)
    }

    /// Fetch a group DM's icon, if it has one.
    pub fn channel_icon(&self, c: &ChannelView, sink: &mut dyn Sink) -> Result<Vec<String>> {
        let Some(hash) = &c.icon else {
            return Ok(Vec::new());
        };
        let url = user_asset_url("channel-icons", c.id, hash);
        match self.fetch_blob(&url, BlobRole::Icon, None, sink) {
            Ok(_) => Ok(Vec::new()),
            Err(e) if !e.is_fatal() => Ok(vec![format!("{url}: {e}")]),
            Err(e) => Err(e),
        }
    }

    /// Fetch a user's avatar and banner.
    pub fn user_assets(&self, u: &UserView, sink: &mut dyn Sink) -> Result<Vec<String>> {
        let mut warnings = Vec::new();
        let mut want = Vec::new();
        if let Some(a) = avatar_url(u) {
            want.push((a, BlobRole::Avatar));
        }
        if let Some(b) = &u.banner {
            want.push((user_asset_url("banners", u.id, b), BlobRole::Banner));
        }
        for (url, role) in want {
            match self.fetch_blob(&url, role, None, sink) {
                Ok(_) => {},
                Err(e) if !e.is_fatal() => warnings.push(format!("{url}: {e}")),
                Err(e) => return Err(e),
            }
        }
        Ok(warnings)
    }
}

/// A piece of media referenced by a message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaRef {
    /// URL to fetch.
    pub url: String,
    /// Role.
    pub role: BlobRole,
    /// Filename, if known.
    pub filename: Option<String>,
    /// Declared size, if known.
    pub size: Option<u64>,
}

/// Every piece of media a message references, including inside forwarded
/// messages: attachments, Discord-hosted embed and component media (with
/// author and footer icons), stickers, custom emoji (in the text and as
/// reactions) and the author's avatar.
pub fn media_refs(m: &MessageView) -> Vec<MediaRef> {
    let mut out = Vec::new();
    let snapshots = m.message_snapshots.as_deref().unwrap_or_default();
    let attachments = m
        .attachments
        .iter()
        .chain(snapshots.iter().flat_map(|s| &s.message.attachments));
    let embeds = m
        .embeds
        .iter()
        .chain(snapshots.iter().flat_map(|s| &s.message.embeds));
    let stickers = m.sticker_items.iter().chain(
        snapshots
            .iter()
            .flat_map(|s| s.message.sticker_items.iter().flatten()),
    );
    for a in attachments {
        out.push(MediaRef {
            url: a.url.clone(),
            role: BlobRole::Attachment,
            filename: Some(a.filename.clone()),
            size: Some(a.size),
        });
    }
    for e in embeds {
        for media in [&e.image, &e.thumbnail, &e.video].into_iter().flatten() {
            let u = media.proxy_url.clone().unwrap_or_else(|| media.url.clone());
            push_hosted(u, &mut out);
        }
        for icon in [&e.author, &e.footer].into_iter().flatten() {
            if let Some(u) = icon
                .proxy_icon_url
                .clone()
                .or_else(|| icon.icon_url.clone())
            {
                push_hosted(u, &mut out);
            }
        }
    }
    for c in m.components.iter().chain(
        snapshots
            .iter()
            .filter_map(|s| s.message.components.as_ref()),
    ) {
        component_media(c, &mut out);
    }
    for text in std::iter::once(m.content.as_str()).chain(
        snapshots
            .iter()
            .filter_map(|s| s.message.content.as_deref()),
    ) {
        for (id, name, animated) in content_emoji(text) {
            out.push(MediaRef {
                url: emoji_url(id, animated),
                role: BlobRole::Emoji,
                filename: Some(name),
                size: None,
            });
        }
    }
    for s in stickers {
        let ext = match s.format_type {
            3 => "json",
            4 => "gif",
            _ => "png",
        };
        out.push(MediaRef {
            url: format!("https://media.discordapp.net/stickers/{}.{ext}", s.id),
            role: BlobRole::Sticker,
            filename: Some(s.name.clone()),
            size: None,
        });
    }
    for r in &m.reactions {
        if let Some(id) = r.emoji.id {
            out.push(MediaRef {
                url: emoji_url(id, r.emoji.animated == Some(true)),
                role: BlobRole::Emoji,
                filename: r.emoji.name.clone(),
                size: None,
            });
        }
    }
    if let Some(u) = avatar_url(&m.author) {
        out.push(MediaRef {
            url: u,
            role: BlobRole::Avatar,
            filename: None,
            size: None,
        });
    }
    let mut seen = std::collections::HashSet::new();
    out.retain(|r| seen.insert(r.url.clone()));
    out
}

/// Reference `u` as embed media if Discord hosts it.
fn push_hosted(u: String, out: &mut Vec<MediaRef>) {
    if url::Url::parse(&u)
        .ok()
        .and_then(|p| p.host_str().map(crate::profile::is_discord_cdn_host))
        .unwrap_or(false)
    {
        out.push(MediaRef {
            url: u,
            role: BlobRole::EmbedMedia,
            filename: None,
            size: None,
        });
    }
}

/// Media inside message components: every unfurled media item (an object
/// with a `proxy_url`), and custom emoji on buttons and select options.
fn component_media(v: &Value, out: &mut Vec<MediaRef>) {
    match v {
        Value::Array(a) => a.iter().for_each(|x| component_media(x, out)),
        Value::Object(o) => {
            if let Some(u) = o.get("proxy_url").and_then(Value::as_str) {
                push_hosted(u.to_owned(), out);
            }
            if let Some(e) = o.get("emoji")
                && let Ok(e) = serde_json::from_value::<EmojiView>(e.clone())
                && let Some(id) = e.id
            {
                out.push(MediaRef {
                    url: emoji_url(id, e.animated == Some(true)),
                    role: BlobRole::Emoji,
                    filename: e.name,
                    size: None,
                });
            }
            o.values().for_each(|x| component_media(x, out));
        },
        _ => {},
    }
}

/// CDN URL of a custom emoji (FORMAT.md §7).
fn emoji_url(id: Snowflake, animated: bool) -> String {
    let ext = if animated { "gif" } else { "png" };
    format!("https://cdn.discordapp.com/emojis/{id}.{ext}")
}

/// Custom emoji written in message text: `<:name:id>` or `<a:name:id>`.
fn content_emoji(text: &str) -> Vec<(Snowflake, String, bool)> {
    let mut out = Vec::new();
    for (i, _) in text.match_indices('<') {
        let rest = &text[i + 1..];
        let (animated, rest) = match rest.strip_prefix("a:") {
            Some(r) => (true, r),
            None => match rest.strip_prefix(':') {
                Some(r) => (false, r),
                None => continue,
            },
        };
        let Some((name, rest)) = rest.split_once(':') else {
            continue;
        };
        let Some((id, _)) = rest.split_once('>') else {
            continue;
        };
        if !name.is_empty()
            && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            && id.bytes().all(|b| b.is_ascii_digit())
            && let Ok(id) = id.parse::<u64>()
        {
            out.push((Snowflake(id), name.to_owned(), animated));
        }
    }
    out
}

impl BlobRole {
    /// Snake-case name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Attachment => "attachment",
            Self::EmbedMedia => "embed_media",
            Self::Sticker => "sticker",
            Self::Emoji => "emoji",
            Self::Avatar => "avatar",
            Self::Banner => "banner",
            Self::Icon => "icon",
        }
    }

    /// True for media that belongs to a specific message (committed only with it).
    pub fn is_message_scoped(self) -> bool {
        matches!(
            self,
            Self::Attachment | Self::EmbedMedia | Self::Sticker | Self::Emoji
        )
    }
}

/// Search scope.
#[derive(Debug, Clone, Copy)]
pub enum SearchScope {
    /// A guild.
    Guild(Snowflake),
    /// A DM or group DM channel.
    Channel(Snowflake),
}

/// CDN URL of a user's avatar, if set.
pub fn avatar_url(u: &UserView) -> Option<String> {
    Some(user_asset_url("avatars", u.id, u.avatar.as_ref()?))
}

/// CDN URL of a user's avatar (`kind` = `avatars`), banner (`banners`) or a
/// group DM's icon (`channel-icons`, with the channel's id) from its hash (FORMAT.md §7).
pub fn user_asset_url(kind: &str, user: Snowflake, hash: &str) -> String {
    let ext = if hash.starts_with("a_") { "gif" } else { "png" };
    format!("https://cdn.discordapp.com/{kind}/{user}/{hash}.{ext}?size=4096")
}

fn encode_path_segment(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~' | b':') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// The verbatim `thread` sub-object of a message, if any.
fn embedded_thread(raw: &RawValue, route: &str) -> Result<Option<Box<RawValue>>> {
    #[derive(Deserialize)]
    struct WithThread {
        #[serde(default)]
        thread: Option<Box<RawValue>>,
    }
    let w: WithThread = view(raw, route)?;
    Ok(w.thread.filter(|t| t.get() != "null"))
}

/// A message's reaction: its verbatim `emoji` object and, when Discord
/// sent `count_details`, how many normal and super (burst) reactions it has.
#[derive(Debug)]
pub struct ReactionRef {
    /// `reactions[].emoji`, verbatim.
    pub emoji: Box<RawValue>,
    /// `count_details.normal`.
    pub normal: Option<u64>,
    /// `count_details.burst`.
    pub burst: Option<u64>,
}

/// The reactions of a message, in order.
fn reaction_emojis(raw: &RawValue, route: &str) -> Result<Vec<ReactionRef>> {
    #[derive(Deserialize)]
    struct Counts {
        #[serde(default)]
        normal: Option<u64>,
        #[serde(default)]
        burst: Option<u64>,
    }
    #[derive(Deserialize)]
    struct R {
        emoji: Box<RawValue>,
        #[serde(default)]
        count_details: Option<Counts>,
    }
    #[derive(Deserialize)]
    struct M {
        #[serde(default)]
        reactions: Option<Vec<R>>,
    }
    let m: M = view(raw, route)?;
    Ok(m.reactions
        .unwrap_or_default()
        .into_iter()
        .map(|r| ReactionRef {
            emoji: r.emoji,
            normal: r.count_details.as_ref().and_then(|c| c.normal),
            burst: r.count_details.as_ref().and_then(|c| c.burst),
        })
        .collect())
}

/// `observation.absent` reason: the server answered that the file is not
/// available (4xx).
pub const DOWNLOAD_REFUSED: &str = "download refused";
/// `observation.absent` reason: the server failed on every retry (5xx).
pub const DOWNLOAD_FAILED: &str = "download failed";

/// Key of the "is there a DM with this user" lookup (FORMAT.md §5.1).
pub fn dm_lookup_key(account: Option<Snowflake>, user: Snowflake) -> String {
    match account {
        Some(a) => format!("discord:dm:{a}:{user}"),
        None => format!("discord:dm:unknown:{user}"),
    }
}

/// Key of a relationship record: relationships are relative to the account.
pub fn relationship_key(account: Option<Snowflake>, user: Snowflake) -> String {
    match account {
        Some(a) => format!("discord:relationship:{a}:{user}"),
        None => format!("discord:relationship:unknown:{user}"),
    }
}

/// Key of a user-profile record: profiles (mutuals, notes) are viewer-relative.
pub fn user_profile_key(account: Option<Snowflake>, user: Snowflake) -> String {
    match account {
        Some(a) => format!("discord:user_profile:{a}:{user}"),
        None => format!("discord:user_profile:unknown:{user}"),
    }
}

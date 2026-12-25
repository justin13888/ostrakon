//! Lenient projections of Discord objects used to *operate* (index, select,
//! delete). Unknown fields are ignored and nearly everything is optional, so
//! new Discord fields never stop the tool; strictness lives in
//! [`super::strict`] and is reported as gaps.

use serde::Deserialize;
use serde::Serialize;
use serde_json::Value;

use crate::Snowflake;

/// A user, as embedded anywhere.
#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct UserView {
    /// Id.
    pub id: Snowflake,
    /// Unique username.
    #[serde(default)]
    pub username: String,
    /// Display name.
    #[serde(default)]
    pub global_name: Option<String>,
    /// Avatar hash.
    #[serde(default)]
    pub avatar: Option<String>,
    /// Banner hash.
    #[serde(default)]
    pub banner: Option<String>,
    /// Legacy discriminator.
    #[serde(default)]
    pub discriminator: Option<String>,
    /// Bot account.
    #[serde(default)]
    pub bot: Option<bool>,
}

impl UserView {
    /// Best human-readable name.
    pub fn display(&self) -> &str {
        self.global_name
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.username)
    }
}

/// Permission overwrite.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct OverwriteView {
    /// Role or user id.
    pub id: Snowflake,
    /// 0 = role, 1 = member.
    #[serde(rename = "type")]
    pub kind: u8,
    /// Allowed bits (decimal string).
    #[serde(with = "perm_str")]
    pub allow: u64,
    /// Denied bits (decimal string).
    #[serde(with = "perm_str")]
    pub deny: u64,
}

/// A channel (DM, group DM, guild channel, or thread).
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ChannelView {
    /// Id.
    pub id: Snowflake,
    /// Channel type number.
    #[serde(rename = "type")]
    pub kind: u8,
    /// Guild, if any.
    #[serde(default)]
    pub guild_id: Option<Snowflake>,
    /// Name (absent for 1:1 DMs).
    #[serde(default)]
    pub name: Option<String>,
    /// Parent category / thread parent.
    #[serde(default)]
    pub parent_id: Option<Snowflake>,
    /// Owner (group DMs, threads).
    #[serde(default)]
    pub owner_id: Option<Snowflake>,
    /// Icon hash (group DMs).
    #[serde(default)]
    pub icon: Option<String>,
    /// Newest message id.
    #[serde(default)]
    pub last_message_id: Option<Snowflake>,
    /// Sort position.
    #[serde(default)]
    pub position: Option<i64>,
    /// DM / group DM recipients.
    #[serde(default)]
    pub recipients: Vec<UserView>,
    /// Overwrites.
    #[serde(default)]
    pub permission_overwrites: Vec<OverwriteView>,
    /// Thread metadata.
    #[serde(default)]
    pub thread_metadata: Option<Value>,
}

/// Channel type numbers.
pub mod channel_type {
    /// Guild text.
    pub const GUILD_TEXT: u8 = 0;
    /// 1:1 DM.
    pub const DM: u8 = 1;
    /// Voice (has text chat).
    pub const GUILD_VOICE: u8 = 2;
    /// Group DM.
    pub const GROUP_DM: u8 = 3;
    /// Category.
    pub const GUILD_CATEGORY: u8 = 4;
    /// Announcement.
    pub const GUILD_ANNOUNCEMENT: u8 = 5;
    /// Announcement thread.
    pub const ANNOUNCEMENT_THREAD: u8 = 10;
    /// Public thread.
    pub const PUBLIC_THREAD: u8 = 11;
    /// Private thread.
    pub const PRIVATE_THREAD: u8 = 12;
    /// Stage (has text chat).
    pub const GUILD_STAGE_VOICE: u8 = 13;
    /// Directory.
    pub const GUILD_DIRECTORY: u8 = 14;
    /// Forum.
    pub const GUILD_FORUM: u8 = 15;
    /// Media.
    pub const GUILD_MEDIA: u8 = 16;

    /// Channels whose messages can be listed directly.
    pub fn has_messages(t: u8) -> bool {
        matches!(
            t,
            GUILD_TEXT
                | DM
                | GUILD_VOICE
                | GROUP_DM
                | GUILD_ANNOUNCEMENT
                | ANNOUNCEMENT_THREAD
                | PUBLIC_THREAD
                | PRIVATE_THREAD
                | GUILD_STAGE_VOICE
        )
    }

    /// Thread types.
    pub fn is_thread(t: u8) -> bool {
        matches!(t, ANNOUNCEMENT_THREAD | PUBLIC_THREAD | PRIVATE_THREAD)
    }

    /// Channels that can have threads.
    pub fn has_threads(t: u8) -> bool {
        matches!(
            t,
            GUILD_TEXT | GUILD_ANNOUNCEMENT | GUILD_FORUM | GUILD_MEDIA
        )
    }
}

/// A role.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct RoleView {
    /// Id (`@everyone` has the guild id).
    pub id: Snowflake,
    /// Name.
    #[serde(default)]
    pub name: String,
    /// Permission bits.
    #[serde(with = "perm_str")]
    pub permissions: u64,
}

/// A guild.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct GuildView {
    /// Id.
    pub id: Snowflake,
    /// Name.
    #[serde(default)]
    pub name: String,
    /// Icon hash.
    #[serde(default)]
    pub icon: Option<String>,
    /// Owner.
    #[serde(default)]
    pub owner_id: Option<Snowflake>,
    /// Roles (full guild object only).
    #[serde(default)]
    pub roles: Vec<RoleView>,
}

/// A guild member.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct MemberView {
    /// User, if included.
    #[serde(default)]
    pub user: Option<UserView>,
    /// Nickname.
    #[serde(default)]
    pub nick: Option<String>,
    /// Role ids.
    #[serde(default)]
    pub roles: Vec<Snowflake>,
}

/// An attachment.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct AttachmentView {
    /// Id.
    pub id: Snowflake,
    /// Filename.
    #[serde(default)]
    pub filename: String,
    /// MIME type.
    #[serde(default)]
    pub content_type: Option<String>,
    /// Size in bytes.
    #[serde(default)]
    pub size: u64,
    /// CDN URL.
    pub url: String,
    /// Media proxy URL.
    #[serde(default)]
    pub proxy_url: Option<String>,
}

/// Embed media (image, thumbnail, video).
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct EmbedMediaView {
    /// Original URL.
    pub url: String,
    /// Discord proxy URL.
    #[serde(default)]
    pub proxy_url: Option<String>,
}

/// An embed (only media fields matter operationally).
#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct EmbedView {
    /// Embed type.
    #[serde(default, rename = "type")]
    pub kind: Option<String>,
    /// Title.
    #[serde(default)]
    pub title: Option<String>,
    /// URL.
    #[serde(default)]
    pub url: Option<String>,
    /// Image.
    #[serde(default)]
    pub image: Option<EmbedMediaView>,
    /// Thumbnail.
    #[serde(default)]
    pub thumbnail: Option<EmbedMediaView>,
    /// Video.
    #[serde(default)]
    pub video: Option<EmbedMediaView>,
    /// Author line.
    #[serde(default)]
    pub author: Option<EmbedIconView>,
    /// Footer line.
    #[serde(default)]
    pub footer: Option<EmbedIconView>,
}

/// The icon of an embed's author or footer.
#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct EmbedIconView {
    /// Original URL.
    #[serde(default)]
    pub icon_url: Option<String>,
    /// Discord proxy URL.
    #[serde(default)]
    pub proxy_icon_url: Option<String>,
}

/// A poll: only what is needed to read who voted.
#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct PollView {
    /// Answers.
    #[serde(default)]
    pub answers: Vec<PollAnswerView>,
    /// Counts, when Discord sent them.
    #[serde(default)]
    pub results: Option<PollResultsView>,
}

/// One poll answer.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct PollAnswerView {
    /// Answer id.
    pub answer_id: u32,
}

/// Poll results.
#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct PollResultsView {
    /// Votes per answer.
    #[serde(default)]
    pub answer_counts: Vec<PollCountView>,
}

/// Votes for one answer.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct PollCountView {
    /// Answer id.
    pub id: u32,
    /// Votes.
    pub count: u64,
}

impl PollView {
    /// Each answer id with its vote count (`None` = Discord sent no results;
    /// an answer missing from the results has no votes).
    pub fn counts(&self) -> Vec<(u32, Option<u64>)> {
        self.answers
            .iter()
            .map(|a| {
                let n = self.results.as_ref().map(|r| {
                    r.answer_counts
                        .iter()
                        .find(|c| c.id == a.answer_id)
                        .map_or(0, |c| c.count)
                });
                (a.answer_id, n)
            })
            .collect()
    }
}

/// A reaction emoji.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct EmojiView {
    /// Custom emoji id.
    #[serde(default)]
    pub id: Option<Snowflake>,
    /// Unicode or custom name.
    #[serde(default)]
    pub name: Option<String>,
    /// Animated.
    #[serde(default)]
    pub animated: Option<bool>,
}

impl EmojiView {
    /// The `{emoji}` path segment for reaction routes (`name:id` or unicode).
    pub fn route_segment(&self) -> String {
        match (&self.name, self.id) {
            (Some(n), Some(id)) => format!("{n}:{id}"),
            (None, Some(id)) => format!("_:{id}"),
            (Some(n), None) => n.clone(),
            (None, None) => String::new(),
        }
    }
}

/// A reaction summary.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ReactionView {
    /// Total count.
    #[serde(default)]
    pub count: u32,
    /// Emoji.
    pub emoji: EmojiView,
    /// Burst (super) reaction counts.
    #[serde(default)]
    pub count_details: Option<Value>,
}

/// A sticker reference.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct StickerItemView {
    /// Id.
    pub id: Snowflake,
    /// Name.
    #[serde(default)]
    pub name: String,
    /// 1 PNG, 2 APNG, 3 Lottie, 4 GIF.
    #[serde(default)]
    pub format_type: u8,
}

/// A message.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct MessageView {
    /// Id.
    pub id: Snowflake,
    /// Channel.
    pub channel_id: Snowflake,
    /// Message type number.
    #[serde(default, rename = "type")]
    pub kind: u8,
    /// Author.
    pub author: UserView,
    /// Text.
    #[serde(default)]
    pub content: String,
    /// Sent at (ISO 8601).
    #[serde(default)]
    pub timestamp: String,
    /// Edited at.
    #[serde(default)]
    pub edited_timestamp: Option<String>,
    /// Attachments.
    #[serde(default)]
    pub attachments: Vec<AttachmentView>,
    /// Embeds.
    #[serde(default)]
    pub embeds: Vec<EmbedView>,
    /// Reactions.
    #[serde(default)]
    pub reactions: Vec<ReactionView>,
    /// Stickers.
    #[serde(default)]
    pub sticker_items: Vec<StickerItemView>,
    /// Pinned.
    #[serde(default)]
    pub pinned: bool,
    /// Webhook author.
    #[serde(default)]
    pub webhook_id: Option<Snowflake>,
    /// Reply / forward reference.
    #[serde(default)]
    pub message_reference: Option<Value>,
    /// Thread started from this message.
    #[serde(default)]
    pub thread: Option<ChannelView>,
    /// Forwarded messages: Discord's copy of each, with its own media.
    #[serde(default)]
    pub message_snapshots: Option<Vec<SnapshotView>>,
    /// Components (buttons, galleries, ...), untyped.
    #[serde(default)]
    pub components: Option<Value>,
    /// Poll.
    #[serde(default)]
    pub poll: Option<PollView>,
}

/// A forwarded message's snapshot (`message_snapshots[]`).
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct SnapshotView {
    /// The forwarded content.
    pub message: SnapshotMessageView,
}

/// The parts of a forwarded message that reference media.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct SnapshotMessageView {
    /// Text.
    #[serde(default)]
    pub content: Option<String>,
    /// Components.
    #[serde(default)]
    pub components: Option<Value>,
    /// Attachments.
    #[serde(default)]
    pub attachments: Vec<AttachmentView>,
    /// Embeds.
    #[serde(default)]
    pub embeds: Vec<EmbedView>,
    /// Stickers.
    #[serde(default)]
    pub sticker_items: Option<Vec<StickerItemView>>,
}

impl MessageView {
    /// The message this one replies to or forwards (`message_reference.message_id`).
    pub fn reference_id(&self) -> Option<Snowflake> {
        self.message_reference
            .as_ref()?
            .get("message_id")?
            .as_str()?
            .parse()
            .ok()
    }
}

/// A relationship (friend, blocked, request).
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct RelationshipView {
    /// Other user's id.
    pub id: Snowflake,
    /// Type number.
    #[serde(rename = "type")]
    pub kind: u8,
    /// The user.
    pub user: UserView,
    /// Private nickname.
    #[serde(default)]
    pub nickname: Option<String>,
    /// When the relationship started (ISO 8601).
    #[serde(default)]
    pub since: Option<String>,
}

/// Search response: `messages` is a list of context groups (hit plus neighbours).
#[derive(Debug, Clone, Deserialize)]
pub struct SearchResponse {
    /// Groups of raw messages.
    #[serde(default)]
    pub messages: Vec<Vec<Box<serde_json::value::RawValue>>>,
    /// Total hits.
    #[serde(default)]
    pub total_results: u64,
    /// Threads referenced.
    #[serde(default)]
    pub threads: Vec<Box<serde_json::value::RawValue>>,
}

/// Archived-thread listing.
#[derive(Debug, Clone, Deserialize)]
pub struct ThreadListResponse {
    /// Threads (raw).
    #[serde(default)]
    pub threads: Vec<Box<serde_json::value::RawValue>>,
    /// Whether more pages exist.
    #[serde(default)]
    pub has_more: bool,
}

mod perm_str {
    use serde::Deserialize;
    use serde::Deserializer;
    use serde::Serializer;

    pub fn serialize<S: Serializer>(v: &u64, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(v)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<u64, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum P {
            S(String),
            N(u64),
        }
        match P::deserialize(d)? {
            P::S(s) => s.parse().map_err(serde::de::Error::custom),
            P::N(n) => Ok(n),
        }
    }
}

//! Strict Discord API v10 models (validation only).
//!
//! Every struct denies unknown fields, every enum is exhaustive, and every
//! bitfield is checked against its known-bit mask. A failure here is a *gap*:
//! the archive still holds the verbatim bytes, and the model is extended.
//! Field lists follow discord.com/developers/docs plus fields observed on user
//! (non-bot) sessions; they are expected to grow as gaps are discovered live.

#![allow(missing_docs)] // field names are Discord's; see the API docs.

use serde::Deserialize;
use serde::Deserializer;
use serde_json::Value;
use serde_repr::Deserialize_repr;

use crate::Snowflake;

/// Declares a bitfield newtype that rejects unknown bits.
macro_rules! flags {
    ($name:ident : $repr:ty = $mask:expr) => {
        #[derive(Debug, Clone, Copy)]
        pub struct $name(pub $repr);
        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                let v = <$repr>::deserialize(d)?;
                let unknown = v & !($mask);
                if unknown != 0 {
                    return Err(serde::de::Error::custom(format!(
                        concat!("unknown ", stringify!($name), " bits {:#x} in {:#x}"),
                        unknown, v
                    )));
                }
                Ok(Self(v))
            }
        }
    };
}

/// A permission bitfield, serialised by Discord as a decimal string.
#[derive(Debug, Clone, Copy)]
pub struct PermissionString(pub u64);
impl<'de> Deserialize<'de> for PermissionString {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        s.parse()
            .map(Self)
            .map_err(|_| serde::de::Error::custom(format!("invalid permission string {s:?}")))
    }
}

/// ISO 8601 timestamp as sent by Discord.
pub type Iso8601 = String;

/// A value only ever observed empty or `null` (as an array element or behind
/// `Option`): any actual value is a gap, so its shape gets modelled when first
/// seen instead of being assumed.
#[derive(Debug)]
pub struct Unobserved;
impl<'de> Deserialize<'de> for Unobserved {
    fn deserialize<D: Deserializer<'de>>(_: D) -> Result<Self, D::Error> {
        Err(serde::de::Error::custom(
            "element shape not observed yet; extend the strict model",
        ))
    }
}

// Bits: STAFF..ACTIVE_DEVELOPER per docs, plus user-client-visible bits.
flags!(UserFlags: u64 = (1 << 0) | (1 << 1) | (1 << 2) | (1 << 3) | (1 << 6) | (1 << 7) | (1 << 8) | (1 << 9)
    | (1 << 14) | (1 << 16) | (1 << 17) | (1 << 18) | (1 << 19) | (1 << 22) | (1 << 33)
    | (1 << 4) | (1 << 5) | (1 << 10) | (1 << 11) | (1 << 12) | (1 << 13) | (1 << 15) | (1 << 20) | (1 << 21) | (1 << 23) | (1 << 24) | (1 << 25) | (1 << 34) | (1 << 35) | (1 << 36) | (1 << 39) | (1 << 40) | (1 << 42) | (1 << 43) | (1 << 44));
// CROSSPOSTED..IS_VOICE_MESSAGE, SUPPRESS_NOTIFICATIONS, HAS_SNAPSHOT, IS_COMPONENTS_V2 and neighbours.
flags!(MessageFlags: u64 = (1 << 0) | (1 << 1) | (1 << 2) | (1 << 3) | (1 << 4) | (1 << 5) | (1 << 6) | (1 << 7)
    | (1 << 8) | (1 << 12) | (1 << 13) | (1 << 14) | (1 << 15) | (1 << 10));
// IS_CLIP, IS_THUMBNAIL, IS_REMIX, IS_SPOILER, CONTAINS_EXPLICIT_MEDIA, IS_ANIMATED.
flags!(AttachmentFlags: u64 = (1 << 0) | (1 << 1) | (1 << 2) | (1 << 3) | (1 << 4) | (1 << 5) | (1 << 6));
// GUILD_FEED_REMOVED, PINNED, ACTIVE_CHANNELS_REMOVED, REQUIRE_TAG, IS_SPAM, ..., HIDE_MEDIA_DOWNLOAD_OPTIONS
flags!(ChannelFlags: u64 = (1 << 0) | (1 << 1) | (1 << 2) | (1 << 4) | (1 << 5) | (1 << 7) | (1 << 8) | (1 << 9) | (1 << 10)
    | (1 << 11) | (1 << 13) | (1 << 14) | (1 << 15) | (1 << 16) | (1 << 17) | (1 << 18) | (1 << 19) | (1 << 20)
    // Observed live, undocumented: 23 on DMs; 24 and 25 on guild channels.
    | (1 << 21) | (1 << 23) | (1 << 24) | (1 << 25));
flags!(MemberFlags: u64 = 0x3ff | (1 << 10) | (1 << 11) | (1 << 12) | (1 << 13) | (1 << 14) | (1 << 15));
flags!(EmbedFlags: u64 = (1 << 5) | (1 << 4));

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AvatarDecorationData {
    pub asset: String,
    pub sku_id: Option<Snowflake>,
    #[serde(default)]
    pub expires_at: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PrimaryGuild {
    pub identity_guild_id: Option<Snowflake>,
    pub identity_enabled: Option<bool>,
    pub tag: Option<String>,
    pub badge: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Nameplate {
    pub sku_id: Option<Snowflake>,
    pub asset: String,
    pub label: Option<String>,
    pub palette: Option<String>,
    #[serde(default)]
    pub expires_at: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Collectibles {
    pub nameplate: Option<Nameplate>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DisplayNameStyles {
    pub font_id: u32,
    pub effect_id: u32,
    pub colors: Vec<u32>,
}

/// Users as embedded in messages, members, relationships, recipients.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct User {
    pub id: Snowflake,
    pub username: String,
    pub discriminator: String,
    pub global_name: Option<String>,
    pub avatar: Option<String>,
    #[serde(default)]
    pub bot: Option<bool>,
    #[serde(default)]
    pub system: Option<bool>,
    #[serde(default)]
    pub mfa_enabled: Option<bool>,
    #[serde(default)]
    pub banner: Option<String>,
    #[serde(default)]
    pub banner_color: Option<String>,
    #[serde(default)]
    pub accent_color: Option<u32>,
    #[serde(default)]
    pub locale: Option<String>,
    #[serde(default)]
    pub verified: Option<bool>,
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub phone: Option<String>,
    #[serde(default)]
    pub flags: Option<UserFlags>,
    #[serde(default)]
    pub premium_type: Option<u8>,
    #[serde(default)]
    pub public_flags: Option<UserFlags>,
    #[serde(default)]
    pub avatar_decoration_data: Option<AvatarDecorationData>,
    #[serde(default)]
    pub collectibles: Option<Collectibles>,
    #[serde(default)]
    pub display_name_styles: Option<DisplayNameStyles>,
    #[serde(default)]
    pub primary_guild: Option<PrimaryGuild>,
    #[serde(default)]
    pub clan: Option<PrimaryGuild>,
    #[serde(default)]
    pub nsfw_allowed: Option<bool>,
    #[serde(default)]
    pub purchased_flags: Option<u64>,
    #[serde(default)]
    pub premium_usage_flags: Option<u64>,
    #[serde(default)]
    pub bio: Option<String>,
    #[serde(default)]
    pub pronouns: Option<String>,
    #[serde(default)]
    pub authenticator_types: Option<Vec<u8>>,
    #[serde(default)]
    pub age_verification_status: Option<u8>,
    #[serde(default)]
    pub linked_users: Option<Vec<Unobserved>>,
    #[serde(default)]
    pub store_country: Option<StoreCountry>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StoreCountry {
    pub country: String,
    pub is_locked: bool,
    /// Observed only as `null` so far.
    pub set_at: Option<Unobserved>,
}

#[derive(Debug, Deserialize_repr)]
#[repr(u8)]
pub enum RelationshipType {
    None = 0,
    Friend = 1,
    Blocked = 2,
    IncomingRequest = 3,
    OutgoingRequest = 4,
    Implicit = 5,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Relationship {
    pub id: Snowflake,
    #[serde(rename = "type")]
    pub kind: RelationshipType,
    pub user: User,
    pub nickname: Option<String>,
    #[serde(default)]
    pub since: Option<Iso8601>,
    #[serde(default)]
    pub is_spam_request: Option<bool>,
    #[serde(default)]
    pub user_ignored: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize_repr)]
#[repr(u8)]
pub enum ChannelType {
    GuildText = 0,
    Dm = 1,
    GuildVoice = 2,
    GroupDm = 3,
    GuildCategory = 4,
    GuildAnnouncement = 5,
    AnnouncementThread = 10,
    PublicThread = 11,
    PrivateThread = 12,
    GuildStageVoice = 13,
    GuildDirectory = 14,
    GuildForum = 15,
    GuildMedia = 16,
    /// Observed live in guild channel lists; undocumented (no topic/messages
    /// fields seen). Named by number until Discord documents it.
    Undocumented20 = 20,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Overwrite {
    pub id: Snowflake,
    #[serde(rename = "type")]
    pub kind: u8,
    pub allow: PermissionString,
    pub deny: PermissionString,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThreadMetadata {
    pub archived: bool,
    pub auto_archive_duration: u32,
    pub archive_timestamp: Iso8601,
    pub locked: bool,
    #[serde(default)]
    pub invitable: Option<bool>,
    #[serde(default)]
    pub create_timestamp: Option<Iso8601>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThreadMember {
    #[serde(default)]
    pub id: Option<Snowflake>,
    #[serde(default)]
    pub user_id: Option<Snowflake>,
    pub join_timestamp: Iso8601,
    pub flags: u64,
    #[serde(default)]
    pub muted: Option<bool>,
    #[serde(default)]
    pub mute_config: Option<Value>,
    #[serde(default)]
    pub member: Option<Box<GuildMember>>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ForumTag {
    pub id: Snowflake,
    pub name: String,
    pub moderated: bool,
    pub emoji_id: Option<Snowflake>,
    pub emoji_name: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DefaultReaction {
    pub emoji_id: Option<Snowflake>,
    pub emoji_name: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Channel {
    pub id: Snowflake,
    #[serde(rename = "type")]
    pub kind: ChannelType,
    #[serde(default)]
    pub guild_id: Option<Snowflake>,
    #[serde(default)]
    pub position: Option<i32>,
    #[serde(default)]
    pub permission_overwrites: Option<Vec<Overwrite>>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub topic: Option<String>,
    #[serde(default)]
    pub nsfw: Option<bool>,
    #[serde(default)]
    pub last_message_id: Option<Snowflake>,
    #[serde(default)]
    pub bitrate: Option<u32>,
    #[serde(default)]
    pub user_limit: Option<u32>,
    #[serde(default)]
    pub rate_limit_per_user: Option<u32>,
    #[serde(default)]
    pub recipients: Option<Vec<User>>,
    #[serde(default)]
    pub recipient_flags: Option<u64>,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub owner_id: Option<Snowflake>,
    #[serde(default)]
    pub application_id: Option<Snowflake>,
    #[serde(default)]
    pub managed: Option<bool>,
    #[serde(default)]
    pub parent_id: Option<Snowflake>,
    #[serde(default)]
    pub last_pin_timestamp: Option<Iso8601>,
    #[serde(default)]
    pub rtc_region: Option<String>,
    #[serde(default)]
    pub video_quality_mode: Option<u8>,
    #[serde(default)]
    pub message_count: Option<u32>,
    #[serde(default)]
    pub member_count: Option<u32>,
    #[serde(default)]
    pub thread_metadata: Option<ThreadMetadata>,
    #[serde(default)]
    pub member: Option<ThreadMember>,
    #[serde(default)]
    pub default_auto_archive_duration: Option<u32>,
    #[serde(default)]
    pub permissions: Option<PermissionString>,
    #[serde(default)]
    pub flags: Option<ChannelFlags>,
    #[serde(default)]
    pub total_message_sent: Option<u32>,
    #[serde(default)]
    pub available_tags: Option<Vec<ForumTag>>,
    #[serde(default)]
    pub applied_tags: Option<Vec<Snowflake>>,
    #[serde(default)]
    pub default_reaction_emoji: Option<DefaultReaction>,
    #[serde(default)]
    pub default_thread_rate_limit_per_user: Option<u32>,
    #[serde(default)]
    pub default_sort_order: Option<u8>,
    #[serde(default)]
    pub default_forum_layout: Option<u8>,
    #[serde(default)]
    pub default_tag_setting: Option<String>,
    #[serde(default)]
    pub is_spam: Option<bool>,
    #[serde(default)]
    pub is_message_request: Option<bool>,
    #[serde(default)]
    pub is_message_request_timestamp: Option<Iso8601>,
    #[serde(default)]
    pub safety_warnings: Option<Vec<Value>>,
    #[serde(default)]
    pub blocked_user_warning_dismissed: Option<bool>,
    #[serde(default)]
    pub version: Option<u64>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub icon_emoji: Option<Value>,
    #[serde(default)]
    pub theme_color: Option<u32>,
    #[serde(default)]
    pub voice_background_display: Option<Value>,
    #[serde(default)]
    pub hd_streaming_until: Option<Iso8601>,
    #[serde(default)]
    pub hd_streaming_buyer_id: Option<Snowflake>,
    #[serde(default)]
    pub thread_member_count: Option<u32>,
    /// Observed only as `null` so far.
    #[serde(default)]
    pub voice_hangout: Option<Unobserved>,
    #[serde(default)]
    pub template: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoleTags {
    #[serde(default)]
    pub bot_id: Option<Snowflake>,
    #[serde(default)]
    pub integration_id: Option<Snowflake>,
    #[serde(default)]
    pub premium_subscriber: Option<()>,
    #[serde(default)]
    pub subscription_listing_id: Option<Snowflake>,
    #[serde(default)]
    pub available_for_purchase: Option<()>,
    #[serde(default)]
    pub guild_connections: Option<()>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoleColors {
    pub primary_color: u32,
    pub secondary_color: Option<u32>,
    pub tertiary_color: Option<u32>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Role {
    pub id: Snowflake,
    pub name: String,
    pub color: u32,
    #[serde(default)]
    pub colors: Option<RoleColors>,
    pub hoist: bool,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub unicode_emoji: Option<String>,
    pub position: i32,
    pub permissions: PermissionString,
    pub managed: bool,
    pub mentionable: bool,
    #[serde(default)]
    pub tags: Option<RoleTags>,
    pub flags: u64,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub version: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Emoji {
    pub id: Option<Snowflake>,
    pub name: Option<String>,
    #[serde(default)]
    pub roles: Option<Vec<Snowflake>>,
    #[serde(default)]
    pub user: Option<User>,
    #[serde(default)]
    pub require_colons: Option<bool>,
    #[serde(default)]
    pub managed: Option<bool>,
    #[serde(default)]
    pub animated: Option<bool>,
    #[serde(default)]
    pub available: Option<bool>,
}

#[derive(Debug, Deserialize_repr)]
#[repr(u8)]
pub enum StickerFormat {
    Png = 1,
    Apng = 2,
    Lottie = 3,
    Gif = 4,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StickerItem {
    pub id: Snowflake,
    pub name: String,
    pub format_type: StickerFormat,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sticker {
    pub id: Snowflake,
    #[serde(default)]
    pub pack_id: Option<Snowflake>,
    pub name: String,
    pub description: Option<String>,
    pub tags: String,
    #[serde(rename = "type")]
    pub kind: u8,
    pub format_type: StickerFormat,
    #[serde(default)]
    pub available: Option<bool>,
    #[serde(default)]
    pub guild_id: Option<Snowflake>,
    #[serde(default)]
    pub user: Option<User>,
    #[serde(default)]
    pub sort_value: Option<i32>,
    #[serde(default)]
    pub asset: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Guild {
    pub id: Snowflake,
    pub name: String,
    pub icon: Option<String>,
    #[serde(default)]
    pub icon_hash: Option<String>,
    #[serde(default)]
    pub splash: Option<String>,
    #[serde(default)]
    pub discovery_splash: Option<String>,
    #[serde(default)]
    pub owner: Option<bool>,
    #[serde(default)]
    pub owner_id: Option<Snowflake>,
    #[serde(default)]
    pub permissions: Option<PermissionString>,
    #[serde(default)]
    pub region: Option<String>,
    #[serde(default)]
    pub afk_channel_id: Option<Snowflake>,
    #[serde(default)]
    pub verification_role_id: Option<Snowflake>,
    /// Observed only as `null` so far.
    #[serde(default)]
    pub linked_game_organization: Option<Unobserved>,
    /// Observed only as `null` so far.
    #[serde(default)]
    pub official_message_color: Option<Unobserved>,
    #[serde(default)]
    pub owner_configured_content_level: Option<u8>,
    #[serde(default)]
    pub premium_progress_bar_enabled_user_updated_at: Option<Iso8601>,
    /// Observed only as `null` so far.
    #[serde(default)]
    pub theme: Option<Unobserved>,
    #[serde(default)]
    pub afk_timeout: Option<u32>,
    #[serde(default)]
    pub widget_enabled: Option<bool>,
    #[serde(default)]
    pub widget_channel_id: Option<Snowflake>,
    #[serde(default)]
    pub verification_level: Option<u8>,
    #[serde(default)]
    pub default_message_notifications: Option<u8>,
    #[serde(default)]
    pub explicit_content_filter: Option<u8>,
    #[serde(default)]
    pub roles: Option<Vec<Role>>,
    #[serde(default)]
    pub emojis: Option<Vec<Emoji>>,
    pub features: Vec<String>,
    #[serde(default)]
    pub mfa_level: Option<u8>,
    #[serde(default)]
    pub application_id: Option<Snowflake>,
    #[serde(default)]
    pub system_channel_id: Option<Snowflake>,
    #[serde(default)]
    pub system_channel_flags: Option<u64>,
    #[serde(default)]
    pub rules_channel_id: Option<Snowflake>,
    #[serde(default)]
    pub max_presences: Option<u32>,
    #[serde(default)]
    pub max_members: Option<u32>,
    #[serde(default)]
    pub vanity_url_code: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub banner: Option<String>,
    #[serde(default)]
    pub premium_tier: Option<u8>,
    #[serde(default)]
    pub premium_subscription_count: Option<u32>,
    #[serde(default)]
    pub preferred_locale: Option<String>,
    #[serde(default)]
    pub public_updates_channel_id: Option<Snowflake>,
    #[serde(default)]
    pub max_video_channel_users: Option<u32>,
    #[serde(default)]
    pub max_stage_video_channel_users: Option<u32>,
    #[serde(default)]
    pub approximate_member_count: Option<u32>,
    #[serde(default)]
    pub approximate_presence_count: Option<u32>,
    #[serde(default)]
    pub welcome_screen: Option<Value>,
    #[serde(default)]
    pub nsfw: Option<bool>,
    #[serde(default)]
    pub nsfw_level: Option<u8>,
    #[serde(default)]
    pub stickers: Option<Vec<Sticker>>,
    #[serde(default)]
    pub premium_progress_bar_enabled: Option<bool>,
    #[serde(default)]
    pub safety_alerts_channel_id: Option<Snowflake>,
    #[serde(default)]
    pub incidents_data: Option<Value>,
    #[serde(default)]
    pub banner_hash: Option<String>,
    #[serde(default)]
    pub home_header: Option<String>,
    #[serde(default)]
    pub hub_type: Option<u8>,
    #[serde(default)]
    pub latest_onboarding_question_id: Option<Snowflake>,
    #[serde(default)]
    pub inventory_settings: Option<Value>,
    #[serde(default)]
    pub embed_enabled: Option<bool>,
    #[serde(default)]
    pub embed_channel_id: Option<Snowflake>,
    #[serde(default)]
    pub profile: Option<Value>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuildMember {
    #[serde(default)]
    pub user: Option<User>,
    #[serde(default)]
    pub nick: Option<String>,
    #[serde(default)]
    pub avatar: Option<String>,
    #[serde(default)]
    pub banner: Option<String>,
    #[serde(default)]
    pub bio: Option<String>,
    pub roles: Vec<Snowflake>,
    pub joined_at: Option<Iso8601>,
    #[serde(default)]
    pub premium_since: Option<Iso8601>,
    #[serde(default)]
    pub deaf: Option<bool>,
    #[serde(default)]
    pub mute: Option<bool>,
    #[serde(default)]
    pub flags: Option<MemberFlags>,
    #[serde(default)]
    pub pending: Option<bool>,
    #[serde(default)]
    pub permissions: Option<PermissionString>,
    #[serde(default)]
    pub communication_disabled_until: Option<Iso8601>,
    #[serde(default)]
    pub avatar_decoration_data: Option<AvatarDecorationData>,
    #[serde(default)]
    pub collectibles: Option<Collectibles>,
    #[serde(default)]
    pub display_name_styles: Option<DisplayNameStyles>,
    #[serde(default)]
    pub unusual_dm_activity_until: Option<Iso8601>,
    /// Observed only as `null` so far.
    #[serde(default)]
    pub member_gaming_leaderboard_data: Option<Unobserved>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize_repr)]
#[repr(u8)]
pub enum MessageType {
    Default = 0,
    RecipientAdd = 1,
    RecipientRemove = 2,
    Call = 3,
    ChannelNameChange = 4,
    ChannelIconChange = 5,
    ChannelPinnedMessage = 6,
    UserJoin = 7,
    GuildBoost = 8,
    GuildBoostTier1 = 9,
    GuildBoostTier2 = 10,
    GuildBoostTier3 = 11,
    ChannelFollowAdd = 12,
    GuildDiscoveryDisqualified = 14,
    GuildDiscoveryRequalified = 15,
    GuildDiscoveryGracePeriodInitialWarning = 16,
    GuildDiscoveryGracePeriodFinalWarning = 17,
    ThreadCreated = 18,
    Reply = 19,
    ChatInputCommand = 20,
    ThreadStarterMessage = 21,
    GuildInviteReminder = 22,
    ContextMenuCommand = 23,
    AutoModerationAction = 24,
    RoleSubscriptionPurchase = 25,
    InteractionPremiumUpsell = 26,
    StageStart = 27,
    StageEnd = 28,
    StageSpeaker = 29,
    StageTopic = 31,
    GuildApplicationPremiumSubscription = 32,
    GuildIncidentAlertModeEnabled = 36,
    GuildIncidentAlertModeDisabled = 37,
    GuildIncidentReportRaid = 38,
    GuildIncidentReportFalseAlarm = 39,
    PurchaseNotification = 44,
    PollResult = 46,
    /// Observed live as the first message of new DMs and group DMs (2026),
    /// with empty content and no embeds; undocumented. Named by number until
    /// Discord documents it, and never deleted (unknown deletability).
    Undocumented67 = 67,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Attachment {
    pub id: Snowflake,
    pub filename: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub content_type: Option<String>,
    #[serde(default)]
    pub original_content_type: Option<String>,
    pub size: u64,
    pub url: String,
    pub proxy_url: String,
    #[serde(default)]
    pub height: Option<u32>,
    #[serde(default)]
    pub width: Option<u32>,
    #[serde(default)]
    pub placeholder: Option<String>,
    #[serde(default)]
    pub placeholder_version: Option<u32>,
    #[serde(default)]
    pub ephemeral: Option<bool>,
    #[serde(default)]
    pub duration_secs: Option<f64>,
    #[serde(default)]
    pub waveform: Option<String>,
    #[serde(default)]
    pub flags: Option<AttachmentFlags>,
    #[serde(default)]
    pub content_scan_version: Option<u32>,
    #[serde(default)]
    pub clip_participants: Option<Vec<User>>,
    #[serde(default)]
    pub clip_created_at: Option<Iso8601>,
    #[serde(default)]
    pub application: Option<Value>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EmbedMedia {
    pub url: String,
    #[serde(default)]
    pub proxy_url: Option<String>,
    #[serde(default)]
    pub height: Option<u32>,
    #[serde(default)]
    pub width: Option<u32>,
    #[serde(default)]
    pub content_type: Option<String>,
    #[serde(default)]
    pub placeholder: Option<String>,
    #[serde(default)]
    pub placeholder_version: Option<u32>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub flags: Option<AttachmentFlags>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EmbedFooter {
    pub text: String,
    #[serde(default)]
    pub icon_url: Option<String>,
    #[serde(default)]
    pub proxy_icon_url: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EmbedProvider {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EmbedAuthor {
    pub name: String,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub icon_url: Option<String>,
    #[serde(default)]
    pub proxy_icon_url: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EmbedField {
    pub name: String,
    pub value: String,
    #[serde(default)]
    pub inline: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EmbedType {
    Rich,
    Image,
    Video,
    Gifv,
    Article,
    Link,
    PollResult,
    AutoModerationMessage,
    AutoModerationNotification,
    ApplicationNews,
    PostPreview,
    SafetyPolicyNotice,
    SafetySystemNotification,
    GiftV2,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Embed {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default, rename = "type")]
    pub kind: Option<EmbedType>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub timestamp: Option<Iso8601>,
    #[serde(default)]
    pub color: Option<u32>,
    #[serde(default)]
    pub footer: Option<EmbedFooter>,
    #[serde(default)]
    pub image: Option<EmbedMedia>,
    #[serde(default)]
    pub thumbnail: Option<EmbedMedia>,
    #[serde(default)]
    pub video: Option<EmbedMedia>,
    #[serde(default)]
    pub provider: Option<EmbedProvider>,
    #[serde(default)]
    pub author: Option<EmbedAuthor>,
    #[serde(default)]
    pub fields: Option<Vec<EmbedField>>,
    #[serde(default)]
    pub reference_id: Option<Snowflake>,
    #[serde(default)]
    pub content_scan_version: Option<u32>,
    #[serde(default)]
    pub flags: Option<EmbedFlags>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReactionCountDetails {
    pub burst: u32,
    pub normal: u32,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reaction {
    pub count: u32,
    pub count_details: ReactionCountDetails,
    pub me: bool,
    pub me_burst: bool,
    pub emoji: Emoji,
    pub burst_colors: Vec<String>,
    #[serde(default)]
    pub burst_count: Option<u32>,
    #[serde(default)]
    pub burst_me: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MessageReference {
    #[serde(default, rename = "type")]
    pub kind: Option<u8>,
    #[serde(default)]
    pub message_id: Option<Snowflake>,
    #[serde(default)]
    pub channel_id: Option<Snowflake>,
    #[serde(default)]
    pub guild_id: Option<Snowflake>,
    #[serde(default)]
    pub fail_if_not_exists: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MessageActivity {
    #[serde(rename = "type")]
    pub kind: u8,
    #[serde(default)]
    pub party_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MessageCall {
    pub participants: Vec<Snowflake>,
    #[serde(default)]
    pub ended_timestamp: Option<Iso8601>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChannelMention {
    pub id: Snowflake,
    pub guild_id: Snowflake,
    #[serde(rename = "type")]
    pub kind: ChannelType,
    pub name: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoleSubscriptionData {
    pub role_subscription_listing_id: Snowflake,
    pub tier_name: String,
    pub total_months_subscribed: u32,
    pub is_renewal: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PollMedia {
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub emoji: Option<Emoji>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PollAnswer {
    pub answer_id: u32,
    pub poll_media: PollMedia,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PollAnswerCount {
    pub id: u32,
    pub count: u32,
    pub me_voted: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PollResults {
    pub is_finalized: bool,
    pub answer_counts: Vec<PollAnswerCount>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Poll {
    pub question: PollMedia,
    pub answers: Vec<PollAnswer>,
    pub expiry: Option<Iso8601>,
    pub allow_multiselect: bool,
    pub layout_type: u8,
    #[serde(default)]
    pub results: Option<PollResults>,
}

/// Snapshot of a forwarded message (subset of message fields).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MessageSnapshotInner {
    #[serde(rename = "type")]
    pub kind: MessageType,
    pub content: String,
    pub embeds: Vec<Embed>,
    pub attachments: Vec<Attachment>,
    pub timestamp: Iso8601,
    pub edited_timestamp: Option<Iso8601>,
    pub flags: MessageFlags,
    pub mentions: Vec<User>,
    pub mention_roles: Vec<Snowflake>,
    #[serde(default)]
    pub stickers: Option<Vec<Sticker>>,
    #[serde(default)]
    pub sticker_items: Option<Vec<StickerItem>>,
    #[serde(default)]
    pub components: Option<Vec<Value>>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MessageSnapshot {
    pub message: MessageSnapshotInner,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InteractionMetadata {
    pub id: Snowflake,
    #[serde(rename = "type")]
    pub kind: u8,
    pub user: User,
    pub authorizing_integration_owners: Value,
    #[serde(default)]
    pub original_response_message_id: Option<Snowflake>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub command_type: Option<u8>,
    #[serde(default)]
    pub ephemerality_reason: Option<u8>,
    #[serde(default)]
    pub target_user: Option<User>,
    #[serde(default)]
    pub target_message_id: Option<Snowflake>,
    #[serde(default)]
    pub interacted_message_id: Option<Snowflake>,
    #[serde(default)]
    pub triggering_interaction_metadata: Option<Box<InteractionMetadata>>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MessageInteraction {
    pub id: Snowflake,
    #[serde(rename = "type")]
    pub kind: u8,
    pub name: String,
    pub user: User,
    #[serde(default)]
    pub member: Option<GuildMember>,
}

/// A message (`GET /channels/{id}/messages`).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Message {
    pub id: Snowflake,
    pub channel_id: Snowflake,
    #[serde(rename = "type")]
    pub kind: MessageType,
    pub author: User,
    pub content: String,
    pub timestamp: Iso8601,
    pub edited_timestamp: Option<Iso8601>,
    pub tts: bool,
    pub mention_everyone: bool,
    pub mentions: Vec<User>,
    pub mention_roles: Vec<Snowflake>,
    #[serde(default)]
    pub mention_channels: Option<Vec<ChannelMention>>,
    pub attachments: Vec<Attachment>,
    pub embeds: Vec<Embed>,
    #[serde(default)]
    pub reactions: Option<Vec<Reaction>>,
    #[serde(default)]
    pub nonce: Option<Value>,
    pub pinned: bool,
    #[serde(default)]
    pub webhook_id: Option<Snowflake>,
    #[serde(default)]
    pub activity: Option<MessageActivity>,
    #[serde(default)]
    pub application: Option<Value>,
    #[serde(default)]
    pub application_id: Option<Snowflake>,
    pub flags: MessageFlags,
    #[serde(default)]
    pub message_reference: Option<MessageReference>,
    #[serde(default)]
    pub message_snapshots: Option<Vec<MessageSnapshot>>,
    #[serde(default)]
    pub referenced_message: Option<Option<Box<Message>>>,
    #[serde(default)]
    pub interaction_metadata: Option<InteractionMetadata>,
    #[serde(default)]
    pub interaction: Option<MessageInteraction>,
    #[serde(default)]
    pub thread: Option<Channel>,
    /// Components are a large, fast-moving tree; captured verbatim, typed later.
    pub components: Vec<Value>,
    #[serde(default)]
    pub sticker_items: Option<Vec<StickerItem>>,
    #[serde(default)]
    pub stickers: Option<Vec<Sticker>>,
    #[serde(default)]
    pub position: Option<u32>,
    #[serde(default)]
    pub role_subscription_data: Option<RoleSubscriptionData>,
    #[serde(default)]
    pub resolved: Option<Value>,
    #[serde(default)]
    pub poll: Option<Poll>,
    #[serde(default)]
    pub call: Option<MessageCall>,
    #[serde(default)]
    pub guild_id: Option<Snowflake>,
    #[serde(default)]
    pub member: Option<GuildMember>,
    /// Present on search results.
    #[serde(default)]
    pub hit: Option<bool>,
    #[serde(default)]
    pub soundboard_sounds: Option<Vec<Value>>,
    #[serde(default)]
    pub potions: Option<Vec<Value>>,
    #[serde(default)]
    pub shared_client_theme: Option<Value>,
}

/// `GET /users/{id}/profile`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UserProfile {
    pub user: User,
    #[serde(default)]
    pub user_profile: Option<Value>,
    #[serde(default)]
    pub connected_accounts: Option<Vec<Value>>,
    #[serde(default)]
    pub premium_since: Option<Iso8601>,
    #[serde(default)]
    pub premium_type: Option<u8>,
    #[serde(default)]
    pub premium_guild_since: Option<Iso8601>,
    #[serde(default)]
    pub profile_themes_experiment_bucket: Option<i32>,
    #[serde(default)]
    pub mutual_friends: Option<Vec<User>>,
    #[serde(default)]
    pub mutual_friends_count: Option<u32>,
    #[serde(default)]
    pub mutual_guilds: Option<Vec<Value>>,
    #[serde(default)]
    pub badges: Option<Vec<Value>>,
    #[serde(default)]
    pub guild_badges: Option<Vec<Value>>,
    #[serde(default)]
    pub legacy_username: Option<String>,
    #[serde(default)]
    pub application: Option<Value>,
    #[serde(default)]
    pub widgets: Option<Vec<Value>>,
    #[serde(default)]
    pub guild_member: Option<GuildMember>,
    #[serde(default)]
    pub guild_member_profile: Option<Value>,
    /// Observed `true` on profiles of users whose profile is limited to you.
    #[serde(default)]
    pub private: Option<bool>,
    /// Wishlist id → visibility settings.
    #[serde(default)]
    pub wishlist_settings: Option<std::collections::BTreeMap<Snowflake, WishlistSetting>>,
}

/// One entry of `wishlist_settings`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WishlistSetting {
    /// Observed `1`.
    pub visibility: u8,
    pub updated_at: Iso8601,
}

/// Assembled poll voter list (ostrakon-authored wrapper; see FORMAT.md §5.1).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PollVoters {
    pub answer_id: u32,
    pub complete: bool,
    pub users: Vec<User>,
}

/// Assembled reactor list (ostrakon-authored wrapper; see FORMAT.md §5.1).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReactionUsers {
    pub emoji: Emoji,
    pub burst: bool,
    /// False when a page after the first failed (FORMAT.md §5.1).
    #[serde(default)]
    pub complete: Option<bool>,
    pub users: Vec<User>,
}

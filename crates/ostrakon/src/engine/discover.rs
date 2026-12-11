//! Discover the account: identity, DMs, friends, guilds, channels.

use ostrakon_discord::Snowflake;
use ostrakon_discord::capture::Capturer;
use ostrakon_discord::client::Client;
use ostrakon_discord::model::permissions;
use ostrakon_discord::model::view::ChannelView;
use ostrakon_discord::model::view::GuildView;
use ostrakon_discord::model::view::channel_type;

use super::Reporter;
use super::Workspace;

/// Discovery summary.
#[derive(Debug, Default)]
pub struct DiscoverReport {
    /// Private channels.
    pub private_channels: usize,
    /// Relationships.
    pub relationships: usize,
    /// Guilds.
    pub guilds: usize,
    /// Guild channels.
    pub guild_channels: usize,
}

/// Options.
#[derive(Debug, Clone, Default)]
pub struct DiscoverOptions {
    /// Also list servers (outside the supported scope; off by default).
    pub servers: bool,
    /// Also list guild channels (one or two requests per guild).
    pub guild_channels: bool,
    /// Only these guilds (empty = all).
    pub only_guilds: Vec<Snowflake>,
}

/// Run discovery.
pub fn discover(
    ws: &Workspace,
    client: &Client,
    opts: &DiscoverOptions,
    rep: &dyn Reporter,
) -> anyhow::Result<DiscoverReport> {
    let cap = super::capturer(ws, client, ws.repo.blobs())?;
    let mut sink = ws.sink()?;
    let mut out = DiscoverReport::default();
    let me = cap.me(&mut sink)?;
    if let Some(existing) = ws.me()?
        && existing != me.id
    {
        anyhow::bail!(
            "this archive belongs to account {existing}, but the token is for {}; use a separate archive per account",
            me.id
        );
    }
    ws.index.set_meta("account_id", &me.id.to_string())?;
    rep.log(format!("Logged in as {} ({})", me.display(), me.id));
    cap.user_assets(&me, &mut sink)?;

    out.private_channels = cap.private_channels(&mut sink)?.len();
    rep.log(format!("{} DM / group DM channels", out.private_channels));
    out.relationships = cap.relationships(&mut sink)?.len();
    rep.log(format!("{} relationships", out.relationships));
    sink.checkpoint()?;

    if !opts.servers {
        return Ok(out);
    }
    let guilds = cap.guilds(&mut sink)?;
    out.guilds = guilds.len();
    rep.log(format!("{} servers", out.guilds));
    sink.checkpoint()?;
    if opts.guild_channels {
        let total = guilds.len() as u64;
        for (i, g) in guilds.iter().enumerate() {
            if !opts.only_guilds.is_empty() && !opts.only_guilds.contains(&g.id) {
                continue;
            }
            rep.progress(&format!("server {}", g.name), i as u64 + 1, Some(total));
            // Own roles (for permission checks) are fetched lazily by
            // `fetch`, the first time a server's channels are fetched: the
            // member route is limited to roughly one request per minute.
            match cap.guild_channels(g.id, &mut sink) {
                Ok(c) => out.guild_channels += c.len(),
                Err(e) if !e.is_fatal() => {
                    rep.log(format!("  {}: channels unavailable: {e}", g.name))
                },
                Err(e) => return Err(e.into()),
            }
            sink.checkpoint()?;
        }
    }
    Ok(out)
}

/// Make sure the account's own member record (roles) for `guild` is known,
/// fetching it if not. Non-fatal failures leave permissions unknown.
pub fn ensure_my_member(
    ws: &Workspace,
    cap: &Capturer<'_>,
    guild: Snowflake,
    rep: &dyn Reporter,
) -> anyhow::Result<()> {
    let Some(me) = ws.me()? else { return Ok(()) };
    if ws.index.member_roles(guild, me)?.is_some() {
        return Ok(());
    }
    let mut sink = ws.sink()?;
    match cap.my_member(guild, me, &mut sink) {
        Ok(_) => {},
        Err(e) if !e.is_fatal() => {
            rep.log(format!("  own roles in server {guild} unavailable: {e}"))
        },
        Err(e) => return Err(e.into()),
    }
    sink.checkpoint()?;
    Ok(())
}

/// Computed permissions of the account in a guild channel (`None` = unknown,
/// e.g. membership not fetched). Threads use their parent's overwrites.
pub fn channel_perms(ws: &Workspace, channel: &ChannelView) -> anyhow::Result<Option<u64>> {
    let (Some(guild_id), Some(me)) = (channel.guild_id, ws.me()?) else {
        return Ok(None);
    };
    let Some(genv) = ws
        .index
        .latest("discord.guild", &format!("discord:guild:{guild_id}"))?
    else {
        return Ok(None);
    };
    let guild: GuildView = genv.data_as()?;
    if guild.roles.is_empty() {
        return Ok(None);
    }
    let Some(roles) = ws.index.member_roles(guild_id, me)? else {
        return Ok(None);
    };
    let base = permissions::base_permissions(&guild, me, &roles);
    let target = if channel_type::is_thread(channel.kind) {
        match channel
            .parent_id
            .map(|p| ws.index.channel_view(p))
            .transpose()?
            .flatten()
        {
            Some(parent) => parent,
            None => return Ok(Some(base)),
        }
    } else {
        channel.clone()
    };
    Ok(Some(permissions::channel_permissions(
        base, guild_id, &target, me, &roles,
    )))
}

/// True unless permissions show the channel's history cannot be read.
pub fn can_read(ws: &Workspace, channel: &ChannelView) -> anyhow::Result<bool> {
    let need = permissions::VIEW_CHANNEL | permissions::READ_MESSAGE_HISTORY;
    Ok(channel_perms(ws, channel)?.is_none_or(|p| p & need == need))
}

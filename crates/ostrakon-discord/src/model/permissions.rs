//! Discord permission computation (base role permissions + channel overwrites).

use super::view::ChannelView;
use super::view::GuildView;
use crate::Snowflake;

/// ADMINISTRATOR.
pub const ADMINISTRATOR: u64 = 1 << 3;
/// VIEW_CHANNEL.
pub const VIEW_CHANNEL: u64 = 1 << 10;
/// MANAGE_MESSAGES.
pub const MANAGE_MESSAGES: u64 = 1 << 13;
/// READ_MESSAGE_HISTORY.
pub const READ_MESSAGE_HISTORY: u64 = 1 << 16;
/// All bits.
pub const ALL: u64 = u64::MAX;

/// Base permissions of `user_id` holding `member_roles` in `guild`.
pub fn base_permissions(guild: &GuildView, user_id: Snowflake, member_roles: &[Snowflake]) -> u64 {
    if guild.owner_id == Some(user_id) {
        return ALL;
    }
    let mut perms = guild
        .roles
        .iter()
        .find(|r| r.id == guild.id)
        .map_or(0, |r| r.permissions);
    for role in &guild.roles {
        if member_roles.contains(&role.id) {
            perms |= role.permissions;
        }
    }
    if perms & ADMINISTRATOR != 0 {
        ALL
    } else {
        perms
    }
}

/// Apply `channel`'s overwrites to `base` (Discord's documented algorithm).
/// For threads pass the parent channel.
pub fn channel_permissions(
    base: u64,
    guild_id: Snowflake,
    channel: &ChannelView,
    user_id: Snowflake,
    member_roles: &[Snowflake],
) -> u64 {
    if base & ADMINISTRATOR != 0 || base == ALL {
        return ALL;
    }
    let mut perms = base;
    let ows = &channel.permission_overwrites;
    if let Some(ev) = ows.iter().find(|o| o.id == guild_id) {
        perms &= !ev.deny;
        perms |= ev.allow;
    }
    let (mut allow, mut deny) = (0, 0);
    for o in ows
        .iter()
        .filter(|o| o.kind == 0 && member_roles.contains(&o.id))
    {
        allow |= o.allow;
        deny |= o.deny;
    }
    perms &= !deny;
    perms |= allow;
    if let Some(m) = ows.iter().find(|o| o.kind == 1 && o.id == user_id) {
        perms &= !m.deny;
        perms |= m.allow;
    }
    perms
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::view::OverwriteView;
    use crate::model::view::RoleView;

    fn guild() -> GuildView {
        GuildView {
            id: Snowflake(1),
            name: "g".into(),
            icon: None,
            owner_id: Some(Snowflake(99)),
            roles: vec![
                RoleView {
                    id: Snowflake(1),
                    name: "@everyone".into(),
                    permissions: VIEW_CHANNEL | READ_MESSAGE_HISTORY,
                },
                RoleView {
                    id: Snowflake(5),
                    name: "mod".into(),
                    permissions: MANAGE_MESSAGES,
                },
            ],
        }
    }

    fn channel(ows: Vec<OverwriteView>) -> ChannelView {
        ChannelView {
            icon: None,
            id: Snowflake(10),
            kind: 0,
            guild_id: Some(Snowflake(1)),
            name: None,
            parent_id: None,
            owner_id: None,
            last_message_id: None,
            position: None,
            recipients: vec![],
            permission_overwrites: ows,
            thread_metadata: None,
        }
    }

    #[test]
    fn roles_and_overwrites() {
        let g = guild();
        let me = Snowflake(7);
        assert_eq!(base_permissions(&g, me, &[]) & MANAGE_MESSAGES, 0);
        let base = base_permissions(&g, me, &[Snowflake(5)]);
        assert_ne!(base & MANAGE_MESSAGES, 0);
        let c = channel(vec![OverwriteView {
            id: Snowflake(5),
            kind: 0,
            allow: 0,
            deny: MANAGE_MESSAGES,
        }]);
        assert_eq!(
            channel_permissions(base, g.id, &c, me, &[Snowflake(5)]) & MANAGE_MESSAGES,
            0
        );
        let c = channel(vec![
            OverwriteView {
                id: Snowflake(5),
                kind: 0,
                allow: 0,
                deny: MANAGE_MESSAGES,
            },
            OverwriteView {
                id: me,
                kind: 1,
                allow: MANAGE_MESSAGES,
                deny: 0,
            },
        ]);
        assert_ne!(
            channel_permissions(base, g.id, &c, me, &[Snowflake(5)]) & MANAGE_MESSAGES,
            0
        );
        assert_eq!(base_permissions(&g, Snowflake(99), &[]), ALL);
    }
}

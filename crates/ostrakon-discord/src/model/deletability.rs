//! Can this account delete this message?

use serde::Deserialize;
use serde::Serialize;

use super::view::channel_type;

/// Whether a message type can be deleted at all, per the "Deletable" column of
/// Discord's message-type table. `None` = unknown type (treated as not deletable).
pub fn type_deletable(kind: u8) -> Option<bool> {
    match kind {
        0 | 6 | 7 | 8 | 9 | 10 | 11 | 12 | 18 | 19 | 20 | 22 | 23 | 24 | 25 | 26 | 27 | 28 | 29
        | 31 | 32 | 36 | 37 | 38 | 39 | 44 | 46 => Some(true),
        1 | 2 | 3 | 4 | 5 | 14 | 15 | 16 | 17 | 21 => Some(false),
        _ => None,
    }
}

/// Types that only MANAGE_MESSAGES holders may delete, even as "author".
fn requires_manage_messages(kind: u8) -> bool {
    matches!(kind, 24 | 36 | 37 | 38 | 39)
}

/// Outcome of the deletability check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Deletability {
    /// Authored by this account and of a deletable type.
    OwnDeletable,
    /// Someone else's message in a guild channel where this account has MANAGE_MESSAGES.
    OthersViaManageMessages,
    /// System message type that cannot be deleted.
    NotDeletableSystemType,
    /// Unknown message type: refuse until modelled.
    NotDeletableUnknownType,
    /// Someone else's message in a DM or group DM (owners cannot delete others' messages).
    NotDeletableOthersInDm,
    /// Someone else's message and no MANAGE_MESSAGES here.
    NotDeletableNoPermission,
}

impl Deletability {
    /// True if a DELETE may be attempted.
    pub fn allowed(self, allow_moderation: bool) -> bool {
        match self {
            Self::OwnDeletable => true,
            Self::OthersViaManageMessages => allow_moderation,
            _ => false,
        }
    }

    /// Short label for UIs.
    pub fn label(self) -> &'static str {
        match self {
            Self::OwnDeletable => "own",
            Self::OthersViaManageMessages => "mod",
            Self::NotDeletableSystemType => "system",
            Self::NotDeletableUnknownType => "unknown-type",
            Self::NotDeletableOthersInDm => "others-dm",
            Self::NotDeletableNoPermission => "no-perm",
        }
    }
}

/// Decide deletability.
///
/// * `channel_kind` — channel type number of the message's channel.
/// * `has_manage_messages` — computed permission in that channel (guilds only).
pub fn deletability(
    me: u64,
    author: u64,
    message_kind: u8,
    channel_kind: u8,
    has_manage_messages: bool,
) -> Deletability {
    match type_deletable(message_kind) {
        None => return Deletability::NotDeletableUnknownType,
        Some(false) => return Deletability::NotDeletableSystemType,
        Some(true) => {},
    }
    let in_dm = matches!(channel_kind, channel_type::DM | channel_type::GROUP_DM);
    if author == me && !requires_manage_messages(message_kind) {
        return Deletability::OwnDeletable;
    }
    if in_dm {
        return Deletability::NotDeletableOthersInDm;
    }
    if has_manage_messages {
        Deletability::OthersViaManageMessages
    } else {
        Deletability::NotDeletableNoPermission
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules() {
        assert_eq!(deletability(1, 1, 0, 1, false), Deletability::OwnDeletable);
        assert_eq!(
            deletability(1, 2, 0, 1, false),
            Deletability::NotDeletableOthersInDm
        );
        assert_eq!(
            deletability(1, 2, 0, 3, true),
            Deletability::NotDeletableOthersInDm
        );
        assert_eq!(
            deletability(1, 1, 3, 1, false),
            Deletability::NotDeletableSystemType
        );
        assert_eq!(
            deletability(1, 1, 200, 1, false),
            Deletability::NotDeletableUnknownType
        );
        // Undocumented 67 (first message of a DM): parsed, but never deleted.
        assert_eq!(
            deletability(1, 1, 67, 1, false),
            Deletability::NotDeletableUnknownType
        );
        assert_eq!(
            deletability(1, 2, 19, 0, true),
            Deletability::OthersViaManageMessages
        );
        assert_eq!(
            deletability(1, 2, 19, 0, false),
            Deletability::NotDeletableNoPermission
        );
        assert!(!Deletability::OthersViaManageMessages.allowed(false));
        assert!(Deletability::OthersViaManageMessages.allowed(true));
    }
}

//! Gap detection: validate a record's data against the strict model.

use serde::Serialize;
use serde::de::DeserializeOwned;

use super::strict;

/// A place where captured data is not (yet) explicitly modelled.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Gap {
    /// Record type.
    pub record_type: String,
    /// JSON path of the failure (e.g. `attachments[0].flags`).
    pub path: String,
    /// Parser message.
    pub message: String,
}

/// Drop serde_json's " at line L column C" so equal gaps group together.
fn strip_position(m: &str) -> String {
    match m.rfind(" at line ") {
        Some(i) if m[i..].contains(" column ") => m[..i].to_owned(),
        _ => m.to_owned(),
    }
}

fn check<T: DeserializeOwned>(record_type: &str, json: &str) -> Option<Gap> {
    let de = &mut serde_json::Deserializer::from_str(json);
    match serde_path_to_error::deserialize::<_, T>(de) {
        Ok(_) => None,
        Err(e) => Some(Gap {
            record_type: record_type.to_owned(),
            path: e.path().to_string(),
            message: strip_position(&e.inner().to_string()),
        }),
    }
}

/// Validate `json` as `record_type`. Returns `None` if fully modelled, or if
/// the record type has no strict model (tool-authored records).
pub fn validate(record_type: &str, json: &str) -> Option<Gap> {
    match record_type {
        "discord.user" => check::<strict::User>(record_type, json),
        "discord.user_profile" => check::<strict::UserProfile>(record_type, json),
        "discord.relationship" => check::<strict::Relationship>(record_type, json),
        "discord.guild" => check::<strict::Guild>(record_type, json),
        "discord.member" => check::<strict::GuildMember>(record_type, json),
        "discord.channel" => check::<strict::Channel>(record_type, json),
        "discord.message" => check::<strict::Message>(record_type, json),
        "discord.reaction_users" => check::<strict::ReactionUsers>(record_type, json),
        "discord.poll_voters" => check::<strict::PollVoters>(record_type, json),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MSG: &str = r#"{"id":"1","channel_id":"2","type":0,"author":{"id":"3","username":"a","discriminator":"0","global_name":null,"avatar":null,"public_flags":0},"content":"hi","timestamp":"2024-01-01T00:00:00+00:00","edited_timestamp":null,"tts":false,"mention_everyone":false,"mentions":[],"mention_roles":[],"attachments":[],"embeds":[],"pinned":false,"flags":0,"components":[]}"#;

    #[test]
    fn known_message_has_no_gap() {
        assert_eq!(validate("discord.message", MSG), None);
    }

    #[test]
    fn unknown_field_and_enum_are_gaps_with_paths() {
        let extra = MSG.replace(r#""tts":false"#, r#""tts":false,"brand_new":1"#);
        let g = validate("discord.message", &extra);
        assert!(
            g.as_ref().is_some_and(|g| g.message.contains("brand_new")),
            "{g:?}"
        );
        let bad_type = MSG.replace(r#""type":0"#, r#""type":250"#);
        let g = validate("discord.message", &bad_type);
        assert!(g.as_ref().is_some_and(|g| g.path == "type"), "{g:?}");
        let bad_flag = MSG.replace(
            r#""public_flags":0"#,
            r#""public_flags":4611686018427387904"#,
        );
        let g = validate("discord.message", &bad_flag);
        assert!(
            g.as_ref().is_some_and(|g| g.path == "author.public_flags"),
            "{g:?}"
        );
    }
}

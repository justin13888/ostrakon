//! Seed a small, fixed set of clearly marked test messages into one DM, for
//! validating archive → check-live → delete against real Discord.
//!
//! Deliberately limited: DM / group DM channels only, exactly five messages
//! (plain, edited, image, file, reply), one edit and one reaction. Every
//! message contains [`MARKER`] so deletion can be scoped to them.

use ostrakon_discord::Snowflake;
use ostrakon_discord::client::Class;
use ostrakon_discord::client::Client;
use ostrakon_discord::client::Method;
use ostrakon_discord::client::Upload;
use ostrakon_discord::model::view::ChannelView;
use ostrakon_discord::model::view::MessageView;
use ostrakon_discord::model::view::UserView;
use ostrakon_discord::model::view::channel_type;
use serde_json::json;

use super::Reporter;

/// Text every seeded message contains.
pub const MARKER: &str = "ostrakon test";

const NOTE: &str = "testing my archive tool before leaving Discord, please ignore";

/// Ids of the seeded messages.
#[derive(Debug, Default)]
pub struct SeedReport {
    /// Messages posted, in order.
    pub messages: Vec<Snowflake>,
}

fn post(
    client: &Client,
    channel: Snowflake,
    body: &serde_json::Value,
) -> anyhow::Result<MessageView> {
    let r = client.api(
        Method::POST,
        &format!("/channels/{channel}/messages"),
        "/channels/{channel_id}/messages",
        Class::Write,
        Some(body),
    )?;
    Ok(serde_json::from_slice(&r.body)?)
}

/// Post the test set into `channel` (must be a DM or group DM).
pub fn seed(client: &Client, channel: Snowflake, rep: &dyn Reporter) -> anyhow::Result<SeedReport> {
    let me: UserView = client.get_json("/users/@me", "/users/@me", Class::Read)?;
    let ch: ChannelView = client.get_json(
        &format!("/channels/{channel}"),
        "/channels/{channel_id}",
        Class::Read,
    )?;
    if !matches!(ch.kind, channel_type::DM | channel_type::GROUP_DM) {
        anyhow::bail!("refusing: test messages are only posted into DMs or group DMs");
    }
    let recent: Vec<MessageView> = client.get_json(
        &format!("/channels/{channel}/messages?limit=50"),
        "/channels/{channel_id}/messages",
        Class::Read,
    )?;
    let reply_to = recent.iter().find(|m| m.author.id != me.id).map(|m| m.id);
    let mut out = SeedReport::default();

    let m1 = post(
        client,
        channel,
        &json!({"content": format!("{MARKER} 1: {NOTE}")}),
    )?;
    client.api(
        Method::PUT,
        &format!(
            "/channels/{channel}/messages/{}/reactions/%F0%9F%91%8D/@me",
            m1.id
        ),
        "/channels/{channel_id}/messages/{message_id}/reactions/{emoji}/@me",
        Class::Write,
        None,
    )?;
    out.messages.push(m1.id);
    rep.log(format!("posted {} (text + 👍)", m1.id));

    let m2 = post(client, channel, &json!({"content": format!("{MARKER} 2")}))?;
    client.api(
        Method::PATCH,
        &format!("/channels/{channel}/messages/{}", m2.id),
        "/channels/{channel_id}/messages/{message_id}",
        Class::Write,
        Some(&json!({"content": format!("{MARKER} 2 (edited)")})),
    )?;
    out.messages.push(m2.id);
    rep.log(format!("posted {} (then edited)", m2.id));

    for (n, upload) in [
        (
            3,
            Upload {
                filename: "ostrakon-test.png".into(),
                content_type: "image/png".into(),
                bytes: include_bytes!("../../assets/live-test.png").to_vec(),
            },
        ),
        (
            4,
            Upload {
                filename: "ostrakon-test.txt".into(),
                content_type: "text/plain".into(),
                bytes: format!("{MARKER} attachment\n").into_bytes(),
            },
        ),
    ] {
        let r = client.api_multipart(
            &format!("/channels/{channel}/messages"),
            "/channels/{channel_id}/messages",
            &json!({"content": format!("{MARKER} {n}"), "attachments": [{"id": 0, "filename": upload.filename}]}),
            std::slice::from_ref(&upload),
        )?;
        let m: MessageView = serde_json::from_slice(&r.body)?;
        out.messages.push(m.id);
        rep.log(format!("posted {} (with {})", m.id, upload.filename));
    }

    let mut body = json!({"content": format!("{MARKER} 5 (reply)"), "allowed_mentions": {"parse": [], "replied_user": false}});
    if let Some(r) = reply_to {
        body["message_reference"] = json!({"message_id": r.to_string(), "channel_id": channel.to_string(), "fail_if_not_exists": false});
    }
    let m5 = post(client, channel, &body)?;
    out.messages.push(m5.id);
    rep.log(format!("posted {} (reply)", m5.id));
    Ok(out)
}

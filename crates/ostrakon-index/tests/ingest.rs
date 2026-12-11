//! Index ingestion semantics.

use jiff::Timestamp;
use ostrakon_discord::Snowflake;
use ostrakon_discord::profile::DiscordNormalizer;
use ostrakon_format::envelope::Envelope;
use ostrakon_index::Index;
use ostrakon_index::Mark;
use ostrakon_index::MessageFilter;
use serde_json::json;

type R = Result<(), Box<dyn std::error::Error>>;

fn msg(content: &str, url_sig: &str, at: i64) -> Result<Envelope, Box<dyn std::error::Error>> {
    let data = json!({"id": "5", "channel_id": "1", "type": 0, "content": content, "timestamp": "2026-01-01T00:00:00+00:00",
        "edited_timestamp": null, "author": {"id": "9", "username": "u", "discriminator": "0", "global_name": null, "avatar": null},
        "tts": false, "mention_everyone": false, "mentions": [], "mention_roles": [], "embeds": [], "pinned": false, "flags": 0, "components": [],
        "attachments": [{"id": "6", "filename": "a.png", "size": 1, "url": format!("https://cdn.discordapp.com/attachments/1/6/a.png?{url_sig}"),
                          "proxy_url": format!("https://media.discordapp.net/attachments/1/6/a.png?{url_sig}")}]});
    Ok(Envelope::from_value(
        &DiscordNormalizer,
        "discord.message",
        "discord:message:1:5",
        Timestamp::from_second(at)?,
        json!({}),
        &data,
    )?)
}

#[test]
fn dedup_revisions_sealing_and_marks() -> R {
    let ix = Index::in_memory()?;
    let a = ix.ingest(&msg("hi", "ex=1&is=2&hm=3", 10)?, false, None)?;
    assert!(a.new);
    // Same content, different CDN signature: same identity.
    let b = ix.ingest(&msg("hi", "ex=9&is=8&hm=7", 20)?, false, None)?;
    assert!(!b.new);
    let m = ix.message(Snowflake(5))?.ok_or("missing")?;
    assert_eq!((m.revisions, m.sealed_any, m.pending), (1, false, true));
    // The same record arriving from a bundle seals it.
    ix.ingest(&msg("hi", "ex=1&is=2&hm=3", 10)?, true, Some("B1"))?;
    let m = ix.message(Snowflake(5))?.ok_or("missing")?;
    assert_eq!((m.sealed_any, m.pending), (true, false));
    // An edit is a new revision; an older observation arriving later does not win.
    ix.ingest(&msg("hi edited", "ex=1", 30)?, false, None)?;
    ix.ingest(&msg("ancient", "ex=1", 1)?, false, None)?;
    let m = ix.message(Snowflake(5))?.ok_or("missing")?;
    assert_eq!(
        (m.revisions, m.content.as_str(), m.pending),
        (3, "hi edited", true)
    );
    // FTS, marks, media keys (signature-free).
    let f = MessageFilter {
        text: Some("edited".into()),
        ..Default::default()
    };
    assert_eq!(ix.count_messages(None, &f)?, 1);
    ix.set_mark(&[Snowflake(5)], Mark::Archive, true)?;
    assert_eq!(ix.marked(Mark::Archive)?, vec![Snowflake(5)]);
    let keys = ix.message_blob_keys(Snowflake(5))?;
    assert!(
        keys.contains(&"https://cdn.discordapp.com/attachments/1/6/a.png".to_owned()),
        "{keys:?}"
    );
    Ok(())
}

fn rec(
    ty: &str,
    data: serde_json::Value,
    at: i64,
    rep: &str,
) -> Result<Envelope, Box<dyn std::error::Error>> {
    Ok(Envelope::from_value(
        &DiscordNormalizer,
        ty,
        "discord:guild:1",
        Timestamp::from_second(at)?,
        json!({"representation": rep}),
        &data,
    )?)
}

#[test]
fn value_that_changes_back_is_a_new_observation() -> R {
    let ix = Index::in_memory()?;
    let g = |name: &str, at| {
        rec(
            "discord.guild",
            json!({"id": "1", "name": name}),
            at,
            "full",
        )
    };
    assert!(ix.ingest(&g("A", 1)?, false, None)?.new);
    assert!(ix.ingest(&g("B", 2)?, false, None)?.new);
    // Back to A: must be recorded, and be the current view.
    assert!(ix.ingest(&g("A", 3)?, false, None)?.new);
    let name: String = ix
        .conn()
        .query_row("SELECT name FROM guilds WHERE id = 1", [], |r| r.get(0))?;
    assert_eq!(name, "A");
    // Unchanged again: no new record.
    assert!(!ix.ingest(&g("A", 4)?, false, None)?.new);
    Ok(())
}

#[test]
fn partial_and_full_alternating_is_idempotent_and_full_wins() -> R {
    let ix = Index::in_memory()?;
    for round in 0..3 {
        let at = round * 10;
        let p = ix.ingest(
            &rec(
                "discord.guild",
                json!({"id": "1", "name": "list"}),
                at,
                "partial",
            )?,
            false,
            None,
        )?;
        let f = ix.ingest(
            &rec(
                "discord.guild",
                json!({"id": "1", "name": "full", "roles": []}),
                at + 1,
                "full",
            )?,
            false,
            None,
        )?;
        assert_eq!((p.new, f.new), (round == 0, round == 0), "round {round}");
    }
    // A newer partial does not displace the full object as the current view.
    ix.ingest(
        &rec(
            "discord.guild",
            json!({"id": "1", "name": "renamed"}),
            100,
            "partial",
        )?,
        false,
        None,
    )?;
    let name: String = ix
        .conn()
        .query_row("SELECT name FROM guilds WHERE id = 1", [], |r| r.get(0))?;
    assert_eq!(name, "full");
    Ok(())
}

#[test]
fn identical_events_are_all_kept() -> R {
    let ix = Index::in_memory()?;
    let intent = |at| -> Result<Envelope, Box<dyn std::error::Error>> {
        Ok(Envelope::from_value(
            &DiscordNormalizer,
            "action.delete",
            "discord:message:1:5",
            Timestamp::from_second(at)?,
            json!({}),
            &json!({"phase": "intent", "ok": false}),
        )?)
    };
    assert!(ix.ingest(&intent(1)?, false, None)?.new);
    assert!(ix.ingest(&intent(2)?, false, None)?.new);
    // ...but re-ingesting the same observation (same time) is not a new event.
    assert!(!ix.ingest(&intent(2)?, true, Some("B"))?.new);
    Ok(())
}

/// Dedup is per observing account: account B seeing exactly what A saw is
/// still B's observation and must be recorded.
#[test]
fn same_data_from_another_account_is_recorded() -> R {
    let ix = Index::in_memory()?;
    let data = json!({"id": "1", "name": "same"});
    let by = |account: &str, at| -> Result<Envelope, Box<dyn std::error::Error>> {
        Ok(Envelope::from_value(
            &DiscordNormalizer,
            "discord.guild",
            "discord:guild:1",
            Timestamp::from_second(at)?,
            json!({"representation": "full", "account": account}),
            &data,
        )?)
    };
    assert!(ix.ingest(&by("100", 1)?, false, None)?.new);
    assert!(!ix.ingest(&by("100", 2)?, false, None)?.new);
    assert!(ix.ingest(&by("200", 3)?, false, None)?.new);
    assert!(!ix.ingest(&by("200", 4)?, false, None)?.new);
    Ok(())
}

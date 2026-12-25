//! `compare` finds every seeded omission, names it, and explains a
//! difference only when the data proves the explanation. It never writes.

use std::path::Path;
use std::path::PathBuf;

use ostrakon::engine;
use ostrakon::engine::Workspace;
use ostrakon::engine::compare::Comparison;
use ostrakon::engine::compare::What;
use ostrakon::engine::compare::Why;
use ostrakon::engine::compare::compare_archives;
use ostrakon::engine::compare::compare_package;
use ostrakon_discord::Snowflake;
use ostrakon_discord::capture::Sink;
use ostrakon_discord::client::Client;
use ostrakon_discord::client::ClientConfig;
use ostrakon_discord::client::Pacing;
use ostrakon_discord::client::Token;
use ostrakon_discord::profile::DiscordNormalizer;
use ostrakon_format::envelope::Envelope;
use ostrakon_index::Mark;
use serde_json::Value;
use serde_json::json;

type E = Box<dyn std::error::Error>;
type R = Result<(), E>;

mod common;
use common::*;

/// Discord-sized ids, so their timestamps are real.
const BASE: u64 = 1_000_000_000_000_000_000;

/// Capture the fake into a sealed archive at `root`.
fn capture(root: &Path, server: &wiremock::MockServer) -> R {
    let mut ws = Workspace::open(root)?;
    let mut cfg = ClientConfig::new(Token::new("test-token"));
    cfg.api_base = server.uri();
    cfg.pacing = Pacing::unpaced_for_tests();
    let c = Client::new(cfg)?;
    engine::discover::discover(&ws, &c, &Default::default(), &Quiet)?;
    let opts = engine::fetch::FetchOptions {
        reactions: true,
        ..Default::default()
    };
    engine::fetch::fetch_channels(&ws, &c, &[Snowflake(DM)], &opts, &Quiet)?;
    engine::people::fetch_people(&ws, &c, &Quiet)?;
    let ids = ws.index.message_ids(None, &Default::default())?;
    ws.index.set_mark(&ids, Mark::Archive, true)?;
    engine::commit::commit(&mut ws, "all", &Quiet)?;
    Ok(())
}

fn seeded() -> Result<Started, E> {
    let s = start()?;
    {
        let mut st = s.2.lock().map_err(|_| "lock")?;
        st.messages.clear();
        let photo = format!("{}/files/photo.png", st.base);
        for i in 1..=6u64 {
            let id = BASE + i * 1000;
            let author = if i % 2 == 0 { FRIEND } else { ME };
            let file = (i == 3).then_some(photo.as_str());
            st.messages
                .insert(id, message(id, author, &format!("text {i}"), file));
        }
        if let Some(m) = st.messages.get_mut(&(BASE + 2000)) {
            m["reactions"] = json!([{"emoji": {"id": null, "name": "👍"}, "count": 2,
                "count_details": {"burst": 0, "normal": 2}, "burst_colors": [], "me_burst": false,
                "burst_me": false, "me": true, "burst_count": 0}]);
        }
    }
    Ok(s)
}

/// Write a copy of `from` at `to`, passing every record through `edit`:
/// `None` drops it. Blobs are copied as they are.
fn copy(from: &Path, to: &Path, edit: &dyn Fn(&str, &str, &mut Value) -> bool) -> R {
    copy_raw(from, to, &|env| {
        let mut data: Value = serde_json::from_str(env.data.get())?;
        let before = data.clone();
        if !edit(&env.record_type, &env.key, &mut data) {
            return Ok(None);
        }
        if data == before {
            return Ok(Some(env));
        }
        Ok(Some(Envelope::from_value(
            &DiscordNormalizer,
            &env.record_type,
            env.key.clone(),
            env.observed_at,
            env.source.clone(),
            &data,
        )?))
    })
}

type Edit<'a> = &'a dyn Fn(Envelope) -> Result<Option<Envelope>, E>;

fn copy_raw(from: &Path, to: &Path, edit: Edit<'_>) -> R {
    let mut ws = Workspace::open(to)?;
    let src = ostrakon_format::repo::Repo::open_read_only(from)?;
    let mut sink = ws.sink()?;
    for b in src.bundles()? {
        for sha in &b.manifest.blob_refs {
            ws.repo
                .blobs()
                .put_reader(std::fs::File::open(src.blobs().path(sha))?)?;
        }
        for env in b.records() {
            if let Some(env) = edit(env?)? {
                sink.emit(env)?;
            }
        }
    }
    sink.checkpoint()?;
    drop(sink);
    let ids = ws.index.message_ids(None, &Default::default())?;
    ws.index.set_mark(&ids, Mark::Archive, true)?;
    engine::commit::commit(&mut ws, "copy", &Quiet)?;
    Ok(())
}

fn has(r: &Comparison, why: Why, what: What, needle: &str) -> bool {
    r.differences
        .iter()
        .any(|d| d.why == why && d.what == what && format!("{d}").contains(needle))
}

fn show(r: &Comparison) -> String {
    let lines: Vec<String> = r.differences.iter().map(ToString::to_string).collect();
    lines.join("\n")
}

/// Every path under `root` with its size and modification time.
fn listing(root: &Path) -> Result<Vec<(PathBuf, u64, std::time::SystemTime)>, E> {
    let mut out = Vec::new();
    let mut todo = vec![root.to_path_buf()];
    while let Some(d) = todo.pop() {
        for e in std::fs::read_dir(&d)? {
            let e = e?;
            let m = e.metadata()?;
            out.push((e.path(), m.len(), m.modified()?));
            if m.is_dir() {
                todo.push(e.path());
            }
        }
    }
    out.sort();
    Ok(out)
}

#[test]
fn every_seeded_omission_is_found() -> R {
    let (_rt, server, _state) = seeded()?;
    let dir = tempfile::tempdir()?;
    let full = dir.path().join("full");
    capture(&full, &server)?;
    let m = |i: u64| format!("{DM}/{}", BASE + i * 1000);
    let mkey = |i: u64| format!("discord:message:{DM}:{}", BASE + i * 1000);

    let same = dir.path().join("same");
    copy(&full, &same, &|_, _, _| true)?;
    let r = compare_archives(&same, &full)?;
    assert!(r.differences.is_empty(), "{}", show(&r));

    type Seed<'a> = (
        &'a str,
        What,
        String,
        Box<dyn Fn(&str, &str, &mut Value) -> bool>,
    );
    let (m1, m3, m4, m6) = (mkey(1), mkey(3), mkey(4), mkey(6));
    let (e1, e3, e2) = (mkey(1), mkey(3), mkey(2));
    let seeds: Vec<Seed<'_>> = vec![
        (
            "oldest message",
            What::Message,
            m(1),
            Box::new(move |_, k, _| k != m1),
        ),
        // Its neighbours are intact, but their places in Discord's response
        // are not adjacent: this tool lost it, Discord did not.
        (
            "middle message",
            What::Message,
            m(4),
            Box::new(move |_, k, _| k != m4),
        ),
        (
            "newest message",
            What::Message,
            m(6),
            Box::new(move |_, k, _| k != m6),
        ),
        (
            "message with a photo",
            What::Message,
            m(3),
            Box::new(move |_, k, _| k != m3),
        ),
        (
            "text",
            What::Content,
            m(1),
            Box::new(move |_, k, d| {
                if k == e1 {
                    d["content"] = json!("text");
                }
                true
            }),
        ),
        (
            "attachment",
            What::Attachment,
            m(3),
            Box::new(move |_, k, d| {
                if k == e3 {
                    d["attachments"] = json!([]);
                }
                true
            }),
        ),
        (
            "reaction on the message",
            What::Reaction,
            format!("{}/👍", m(2)),
            Box::new(move |_, k, d| {
                if k == e2 {
                    d["reactions"] = json!([]);
                }
                true
            }),
        ),
        (
            "reactor list",
            What::Reaction,
            format!("user {ME} missing"),
            Box::new(|t, _, _| t != "discord.reaction_users"),
        ),
        (
            "one reactor",
            What::Reaction,
            format!("user {FRIEND} only there"),
            Box::new(|t, _, d| {
                if t == "discord.reaction_users"
                    && let Some(u) = d["users"].as_array_mut()
                {
                    let friend = FRIEND.to_string();
                    u.retain(|u| u["id"].as_str() != Some(friend.as_str()));
                }
                true
            }),
        ),
        (
            "channel",
            What::Channel,
            DM.to_string(),
            Box::new(|t, _, _| t != "discord.channel"),
        ),
        (
            "recipient",
            What::Channel,
            format!("recipient {FRIEND} only there"),
            Box::new(|t, _, d| {
                if t == "discord.channel" {
                    d["recipients"] = json!([]);
                }
                true
            }),
        ),
        (
            "profile",
            What::Person,
            FRIEND.to_string(),
            Box::new(|t, _, _| t != "discord.user_profile"),
        ),
        (
            "relationship",
            What::Person,
            FRIEND.to_string(),
            Box::new(|t, _, _| t != "discord.relationship"),
        ),
        (
            "nickname",
            What::Person,
            "Buddy".into(),
            Box::new(|t, _, d| {
                if t == "discord.relationship" {
                    d["nickname"] = Value::Null;
                }
                true
            }),
        ),
        (
            "notes",
            What::Person,
            "met at uni".into(),
            Box::new(|t, _, _| t != "discord.notes"),
        ),
        (
            "media record",
            What::Blob,
            "photo.png".into(),
            Box::new(|t, _, _| t != "blob.fetched"),
        ),
    ];
    for (i, (name, what, needle, edit)) in seeds.iter().enumerate() {
        let to = dir.path().join(format!("seed{i}"));
        copy(&full, &to, edit)?;
        let r = compare_archives(&to, &full)?;
        assert!(
            has(&r, Why::Unexplained, *what, needle),
            "{name} not reported as unexplained:\n{}",
            show(&r)
        );
        // The other way round nothing is missing, and it is still listed.
        let back = compare_archives(&full, &to)?;
        assert!(!back.differences.is_empty(), "{name}, reversed");
    }

    // A media file lost or damaged on disk, with its record intact.
    let sha = {
        let repo = ostrakon_format::repo::Repo::open_read_only(&same)?;
        let b = repo.bundles()?.pop().ok_or("bundle")?;
        let sha = b.manifest.blob_refs.iter().next().ok_or("blob")?.clone();
        repo.blobs().path(&sha)
    };
    std::fs::write(&sha, b"short")?;
    let r = compare_archives(&same, &full)?;
    assert!(
        has(&r, Why::Unexplained, What::Input, "5 bytes"),
        "{}",
        show(&r)
    );
    std::fs::remove_file(&sha)?;
    let r = compare_archives(&same, &full)?;
    assert!(has(&r, Why::Unexplained, What::Input, "file missing"));
    Ok(())
}

#[test]
fn proven_explanations_are_given() -> R {
    let (_rt, server, state) = seeded()?;
    let dir = tempfile::tempdir()?;
    let old = dir.path().join("old");
    capture(&old, &server)?;
    // The old archive also holds a server channel with a message.
    let old2 = dir.path().join("old2");
    copy_raw(&old, &old2, &|env| Ok(Some(env)))?;
    {
        let mut ws = Workspace::open(&old2)?;
        let mut sink = ws.sink()?;
        let mut server_message = message(BASE + 9000, 6001, "in a server", None);
        server_message["channel_id"] = json!("9100");
        for (ty, key, data) in [
            (
                "discord.channel",
                "discord:channel:9100".to_owned(),
                json!({"id": "9100", "type": 0, "guild_id": "9"}),
            ),
            (
                "discord.message",
                format!("discord:message:9100:{}", BASE + 9000),
                server_message,
            ),
        ] {
            sink.emit(Envelope::from_value(
                &DiscordNormalizer,
                ty,
                key,
                jiff::Timestamp::now(),
                json!({"account": ME.to_string()}),
                &data,
            )?)?;
        }
        sink.checkpoint()?;
        drop(sink);
        ws.index
            .set_mark(&[Snowflake(BASE + 9000)], Mark::Archive, true)?;
        engine::commit::commit(&mut ws, "server", &Quiet)?;
    }
    // On Discord since: 1 (oldest), 4 (middle) and 6 (newest) were deleted,
    // 5 was edited, someone took a reaction back, and 7 is new.
    {
        let mut st = state.lock().map_err(|_| "lock")?;
        for i in [1, 4, 6] {
            st.messages.remove(&(BASE + i * 1000));
        }
        if let Some(m) = st.messages.get_mut(&(BASE + 5000)) {
            m["content"] = json!("edited");
            m["edited_timestamp"] = json!("2026-01-05T00:00:00+00:00");
        }
        if let Some(m) = st.messages.get_mut(&(BASE + 2000)) {
            m["reactions"] = json!([]);
        }
        let id = u64::try_from(jiff::Timestamp::now().as_millisecond())?
            - ostrakon_discord::snowflake::DISCORD_EPOCH_MS;
        st.messages
            .insert(id << 22, message(id << 22, FRIEND, "new", None));
    }
    let new = dir.path().join("new");
    capture(&new, &server)?;
    let before = (listing(&new)?, listing(&old2)?);
    let r = compare_archives(&new, &old2)?;
    assert_eq!(r.unexplained(), 0, "{}", show(&r));
    let m = |i: u64| format!("{DM}/{}", BASE + i * 1000);
    assert!(has(&r, Why::DeletedSince, What::Message, &m(1)));
    assert!(has(&r, Why::DeletedSince, What::Message, &m(4)));
    assert!(has(&r, Why::ChangedSince, What::Content, &m(5)));
    assert!(has(&r, Why::ChangedSince, What::Reaction, &m(2)));
    assert!(has(
        &r,
        Why::ChangedSince,
        What::Reaction,
        &format!("user {ME}")
    ));
    assert!(has(&r, Why::DeletedSince, What::Message, &m(6)));
    assert!(has(&r, Why::ServerChannel, What::Channel, "9100"));
    assert!(has(&r, Why::ServerChannel, What::Message, "9100/"));
    assert!(has(&r, Why::ServerChannel, What::Person, "6001"));
    assert!(has(
        &r,
        Why::OnlyHere,
        What::Message,
        "after the other side ended"
    ));
    assert_eq!(
        before,
        (listing(&new)?, listing(&old2)?),
        "something was written"
    );
    Ok(())
}

fn write_package(dir: &Path, base: &str, extra: bool) -> R {
    let ch = |id: u64, kind: &str, msgs: Value| -> R {
        let d = dir.join(format!("Messages/c{id}"));
        std::fs::create_dir_all(&d)?;
        std::fs::write(
            d.join("channel.json"),
            json!({"id": id.to_string(), "type": kind}).to_string(),
        )?;
        std::fs::write(d.join("messages.json"), msgs.to_string())?;
        Ok(())
    };
    let msg = |i: u64, text: &str, files: String| json!({"ID": BASE + i * 1000, "Timestamp": "2026-01-01 00:00:00", "Contents": text, "Attachments": files});
    let mut mine = vec![
        msg(1, "text 1", String::new()),
        msg(
            3,
            "text 3",
            format!("{base}/files/photo.png?ex=1&is=2&hm=3&"),
        ),
        msg(5, "text 5", String::new()),
    ];
    let mut index = json!({DM.to_string(): "dm", "8001": "server"});
    if extra {
        mine.push(msg(0, "lost", String::new()));
        mine[0]["Contents"] = json!("another text");
        mine[2]["Attachments"] = json!(format!("{base}/files/other.png"));
        ch(
            7001,
            "GROUP_DM",
            json!([msg(8, "left group", String::new())]),
        )?;
        index["7001"] = json!("left");
    }
    ch(DM, "DM", Value::Array(mine))?;
    ch(
        8001,
        "GUILD_TEXT",
        json!([msg(9, "server text", String::new())]),
    )?;
    std::fs::write(dir.join("Messages/index.json"), index.to_string())?;
    std::fs::create_dir_all(dir.join("Account"))?;
    let nickname = if extra { "Pal" } else { "Buddy" };
    let user = json!({"id": ME.to_string(), "notes": {FRIEND.to_string(): "met at uni"},
        "relationships": [{"id": FRIEND.to_string(), "type": "FRIEND", "nickname": nickname}]});
    std::fs::write(dir.join("Account/user.json"), user.to_string())?;
    Ok(())
}

#[test]
fn package_omissions_are_found() -> R {
    let (_rt, server, _state) = seeded()?;
    let dir = tempfile::tempdir()?;
    let archive = dir.path().join("a");
    capture(&archive, &server)?;
    let good = dir.path().join("good");
    write_package(&good, &server.uri(), false)?;
    let r = compare_package(&archive, &good)?;
    assert_eq!(r.unexplained(), 0, "{}", show(&r));
    assert!(has(&r, Why::ServerChannel, What::Channel, "8001"));
    assert!(has(&r, Why::ServerChannel, What::Message, "8001/"));
    assert_eq!(r.differences.len(), 2, "{}", show(&r));

    let bad = dir.path().join("bad");
    write_package(&bad, &server.uri(), true)?;
    let r = compare_package(&archive, &bad)?;
    let m = |i: u64| format!("{DM}/{}", BASE + i * 1000);
    let un = Why::Unexplained;
    assert!(has(&r, un, What::Content, &m(1)), "{}", show(&r));
    assert!(has(&r, un, What::Attachment, "other.png only there"));
    assert!(has(&r, un, What::Channel, "7001"));
    assert!(has(&r, un, What::Message, "7001/"));
    assert!(has(&r, Why::ChangedSince, What::Person, "Pal"));
    // Discord said nothing is older than message 1: this one is gone.
    assert!(has(
        &r,
        Why::DeletedSince,
        What::Message,
        &format!("{DM}/{BASE}")
    ));

    // A file whose message is archived but which was never downloaded.
    let bare = dir.path().join("bare");
    copy(&archive, &bare, &|t, _, _| t != "blob.fetched")?;
    let r = compare_package(&bare, &good)?;
    assert!(has(&r, un, What::Blob, "photo.png"), "{}", show(&r));
    Ok(())
}

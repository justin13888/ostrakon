//! End-to-end: discover → fetch → select → commit → idempotency → edit
//! revision → liveness → delete → audit → reindex, against a stateful fake
//! Discord.

use ostrakon::engine;
use ostrakon::engine::Workspace;
use ostrakon::engine::delete::Prepare;
use ostrakon::engine::delete::Verdict;
use ostrakon_discord::Snowflake;
use ostrakon_discord::client::Client;
use ostrakon_discord::client::ClientConfig;
use ostrakon_discord::client::Pacing;
use ostrakon_discord::client::Token;
use ostrakon_discord::model::deletability::Deletability;
use ostrakon_index::Mark;
use ostrakon_index::MessageFilter;
use serde_json::Value;
use serde_json::json;

type R = Result<(), Box<dyn std::error::Error>>;

mod common;
use common::*;

#[test]
fn full_archive_and_delete_cycle() -> R {
    let (_rt, server, state) = start()?;

    let dir = tempfile::tempdir()?;
    let mut ws = Workspace::open(&dir.path().join("archive"))?;
    let mut cfg = ClientConfig::new(Token::new("test-token"));
    cfg.api_base = server.uri();
    cfg.pacing = Pacing::unpaced_for_tests();
    let client = Client::new(cfg)?;
    let q = Quiet;

    // 1. Discover + fetch: everything is viewable before archiving, incl. the attachment.
    engine::discover::discover(&ws, &client, &Default::default(), &q)?;
    assert_eq!(ws.me()?, Some(Snowflake(ME)));
    let opts = engine::fetch::FetchOptions::default();
    let r = engine::fetch::fetch_channels(&ws, &client, &[Snowflake(DM)], &opts, &q)?;
    assert_eq!(r.messages, 5);
    let all = MessageFilter::default();
    assert_eq!(ws.index.count_messages(Some(Snowflake(DM)), &all)?, 5);
    let blobs = ws.index.message_blobs(Snowflake(30))?;
    let photo = blobs
        .iter()
        .find(|b| b.role == "attachment")
        .ok_or("attachment")?;
    let sha = photo.sha256.clone().ok_or("photo not fetched")?;
    assert_eq!(std::fs::read(ws.repo.blobs().path(&sha))?, b"PNGBYTES!");
    // Non-CDN host (the fake server): the key is the URL as-is. Stripping of
    // signed CDN params is covered by the profile's unit tests.
    assert!(
        photo
            .url_key
            .ends_with("/files/photo.png?ex=aa&is=bb&hm=cc")
    );

    // 2. Select 4 of 5 (not message 50) and commit.
    let ids: Vec<Snowflake> = [10, 20, 30, 40].into_iter().map(Snowflake).collect();
    ws.index.set_mark(&ids, Mark::Archive, true)?;
    let c = engine::commit::commit(&mut ws, "first", &q)?;
    assert!(c.bundle_id.is_some());
    assert_eq!(c.messages, 4);
    assert!(c.missing_media.is_empty());
    assert!(
        ws.index
            .message(Snowflake(30))?
            .is_some_and(|m| m.sealed_any && !m.pending)
    );
    assert!(
        ws.index
            .message(Snowflake(50))?
            .is_some_and(|m| !m.sealed_any && m.pending),
        "unselected stays staged"
    );
    assert!(engine::maintenance::verify(&ws, true, &q)?.is_empty());

    // 3. Idempotent: refetch + recommit seals nothing new.
    engine::fetch::fetch_channels(&ws, &client, &[Snowflake(DM)], &opts, &q)?;
    let refresh = engine::fetch::FetchOptions {
        refresh: true,
        ..Default::default()
    };
    engine::fetch::fetch_channels(&ws, &client, &[Snowflake(DM)], &refresh, &q)?;
    let c = engine::commit::commit(&mut ws, "again", &q)?;
    assert_eq!(c.bundle_id, None, "no changes → no bundle");
    assert_eq!(ws.repo.bundles()?.len(), 1);

    // 4. An edit on Discord becomes a revision.
    {
        let mut st = state.lock().map_err(|_| "lock")?;
        if let Some(m) = st.messages.get_mut(&10) {
            m["content"] = json!("hello from me (edited)");
            m["edited_timestamp"] = json!("2026-01-02T00:00:00.000000+00:00");
        }
    }
    engine::fetch::fetch_channels(&ws, &client, &[Snowflake(DM)], &refresh, &q)?;
    let m10 = ws.index.message(Snowflake(10))?.ok_or("m10")?;
    assert_eq!(m10.revisions, 2);
    assert!(m10.pending && m10.sealed_any);
    assert_eq!(m10.content, "hello from me (edited)");

    // 5. Delete plan: own+archived deletable; friend's blocked; edited-but-uncommitted blocked; unarchived blocked.
    let del: Vec<Snowflake> = [10, 20, 30, 40, 50].into_iter().map(Snowflake).collect();
    ws.index.set_mark(&del, Mark::Delete, true)?;
    let plan = engine::delete::plan(&ws, &del, false)?;
    let verdict = |id: u64| {
        plan.items
            .iter()
            .find(|i| i.message.id == Snowflake(id))
            .map(|i| i.verdict.clone())
    };
    assert_eq!(
        verdict(30),
        Some(Verdict::Delete(Deletability::OwnDeletable))
    );
    // Edited since archiving: deletable, but its newer revision is archived first.
    assert_eq!(
        verdict(10),
        Some(Verdict::Delete(Deletability::OwnDeletable))
    );
    let prep10 = plan
        .items
        .iter()
        .find(|i| i.message.id == Snowflake(10))
        .map(|i| i.prepare.clone());
    assert_eq!(prep10, Some(vec![engine::delete::Prepare::NewerRevision]));
    assert!(matches!(verdict(20), Some(Verdict::Blocked(r)) if r.contains("others-dm")));
    assert!(matches!(verdict(50), Some(Verdict::Blocked(r)) if r.contains("not archived")));
    assert_eq!(plan.deletable().count(), 2);

    // 6. Liveness before, delete, liveness after.
    let live = engine::live::check_live(&ws, &client, &del, &q)?;
    assert_eq!((live.live, live.gone), (5, 0));
    let d = engine::delete::execute(&ws, &client, &plan, &q)?;
    assert_eq!(
        (d.deleted, d.already_gone, d.failed, d.skipped),
        (2, 0, 0, 0)
    );
    assert_eq!(state.lock().map_err(|_| "lock")?.deletes, vec![10, 30]);
    // The edit was sealed before message 10 was deleted.
    let m10 = ws.index.message(Snowflake(10))?.ok_or("m10")?;
    assert!(m10.sealed_any && !m10.pending);
    engine::commit::commit(&mut ws, "audit", &q)?;
    let live = engine::live::check_live(&ws, &client, &del, &q)?;
    assert_eq!((live.live, live.gone), (3, 2));
    assert_eq!(
        ws.index
            .message(Snowflake(30))?
            .and_then(|m| m.deletion)
            .as_deref(),
        Some("deleted")
    );
    // Re-running the delete is a no-op.
    let plan = engine::delete::plan(&ws, &del, false)?;
    assert_eq!(plan.deletable().count(), 0);

    // 7. Everything survives a full rebuild from disk; the archive verifies;
    //    and the archive is readable with nothing but zstd + JSON.
    engine::commit::commit(&mut ws, "final", &q)?;
    let before = ws.index.stats()?;
    ws.reindex()?;
    let after = ws.index.stats()?;
    assert_eq!(
        (before.messages, before.messages_sealed, before.records),
        (after.messages, after.messages_sealed, after.records)
    );
    assert_eq!(
        ws.index
            .message(Snowflake(30))?
            .and_then(|m| m.deletion)
            .as_deref(),
        Some("deleted")
    );
    assert_eq!(
        ws.index.message(Snowflake(10))?.map(|m| m.revisions),
        Some(2)
    );
    assert!(engine::maintenance::verify(&ws, true, &q)?.is_empty());
    let mut lines = 0;
    for b in ws.repo.bundles()? {
        for s in &b.manifest.segments {
            let raw = zstd::decode_all(std::fs::File::open(b.dir.join(&s.path))?)?;
            for l in String::from_utf8(raw)?.lines() {
                let v: Value = serde_json::from_str(l)?;
                // The only bare array is the empty page that ends a message list.
                assert!(v["data"].is_object() || v["data"] == json!([]));
                lines += 1;
            }
        }
    }
    assert_eq!(
        lines as u64,
        ws.index.stats()?.records - ws.index.stats()?.unsealed
    );
    assert!(!std::fs::read_to_string(dir.path().join("archive/FORMAT-v1.md"))?.is_empty());
    let all_text: String = ws
        .repo
        .bundles()?
        .iter()
        .flat_map(|b| {
            b.records()
                .filter_map(Result::ok)
                .map(|e| e.to_line().unwrap_or_default())
        })
        .collect();
    assert!(
        !all_text.contains("test-token"),
        "token must never be archived"
    );

    // 8. The TUI shows the archive: open the DM, filter to my messages.
    use crossterm::event::Event;
    use crossterm::event::KeyCode;
    use crossterm::event::KeyEvent;
    use crossterm::event::KeyModifiers;
    let key = |c: KeyCode| Event::Key(KeyEvent::new(c, KeyModifiers::NONE));
    let screen = ostrakon::tui::snapshot(
        ws.second_handle()?,
        Default::default(),
        &[
            key(KeyCode::Down),
            key(KeyCode::Enter),
            key(KeyCode::Char('G')),
            key(KeyCode::Char('k')),
            key(KeyCode::Char('k')),
        ],
        160,
        40,
    )?;
    if std::env::var_os("SHOW_TUI").is_some() {
        println!("{screen}");
    }
    assert!(screen.contains("Direct messages"), "{screen}");
    assert!(screen.contains("hi from friend"), "{screen}");
    assert!(screen.contains("del"), "deleted status visible\n{screen}");
    assert!(screen.contains("photo.png"), "attachment listed\n{screen}");
    Ok(())
}

/// Deletion keeps reply chains intact even though reading and deleting are not
/// atomic: replies known at plan time, replies posted after planning, edits
/// made after archiving, and a reply racing with the delete itself are all
/// archived, and each before the message they depend on is gone.
#[test]
fn deletion_keeps_reply_chains_and_handles_races() -> R {
    let (_rt, server, state) = start()?;
    // The friend's message 40 replies to my photo (30).
    {
        let mut st = state.lock().map_err(|_| "lock")?;
        st.messages.insert(40, reply(40, FRIEND, "nice photo", 30));
    }
    let dir = tempfile::tempdir()?;
    let mut ws = Workspace::open(&dir.path().join("archive"))?;
    let mut cfg = ClientConfig::new(Token::new("test-token"));
    cfg.api_base = server.uri();
    cfg.pacing = Pacing::unpaced_for_tests();
    let client = Client::new(cfg)?;
    let q = Quiet;
    engine::discover::discover(&ws, &client, &Default::default(), &q)?;
    engine::fetch::fetch_channels(&ws, &client, &[Snowflake(DM)], &Default::default(), &q)?;
    assert_eq!(
        ws.index.message(Snowflake(40))?.map(|m| m.ref_id),
        Some(Some(Snowflake(30)))
    );

    // Archive only my own messages 10 and 30.
    let mine = [Snowflake(10), Snowflake(30)];
    ws.index.set_mark(&mine, Mark::Archive, true)?;
    engine::commit::commit(&mut ws, "mine", &q)?;

    // Plan: 30 needs its (unarchived) reply 40 archived first.
    let plan = engine::delete::plan(&ws, &mine, false)?;
    assert_eq!(plan.deletable().count(), 2);
    let prep30 = plan
        .items
        .iter()
        .find(|i| i.message.id == Snowflake(30))
        .map(|i| i.prepare.clone());
    assert_eq!(
        prep30,
        Some(vec![engine::delete::Prepare::Reply(Snowflake(40))])
    );

    // After planning, Discord moves on: a new reply to 10, an edit of 10, and
    // a reply to 30 that lands while the deletes are running.
    {
        let mut st = state.lock().map_err(|_| "lock")?;
        st.messages
            .insert(60, reply(60, FRIEND, "replying to hello", 10));
        if let Some(m) = st.messages.get_mut(&10) {
            m["content"] = json!("hello (edited after archiving)");
            m["edited_timestamp"] = json!("2026-01-03T00:00:00.000000+00:00");
        }
        st.on_delete
            .push((70, reply(70, FRIEND, "wait, where did it go?", 30)));
    }
    let d = engine::delete::execute(&ws, &client, &plan, &q)?;
    assert_eq!(
        (d.deleted, d.skipped, d.failed, d.conversations),
        (2, 0, 0, 1)
    );
    assert_eq!(d.replies_archived, 3, "40 and 60 before deleting, 70 after");
    assert_eq!(state.lock().map_err(|_| "lock")?.deletes, vec![10, 30]);

    // Every reply and the late edit are archived.
    for id in [40, 60, 70] {
        let m = ws.index.message(Snowflake(id))?.ok_or("reply")?;
        assert!(m.sealed_any && !m.pending, "reply {id} archived");
    }
    let m10 = ws.index.message(Snowflake(10))?.ok_or("m10")?;
    assert!(m10.sealed_any && !m10.pending && m10.content.contains("edited after archiving"));

    // Ordering: 40 and 60 were sealed in a bundle before the one holding the
    // delete results; 70 (which raced) in the audit bundle or later.
    let bundles = ws.repo.bundles()?;
    let position = |pred: &dyn Fn(&ostrakon_format::envelope::Envelope) -> bool| -> Option<usize> {
        bundles
            .iter()
            .position(|b| b.records().flatten().any(|e| pred(&e)))
    };
    let msg = |id: u64| {
        move |e: &ostrakon_format::envelope::Envelope| {
            e.record_type == "discord.message" && e.key.ends_with(&format!(":{id}"))
        }
    };
    let result_for = |id: u64| {
        move |e: &ostrakon_format::envelope::Envelope| {
            e.record_type == "action.delete"
                && e.key.ends_with(&format!(":{id}"))
                && e.data.get().contains("\"result\"")
        }
    };
    let deleted10 = position(&result_for(10)).ok_or("audit 10")?;
    let deleted30 = position(&result_for(30)).ok_or("audit 30")?;
    assert!(position(&msg(60)).ok_or("60")? < deleted10);
    assert!(position(&msg(40)).ok_or("40")? < deleted30);
    assert!(position(&msg(70)).is_some());
    assert!(engine::maintenance::verify(&ws, true, &q)?.is_empty());
    Ok(())
}

/// Media that was never downloaded is found and fetched by `retry_media`,
/// without re-paging messages; a second retry has nothing left to do.
#[test]
fn retry_media_fetches_what_is_missing() -> R {
    let (_rt, server, _state) = start()?;
    let dir = tempfile::tempdir()?;
    let ws = Workspace::open(&dir.path().join("archive"))?;
    let mut cfg = ClientConfig::new(Token::new("test-token"));
    cfg.api_base = server.uri();
    cfg.pacing = Pacing::unpaced_for_tests();
    let client = Client::new(cfg)?;
    let q = Quiet;
    engine::discover::discover(&ws, &client, &Default::default(), &q)?;
    let no_media = engine::fetch::FetchOptions {
        fetch_media: false,
        ..Default::default()
    };
    engine::fetch::fetch_channels(&ws, &client, &[Snowflake(DM)], &no_media, &q)?;
    assert_eq!(
        ws.index.messages_missing_media(&[Snowflake(DM)])?,
        vec![Snowflake(30)]
    );
    let (n, failed) = engine::fetch::retry_media(&ws, &client, &[Snowflake(DM)], &q)?;
    assert_eq!((n, failed), (1, 0));
    assert!(
        ws.index
            .messages_missing_media(&[Snowflake(DM)])?
            .is_empty()
    );
    let (n, _) = engine::fetch::retry_media(&ws, &client, &[Snowflake(DM)], &q)?;
    assert_eq!(n, 0);
    Ok(())
}

/// Profiles, private notes, nicknames and friend status are captured, sealed
/// and shown; conversations can be found by username and navigated by mouse.
#[test]
fn people_are_captured_and_findable() -> R {
    use crossterm::event::Event;
    use crossterm::event::KeyCode;
    use crossterm::event::KeyEvent;
    use crossterm::event::KeyModifiers;
    use crossterm::event::MouseButton;
    use crossterm::event::MouseEvent;
    use crossterm::event::MouseEventKind;
    let (_rt, server, _state) = start()?;
    let dir = tempfile::tempdir()?;
    let mut ws = Workspace::open(&dir.path().join("archive"))?;
    let mut cfg = ClientConfig::new(Token::new("test-token"));
    cfg.api_base = server.uri();
    cfg.pacing = Pacing::unpaced_for_tests();
    let client = Client::new(cfg)?;
    let q = Quiet;
    engine::discover::discover(&ws, &client, &Default::default(), &q)?;
    engine::fetch::fetch_channels(&ws, &client, &[Snowflake(DM)], &Default::default(), &q)?;
    engine::people::fetch_people(&ws, &client, &q)?;
    engine::commit::commit(&mut ws, "people", &q)?;
    // Survives a rebuild from sealed bundles alone.
    ws.reindex()?;
    let p = ws.index.person(Snowflake(FRIEND))?.ok_or("friend")?;
    assert_eq!(p.username.as_deref(), Some("friend"));
    assert_eq!(p.nickname.as_deref(), Some("Buddy"));
    assert_eq!(p.relationship, Some(1));
    assert_eq!(p.since.as_deref(), Some("2020-01-01T00:00:00+00:00"));
    assert_eq!(p.note.as_deref(), Some("met at uni"));
    assert_eq!(p.bio.as_deref(), Some("hello from my bio"));
    assert_eq!(p.pronouns.as_deref(), Some("they/them"));
    assert_eq!(p.legacy_username.as_deref(), Some("friend#0001"));
    assert_eq!(
        p.connections,
        vec![("github".into(), "friendgh".into(), true)]
    );
    assert!(p.has_profile);

    let key = |c: KeyCode| Event::Key(KeyEvent::new(c, KeyModifiers::NONE));
    let click = |x: u16, y: u16| {
        Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: x,
            row: y,
            modifiers: KeyModifiers::NONE,
        })
    };
    let snap = |events: &[Event]| {
        ostrakon::tui::snapshot(ws.second_handle()?, Default::default(), events, 160, 40)
    };
    // Find by username, case-insensitively, with or without "@".
    let mut find = vec![key(KeyCode::Char('/'))];
    find.extend("@FRIE".chars().map(|c| key(KeyCode::Char(c))));
    find.push(key(KeyCode::Enter));
    let screen = snap(&find)?;
    assert!(screen.contains("Direct messages (1)"), "{screen}");
    assert!(screen.contains("Buddy"), "nickname names the DM\n{screen}");
    let mut miss = vec![key(KeyCode::Char('/'))];
    miss.extend("nobody".chars().map(|c| key(KeyCode::Char(c))));
    let screen = snap(&miss)?;
    assert!(screen.contains("Direct messages (0)"), "{screen}");
    // Click the DM (row 3: top bar, border, header), then the People tab.
    let screen = snap(&[click(4, 3)])?;
    assert!(
        screen.contains("hi from friend"),
        "click opens the DM\n{screen}"
    );
    let people_tab = ostrakon::tui::snapshot(
        ws.second_handle()?,
        Default::default(),
        &[click(4, 3), key(KeyCode::Char('i'))],
        160,
        40,
    )?;
    if std::env::var_os("SHOW_TUI").is_some() {
        println!("{people_tab}");
    }
    for want in [
        "@friend",
        "met at uni",
        "friend since 2020-01-01",
        "hello from my bio",
        "github: friendgh",
        "they/them",
    ] {
        assert!(people_tab.contains(want), "{want}\n{people_tab}");
    }
    // The tab title is clickable too.
    let screen = snap(&[click(4, 3), click(124, 1)])?;
    assert!(screen.contains("met at uni"), "{screen}");
    Ok(())
}

/// Every reactor list is captured; a list Discord reports as empty is not
/// requested; a list that cannot be read is reported, never recorded as
/// "nobody reacted".
#[test]
fn reactors_are_captured_and_failures_reported() -> R {
    let (_rt, server, state) = start()?;
    {
        let mut st = state.lock().map_err(|_| "lock")?;
        if let Some(m) = st.messages.get_mut(&20) {
            m["reactions"] = reactions();
        }
    }
    let dir = tempfile::tempdir()?;
    let ws = Workspace::open(&dir.path().join("archive"))?;
    let mut cfg = ClientConfig::new(Token::new("test-token"));
    cfg.api_base = server.uri();
    cfg.pacing = Pacing::unpaced_for_tests();
    let client = Client::new(cfg)?;
    let log = Collect::default();
    engine::discover::discover(&ws, &client, &Default::default(), &log)?;
    let opts = engine::fetch::FetchOptions {
        reactions: true,
        ..Default::default()
    };
    engine::fetch::fetch_channels(&ws, &client, &[Snowflake(DM)], &opts, &log)?;

    let mut asked = state.lock().map_err(|_| "lock")?.reaction_requests.clone();
    asked.sort();
    let want: Vec<(String, String)> = [
        ("%F0%9F%91%8D", "0"),
        ("%F0%9F%94%A5", "0"),
        ("party:77", "0"),
        ("party:77", "1"),
    ]
    .into_iter()
    .map(|(a, b)| (a.to_owned(), b.to_owned()))
    .collect();
    assert_eq!(
        asked, want,
        "no request for the empty super-reaction list of 👍"
    );

    let mut stmt = ws
        .index
        .conn()
        .prepare("SELECT key FROM records WHERE type = 'discord.reaction_users' ORDER BY key")?;
    let keys: Vec<String> = stmt
        .query_map([], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    let k = |s: &str| format!("discord:reaction_users:{DM}:20:{s}");
    assert_eq!(
        keys,
        vec![k("77"), k("77:burst"), k("👍")],
        "no record for 🔥"
    );
    let logs = log.0.lock().map_err(|_| "lock")?.join("\n");
    assert!(
        logs.contains("reactions on 20"),
        "the 🔥 failure is reported\n{logs}"
    );
    Ok(())
}

/// Who reacted is part of "everything captured": a message whose reactor
/// list could not be read is never deleted, even if it was otherwise
/// archived, and the audit names what is missing.
#[test]
fn missing_reactors_block_deletion_and_show_in_audit() -> R {
    let (_rt, server, state) = start()?;
    {
        let mut st = state.lock().map_err(|_| "lock")?;
        if let Some(m) = st.messages.get_mut(&10) {
            m["reactions"] = reactions();
        }
    }
    let dir = tempfile::tempdir()?;
    let mut ws = Workspace::open(&dir.path().join("archive"))?;
    let mut cfg = ClientConfig::new(Token::new("test-token"));
    cfg.api_base = server.uri();
    cfg.pacing = Pacing::unpaced_for_tests();
    let client = Client::new(cfg)?;
    let q = Quiet;
    engine::discover::discover(&ws, &client, &Default::default(), &q)?;

    // Before anything is fetched or sealed the audit is not complete.
    let a = engine::audit::audit(&ws)?;
    assert!(!a.complete());
    assert!(!a.notes_captured);

    let opts = engine::fetch::FetchOptions {
        reactions: true,
        ..Default::default()
    };
    engine::fetch::fetch_channels(&ws, &client, &[Snowflake(DM)], &opts, &q)?;
    engine::people::fetch_people(&ws, &client, &q)?;
    let all: Vec<Snowflake> = [10, 20, 30, 40, 50].into_iter().map(Snowflake).collect();
    ws.index.set_mark(&all, Mark::Archive, true)?;
    engine::commit::commit(&mut ws, "all", &q)?;

    let a = engine::audit::audit(&ws)?;
    assert_eq!(a.messages_unsealed, 0);
    assert!(a.unsealed.is_empty(), "{:?}", a.unsealed);
    assert!(a.media_missing.is_empty(), "{:?}", a.media_missing);
    assert!(a.notes_captured);
    assert!(a.profiles_never_fetched.is_empty());
    assert_eq!(a.messages_with_reactions, 1);
    assert_eq!(
        a.reactors_missing,
        vec![(Snowflake(10), "🔥: reactors not captured".to_owned())],
        "only the unreadable list is missing"
    );
    assert!(a.package_imported.is_none());
    assert!(!a.complete());

    // Message 10 is mine and archived, but who reacted with 🔥 is not.
    let plan = engine::delete::plan(&ws, &[Snowflake(10), Snowflake(50)], false)?;
    let verdict = |id: u64| {
        plan.items
            .iter()
            .find(|i| i.message.id == Snowflake(id))
            .map(|i| i.verdict.clone())
    };
    assert!(
        matches!(verdict(10), Some(Verdict::Blocked(r)) if r.contains("who reacted")),
        "{:?}",
        verdict(10)
    );
    assert!(matches!(verdict(50), Some(Verdict::Delete(_))));
    let m10 = ws.index.message(Snowflake(10))?.ok_or("m10")?;
    assert!(engine::delete::archive_invariant(&ws, &m10)?.is_err());
    let d = engine::delete::execute(&ws, &client, &plan, &q)?;
    assert_eq!(d.deleted, 1);
    let deleted = state.lock().map_err(|_| "lock")?.deletes.clone();
    assert_eq!(deleted, vec![50], "message 10 stays on Discord");

    // Someone else deletes message 10 before its reactors were captured:
    // the list is lost, reported as such, and no longer counted as missing.
    state.lock().map_err(|_| "lock")?.messages.remove(&10);
    engine::live::check_live(&ws, &client, &[Snowflake(10)], &q)?;
    let a = engine::audit::audit(&ws)?;
    assert!(a.reactors_missing.is_empty(), "{:?}", a.reactors_missing);
    assert_eq!(
        a.reactors_lost,
        vec![(Snowflake(10), "🔥: reactors not captured".to_owned())]
    );
    Ok(())
}

/// A download the server refuses is recorded, so the audit can tell media
/// that is gone at the source from media that was never tried.
#[test]
fn refused_downloads_are_recorded_as_unavailable() -> R {
    let (_rt, server, state) = start()?;
    {
        let mut st = state.lock().map_err(|_| "lock")?;
        let gone = format!("{}/files/gone.png", st.base);
        st.messages
            .insert(60, message(60, FRIEND, "expired file", Some(&gone)));
    }
    let dir = tempfile::tempdir()?;
    let ws = Workspace::open(&dir.path().join("archive"))?;
    let mut cfg = ClientConfig::new(Token::new("test-token"));
    cfg.api_base = server.uri();
    cfg.pacing = Pacing::unpaced_for_tests();
    let client = Client::new(cfg)?;
    let q = Quiet;
    engine::discover::discover(&ws, &client, &Default::default(), &q)?;
    let no_media = engine::fetch::FetchOptions {
        fetch_media: false,
        ..Default::default()
    };
    engine::fetch::fetch_channels(&ws, &client, &[Snowflake(DM)], &no_media, &q)?;
    let a = engine::audit::audit(&ws)?;
    assert_eq!(
        a.media_missing.len(),
        2,
        "never tried: {:?}",
        a.media_missing
    );
    assert!(a.media_unavailable.is_empty());

    engine::fetch::retry_media(&ws, &client, &[Snowflake(DM)], &q)?;
    let a = engine::audit::audit(&ws)?;
    assert!(a.media_missing.is_empty(), "{:?}", a.media_missing);
    assert_eq!(a.media_unavailable.len(), 1);
    assert!(a.media_unavailable[0].1.contains("gone.png"));
    Ok(())
}

/// Media proven gone at the source does not keep a message on Discord, but
/// media never tried, or that failed only once (maybe an outage), does.
#[test]
fn only_proven_gone_media_stops_blocking_deletion() -> R {
    let (_rt, server, state) = start()?;
    {
        let mut st = state.lock().map_err(|_| "lock")?;
        let gone = format!("{}/files/gone.png", st.base);
        let flaky = format!("{}/files/flaky.png", st.base);
        st.messages
            .insert(60, message(60, ME, "gone file", Some(&gone)));
        st.messages
            .insert(70, message(70, ME, "flaky file", Some(&flaky)));
        st.canned
            .insert("/files/flaky.png".into(), (502, json!({})));
    }
    let dir = tempfile::tempdir()?;
    let mut ws = Workspace::open(&dir.path().join("archive"))?;
    let mut cfg = ClientConfig::new(Token::new("test-token"));
    cfg.api_base = server.uri();
    cfg.pacing = Pacing::unpaced_for_tests();
    cfg.max_retries = 0;
    let client = Client::new(cfg)?;
    let q = Quiet;
    engine::discover::discover(&ws, &client, &Default::default(), &q)?;
    let no_media = engine::fetch::FetchOptions {
        fetch_media: false,
        ..Default::default()
    };
    engine::fetch::fetch_channels(&ws, &client, &[Snowflake(DM)], &no_media, &q)?;
    let ids = [Snowflake(60), Snowflake(70)];
    ws.index.set_mark(&ids, Mark::Archive, true)?;
    engine::commit::commit(&mut ws, "text only", &q)?;
    let invariant = |ws: &Workspace, id: Snowflake| -> Result<_, Box<dyn std::error::Error>> {
        let m = ws.index.message(id)?.ok_or("message")?;
        Ok(engine::delete::archive_invariant(ws, &m)?)
    };
    for id in ids {
        let r = invariant(&ws, id)?;
        assert!(
            matches!(&r, Err(e) if e.contains("media not fetched")),
            "never tried: {r:?}"
        );
    }

    engine::fetch::retry_media(&ws, &client, &[Snowflake(DM)], &q)?;
    engine::commit::commit(&mut ws, "refusals", &q)?;
    assert_eq!(invariant(&ws, ids[0])?, Ok(()));
    assert!(invariant(&ws, ids[1])?.is_err(), "one outage is no proof");
    let plan = engine::delete::plan(&ws, &ids, false)?;
    assert!(plan.items[0].prepare.is_empty(), "nothing left to fetch");
    assert_eq!(plan.items[1].prepare, vec![Prepare::Media]);

    let d = engine::delete::execute(&ws, &client, &plan, &q)?;
    assert_eq!((d.deleted, d.skipped), (1, 1));
    let deleted = state.lock().map_err(|_| "lock")?.deletes.clone();
    assert_eq!(deleted, vec![60], "message 70 stays on Discord");
    Ok(())
}

/// Closed DMs are found without opening anything on Discord: by a read-only
/// lookup for every user the archive knows (here, a mutual friend), and by
/// the DM-wide search for your own messages (here, a closed group DM).
#[test]
fn closed_dms_are_found_read_only() -> R {
    let (_rt, server, state) = start()?;
    let dir = tempfile::tempdir()?;
    let ws = Workspace::open(&dir.path().join("archive"))?;
    let mut cfg = ClientConfig::new(Token::new("test-token"));
    cfg.api_base = server.uri();
    cfg.pacing = Pacing::unpaced_for_tests();
    let client = Client::new(cfg)?;
    let q = Quiet;
    engine::discover::discover(&ws, &client, &Default::default(), &q)?;
    engine::fetch::fetch_channels(&ws, &client, &[Snowflake(DM)], &Default::default(), &q)?;
    engine::people::fetch_people(&ws, &client, &q)?;
    assert!(ws.index.channel_view(Snowflake(CLOSED_DM))?.is_none());

    let opts = engine::closed::ClosedDmOptions {
        lookup: true,
        search: true,
        max_search_pages: None,
        restart_search: false,
    };
    let r = engine::closed::find_closed_dms(&ws, &client, &opts, &q)?;
    assert_eq!(r.found_by_lookup, vec![Snowflake(CLOSED_DM)]);
    assert_eq!(r.found_by_search, vec![Snowflake(CLOSED_GROUP)]);
    assert_eq!(
        (r.search_pages, r.search_total, r.search_finished),
        (2, Some(2), true)
    );
    assert!(ws.index.channel_view(Snowflake(CLOSED_DM))?.is_some());
    assert!(ws.index.channel_view(Snowflake(CLOSED_GROUP))?.is_some());

    let st = state.lock().map_err(|_| "lock")?;
    // Only the friend-of-friend was looked up (FRIEND's DM is already known).
    let lookups: Vec<&String> = st
        .requests
        .iter()
        .filter(|(_, p)| p.starts_with("/users/@me/dms/"))
        .map(|(_, p)| p)
        .collect();
    assert_eq!(lookups, vec![&format!("/users/@me/dms/{OLD}")]);
    // Nothing was opened or created: the only POSTs are searches.
    for (m, p) in &st.requests {
        assert!(
            m != "POST" || p == "/users/@me/messages/search/tabs",
            "{m} {p}"
        );
        assert!(m != "PUT" && m != "PATCH" && m != "DELETE", "{m} {p}");
    }
    assert_eq!(
        st.search_bodies[0]["tabs"]["messages"]["author_id"],
        json!([ME.to_string()])
    );
    assert_eq!(
        st.search_bodies[1]["tabs"]["messages"]["cursor"],
        json!({"timestamp": "1", "type": "timestamp"})
    );
    drop(st);
    // The search request body is kept as provenance.
    let mut stmt = ws.index.conn().prepare(
        "SELECT line FROM records WHERE type = 'discord.response' AND key LIKE 'discord:response:/users/@me/messages/search/tabs%'",
    )?;
    let lines: Vec<String> = stmt
        .query_map([], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    assert_eq!(lines.len(), 2);
    let env = ostrakon_format::envelope::Envelope::from_line(&lines[0])?;
    assert_eq!(env.source["method"], "POST");
    assert!(env.source["body"]["tabs"]["messages"]["author_id"].is_array());
    Ok(())
}

/// While one process holds the write lock (e.g. a long fetch), the archive
/// can still be viewed read-only, and nothing can be written through that view.
#[test]
fn locked_archive_opens_read_only_and_refuses_writes() -> R {
    use crossterm::event::Event;
    use crossterm::event::KeyCode;
    use crossterm::event::KeyEvent;
    use crossterm::event::KeyModifiers;
    let (_rt, server, _state) = start()?;
    let dir = tempfile::tempdir()?;
    let root = dir.path().join("archive");
    let mut ws = Workspace::open(&root)?;
    let mut cfg = ClientConfig::new(Token::new("test-token"));
    cfg.api_base = server.uri();
    cfg.pacing = Pacing::unpaced_for_tests();
    let client = Client::new(cfg)?;
    let q = Quiet;
    engine::discover::discover(&ws, &client, &Default::default(), &q)?;
    engine::fetch::fetch_channels(&ws, &client, &[Snowflake(DM)], &Default::default(), &q)?;
    engine::commit::commit(&mut ws, "ctx", &q)?;

    // `ws` still holds the lock.
    assert!(Workspace::open(&root).is_err(), "second writer is refused");
    let mut ro = Workspace::open_read_only(&root)?;
    assert!(ro.read_only());
    assert_eq!(
        ro.index
            .count_messages(Some(Snowflake(DM)), &MessageFilter::default())?,
        5
    );
    assert!(ro.sink().is_err(), "no staging through a read-only view");
    ro.index
        .set_mark(&[Snowflake(10)], Mark::Archive, true)
        .err()
        .ok_or("index write must fail")?;
    assert!(
        engine::commit::commit(&mut ro, "x", &q).is_err(),
        "no bundle through a read-only view"
    );
    assert!(
        engine::fetch::fetch_channels(&ro, &client, &[Snowflake(DM)], &Default::default(), &q)
            .is_err()
    );

    let key = |c: KeyCode| Event::Key(KeyEvent::new(c, KeyModifiers::NONE));
    let screen = ostrakon::tui::snapshot(
        Workspace::open_read_only(&root)?,
        Default::default(),
        &[
            key(KeyCode::Down),
            key(KeyCode::Enter),
            key(KeyCode::Char('x')),
            key(KeyCode::Char('f')),
        ],
        160,
        40,
    )?;
    assert!(screen.contains("READ-ONLY"), "{screen}");
    assert!(
        screen.contains("hi from friend"),
        "browsing works\n{screen}"
    );
    assert!(
        screen.contains("read-only: another ostrakon"),
        "write keys explain themselves\n{screen}"
    );
    assert!(!ws.index.message(Snowflake(50))?.ok_or("m")?.mark_delete);
    drop(ws);
    assert!(Workspace::open(&root).is_ok(), "lock released");
    Ok(())
}

/// A commit that crashed after publishing its bundle but before marking the
/// records sealed in the index: reopening the archive notices the bundle, and
/// the next commit does not seal the same records again.
#[test]
fn crash_after_publish_does_not_duplicate_bundles() -> R {
    let (_rt, server, _state) = start()?;
    let dir = tempfile::tempdir()?;
    let root = dir.path().join("archive");
    let mut ws = Workspace::open(&root)?;
    let mut cfg = ClientConfig::new(Token::new("test-token"));
    cfg.api_base = server.uri();
    cfg.pacing = Pacing::unpaced_for_tests();
    let client = Client::new(cfg)?;
    let q = Quiet;
    engine::discover::discover(&ws, &client, &Default::default(), &q)?;
    engine::fetch::fetch_channels(&ws, &client, &[Snowflake(DM)], &Default::default(), &q)?;
    ws.index.set_mark(&[Snowflake(10)], Mark::Archive, true)?;
    assert!(
        engine::commit::commit(&mut ws, "first", &q)?
            .bundle_id
            .is_some()
    );
    // Simulate the crash: the index never learned the bundle was sealed.
    ws.index
        .conn()
        .execute_batch("UPDATE records SET sealed = 0, bundle_id = NULL")?;
    drop(ws);
    let mut ws = Workspace::open(&root)?;
    assert!(
        ws.index
            .message(Snowflake(10))?
            .is_some_and(|m| m.sealed_any)
    );
    let again = engine::commit::commit(&mut ws, "after crash", &q)?;
    assert_eq!(again.bundle_id, None, "nothing re-sealed");
    assert_eq!(ws.repo.bundles()?.len(), 1);
    Ok(())
}

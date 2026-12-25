//! Nothing is missed silently, and nothing incomplete is reported complete.

use ostrakon::engine;
use ostrakon::engine::Workspace;
use ostrakon::engine::closed::ClosedDmOptions;
use ostrakon_discord::Snowflake;
use ostrakon_discord::capture::Sink;
use ostrakon_discord::client::Client;
use ostrakon_discord::client::ClientConfig;
use ostrakon_discord::client::Pacing;
use ostrakon_discord::client::Token;
use ostrakon_index::Mark;
use serde_json::Value;
use serde_json::json;

type R = Result<(), Box<dyn std::error::Error>>;
type Shared = std::sync::Arc<std::sync::Mutex<State>>;

mod common;
use common::*;

fn client(
    server: &wiremock::MockServer,
    limit: Option<u64>,
) -> Result<Client, Box<dyn std::error::Error>> {
    let mut cfg = ClientConfig::new(Token::new("test-token"));
    cfg.api_base = server.uri();
    cfg.pacing = Pacing::unpaced_for_tests();
    cfg.max_requests = limit;
    cfg.max_retries = 0;
    Ok(Client::new(cfg)?)
}

fn canned(state: &Shared, path: &str, status: u16, body: Value) -> R {
    let mut st = state.lock().map_err(|_| "lock")?;
    st.canned.insert(path.to_owned(), (status, body));
    Ok(())
}

fn requests(state: &Shared, needle: &str) -> Result<usize, Box<dyn std::error::Error>> {
    let st = state.lock().map_err(|_| "lock")?;
    Ok(st.urls.iter().filter(|u| u.contains(needle)).count())
}

/// A page shorter than asked for is not the end of the conversation.
#[test]
fn short_pages_do_not_end_a_conversation() -> R {
    let (_rt, server, state) = start()?;
    state.lock().map_err(|_| "lock")?.page_cap = Some(2);
    let dir = tempfile::tempdir()?;
    let ws = Workspace::open(&dir.path().join("a"))?;
    let c = client(&server, None)?;
    engine::discover::discover(&ws, &c, &Default::default(), &Quiet)?;
    engine::fetch::fetch_channels(&ws, &c, &[Snowflake(DM)], &Default::default(), &Quiet)?;
    assert_eq!(ws.index.stats()?.messages, 5);
    {
        let mut st = state.lock().map_err(|_| "lock")?;
        for id in [60, 70, 80, 90, 100] {
            st.messages.insert(id, message(id, FRIEND, "new", None));
        }
    }
    engine::fetch::fetch_channels(&ws, &c, &[Snowflake(DM)], &Default::default(), &Quiet)?;
    assert_eq!(ws.index.stats()?.messages, 10);
    // The empty pages that ended both directions are kept as evidence.
    let ends: i64 = ws.index.conn().query_row(
        "SELECT COUNT(*) FROM records WHERE type = 'discord.response' AND (key LIKE '%before=10' OR key LIKE '%after=100')",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(ends, 2);
    Ok(())
}

/// A conversation whose history is complete, but whose newer messages were
/// not all read before an interruption, is not complete.
#[test]
fn interrupted_catch_up_is_not_complete() -> R {
    let (_rt, server, state) = start()?;
    let dir = tempfile::tempdir()?;
    let ws = Workspace::open(&dir.path().join("a"))?;
    let c = client(&server, None)?;
    engine::discover::discover(&ws, &c, &Default::default(), &Quiet)?;
    let opts = engine::fetch::FetchOptions {
        fetch_media: false,
        ..Default::default()
    };
    engine::fetch::fetch_channels(&ws, &c, &[Snowflake(DM)], &opts, &Quiet)?;
    assert!(
        engine::audit::audit(&ws)?
            .conversations_incomplete
            .is_empty()
    );
    {
        let mut st = state.lock().map_err(|_| "lock")?;
        for id in 100..350 {
            st.messages.insert(id, message(id, FRIEND, "new", None));
        }
    }
    let r = engine::fetch::fetch_channels(
        &ws,
        &client(&server, Some(1))?,
        &[Snowflake(DM)],
        &opts,
        &Quiet,
    );
    assert!(r.is_err(), "interrupted after one page of three");
    let a = engine::audit::audit(&ws)?;
    assert_eq!(a.conversations_incomplete.len(), 1);
    assert!(
        a.conversations_incomplete[0].2.contains("interrupted"),
        "{:?}",
        a.conversations_incomplete
    );
    engine::fetch::fetch_channels(&ws, &c, &[Snowflake(DM)], &opts, &Quiet)?;
    assert!(
        engine::audit::audit(&ws)?
            .conversations_incomplete
            .is_empty()
    );
    assert_eq!(ws.index.stats()?.messages, 255);
    Ok(())
}

/// A refresh notices that the oldest message is gone, although nothing
/// older is left to show the gap.
#[test]
fn refresh_detects_deletion_of_the_oldest_message() -> R {
    let (_rt, server, state) = start()?;
    let dir = tempfile::tempdir()?;
    let ws = Workspace::open(&dir.path().join("a"))?;
    let c = client(&server, None)?;
    engine::discover::discover(&ws, &c, &Default::default(), &Quiet)?;
    engine::fetch::fetch_channels(&ws, &c, &[Snowflake(DM)], &Default::default(), &Quiet)?;
    state.lock().map_err(|_| "lock")?.messages.remove(&10);
    let refresh = engine::fetch::FetchOptions {
        refresh: true,
        ..Default::default()
    };
    engine::fetch::fetch_channels(&ws, &c, &[Snowflake(DM)], &refresh, &Quiet)?;
    let gone = |id: u64| ws.index.absence(&format!("discord:message:{DM}:{id}"));
    assert!(gone(10)?.is_some());
    assert!(gone(20)?.is_none());
    Ok(())
}

/// A server error is a failed attempt, not proof that a file is gone; only
/// failures spread over time are. A rate limit proves nothing at all.
#[test]
fn server_errors_become_gone_only_after_repeated_attempts() -> R {
    let (_rt, server, state) = start()?;
    canned(
        &state,
        "/files/broken.png",
        502,
        json!({"message": "Invalid resource"}),
    )?;
    canned(
        &state,
        "/files/limited.png",
        429,
        json!({"message": "slow down"}),
    )?;
    {
        let mut st = state.lock().map_err(|_| "lock")?;
        for (id, f) in [(60, "broken"), (70, "limited")] {
            let url = format!("{}/files/{f}.png", st.base);
            st.messages.insert(id, message(id, FRIEND, f, Some(&url)));
        }
    }
    let dir = tempfile::tempdir()?;
    let ws = Workspace::open(&dir.path().join("a"))?;
    let c = client(&server, None)?;
    engine::discover::discover(&ws, &c, &Default::default(), &Quiet)?;
    engine::fetch::fetch_channels(&ws, &c, &[Snowflake(DM)], &Default::default(), &Quiet)?;
    let missing = |ws: &Workspace| -> Result<Vec<u64>, Box<dyn std::error::Error>> {
        let a = engine::audit::audit(ws)?;
        Ok(a.media_missing.iter().map(|m| m.0.0).collect())
    };
    assert_eq!(missing(&ws)?, vec![60, 70], "one failure proves nothing");
    engine::fetch::retry_media(&ws, &client(&server, None)?, &[Snowflake(DM)], &Quiet)?;
    assert_eq!(missing(&ws)?, vec![60, 70], "nor do two in a row");
    // The same failure was also seen two hours ago.
    let key = format!("blob:{}/files/broken.png?ex=aa&is=bb&hm=cc", server.uri());
    let env = ostrakon_format::envelope::Envelope::from_value(
        &ostrakon_discord::profile::DiscordNormalizer,
        "observation.absent",
        key,
        jiff::Timestamp::from_second(jiff::Timestamp::now().as_second() - 7200)?,
        json!({"method": "-", "route": "cdn"}),
        &json!({"event_id": "x", "reason": "download failed", "http_status": 502}),
    )?;
    let mut sink = ws.sink()?;
    sink.emit(env)?;
    sink.checkpoint()?;
    assert_eq!(missing(&ws)?, vec![70], "a rate limit never counts");
    let a = engine::audit::audit(&ws)?;
    assert_eq!(a.media_unavailable.len(), 1);
    assert!(a.media_unavailable[0].3.contains("HTTP 502 in 3 attempts"));
    Ok(())
}

fn package(dir: &std::path::Path, name: &str) -> R {
    let m = dir.join(name);
    std::fs::create_dir_all(&m)?;
    let mut index = serde_json::Map::new();
    for (id, kind) in [
        (DM, "DM"),
        (CLOSED_GROUP, "GROUP_DM"),
        (7001, "GROUP_DM"),
        (7002, "DM"),
        (8001, "GUILD_TEXT"),
        (8002, "PUBLIC_THREAD"),
    ] {
        index.insert(id.to_string(), json!("x"));
        std::fs::create_dir_all(m.join(format!("c{id}")))?;
        std::fs::write(
            m.join(format!("c{id}/channel.json")),
            json!({"id": id.to_string(), "type": kind}).to_string(),
        )?;
    }
    std::fs::write(m.join("index.json"), Value::Object(index).to_string())?;
    Ok(())
}

/// Importing a data package: either spelling of the directory works, server
/// channels are not requested, a refused conversation is recorded, and a
/// failed lookup keeps the import from counting as done. Resumes.
#[test]
fn package_import_records_refusals_and_resumes() -> R {
    let (_rt, server, state) = start()?;
    canned(
        &state,
        "/channels/7001",
        403,
        json!({"message": "Missing Access", "code": 50001}),
    )?;
    canned(&state, "/channels/7002", 500, json!({"message": "oops"}))?;
    let dir = tempfile::tempdir()?;
    let (upper, lower) = (dir.path().join("u"), dir.path().join("l"));
    package(&upper, "Messages")?;
    package(&lower, "messages")?;
    let ws = Workspace::open(&dir.path().join("a"))?;
    let c = client(&server, None)?;
    engine::discover::discover(&ws, &c, &Default::default(), &Quiet)?;
    let import = |limit, p: &std::path::Path| -> anyhow::Result<_> {
        let c = client(&server, limit).map_err(|e| anyhow::anyhow!("{e}"))?;
        engine::maintenance::import_package(&ws, &c, p, &Quiet)
    };
    assert!(import(Some(1), &upper).is_err(), "interrupted");
    let r = import(None, &upper)?;
    assert_eq!((r.conversations, r.server_channels), (4, 2));
    assert_eq!((r.refused.len(), r.failed), (1, 1));
    let a = engine::audit::audit(&ws)?;
    assert!(a.package_imported.is_none(), "one lookup is still open");
    assert_eq!(a.package_refused, vec![(Snowflake(7001), 403)]);
    assert!(ws.index.channel_view(Snowflake(CLOSED_GROUP))?.is_some());

    let dm = json!({"id": "7002", "type": 1, "last_message_id": null, "flags": 0, "recipients": [user(OLD, "o")]});
    canned(&state, "/channels/7002", 200, dm)?;
    let r = import(None, &upper)?;
    assert_eq!((r.discovered, r.failed), (1, 0));
    assert!(engine::audit::audit(&ws)?.package_imported.is_some());
    assert_eq!(requests(&state, "/channels/7001")?, 1, "not asked again");
    assert_eq!(requests(&state, &format!("/channels/{CLOSED_GROUP}"))?, 1);
    assert_eq!(requests(&state, "/channels/800")?, 0, "server channels");
    assert!(ws.index.unfinished_jobs()?.is_empty());
    assert_eq!(import(None, &lower)?.conversations, 4);
    assert!(import(None, dir.path()).is_err(), "not a package");
    Ok(())
}

/// Every known person without a DM was looked up, and the archive can prove
/// it. People learnt of later are reported until they are looked up too,
/// which needs no second search and repeats no lookup.
#[test]
fn people_found_later_need_a_dm_lookup() -> R {
    let (_rt, server, state) = start()?;
    let dir = tempfile::tempdir()?;
    let ws = Workspace::open(&dir.path().join("a"))?;
    let c = client(&server, None)?;
    engine::discover::discover(&ws, &c, &Default::default(), &Quiet)?;
    let both = ClosedDmOptions {
        lookup: true,
        search: true,
        ..Default::default()
    };
    engine::closed::find_closed_dms(&ws, &c, &both, &Quiet)?;
    {
        // 5001 wrote and left; 5002 is only mentioned.
        let mut st = state.lock().map_err(|_| "lock")?;
        let mut m = message(60, 5001, "bye", None);
        m["mentions"] = json!([user(5002, "added")]);
        st.messages.insert(60, m);
    }
    engine::fetch::fetch_channels(&ws, &c, &[Snowflake(DM)], &Default::default(), &Quiet)?;
    let a = engine::audit::audit(&ws)?;
    assert_eq!(a.dm_lookups_missing, vec![Snowflake(5001), Snowflake(5002)]);
    assert!(!a.complete());
    let lookup = ClosedDmOptions {
        lookup: true,
        ..Default::default()
    };
    engine::closed::find_closed_dms(&ws, &c, &lookup, &Quiet)?;
    let a = engine::audit::audit(&ws)?;
    assert!(a.dm_lookups_missing.is_empty());
    assert!(a.unfinished_jobs.is_empty(), "{:?}", a.unfinished_jobs);
    engine::closed::find_closed_dms(&ws, &c, &lookup, &Quiet)?;
    assert_eq!(requests(&state, "/users/@me/dms/5001")?, 1);
    assert_eq!(requests(&state, "/messages/search/tabs")?, 2, "one search");
    // The search returned message 80 of the DM, which paging never did.
    assert!(
        a.search_hits_missing
            .contains(&(Snowflake(DM), Snowflake(80))),
        "{:?}",
        a.search_hits_missing
    );
    Ok(())
}

/// A search response without results, or from an unfinished search index,
/// never counts as the end of the search.
#[test]
fn broken_search_response_is_not_the_end() -> R {
    for body in [
        json!({"tabs": {"messages": {"code": 0, "message": "error"}}}),
        json!({"doing_deep_historical_index": true, "tabs": {"messages": {"messages": [], "cursor": null}}}),
    ] {
        let (_rt, server, state) = start()?;
        canned(&state, "/users/@me/messages/search/tabs", 200, body)?;
        let dir = tempfile::tempdir()?;
        let ws = Workspace::open(&dir.path().join("a"))?;
        let c = client(&server, None)?;
        engine::discover::discover(&ws, &c, &Default::default(), &Quiet)?;
        let opts = ClosedDmOptions {
            lookup: true,
            search: true,
            ..Default::default()
        };
        assert!(engine::closed::find_closed_dms(&ws, &c, &opts, &Quiet).is_err());
        assert!(ws.index.meta("closed_dms_searched_at")?.is_none());
    }
    Ok(())
}

/// Who voted is captured and sealed with the poll; a poll whose voters were
/// not captured shows in the audit and is never deleted.
#[test]
fn poll_voters_are_captured_and_protect_the_poll() -> R {
    let (_rt, server, state) = start()?;
    {
        let mut st = state.lock().map_err(|_| "lock")?;
        let mut m = message(60, ME, "", None);
        m["poll"] = json!({"question": {"text": "?"}, "answers": [
                {"answer_id": 1, "poll_media": {"text": "a"}}, {"answer_id": 2, "poll_media": {"text": "b"}}],
            "expiry": null, "allow_multiselect": false, "layout_type": 1,
            "results": {"is_finalized": true, "answer_counts": [{"id": 1, "count": 1, "me_voted": false}]}});
        st.messages.insert(60, m);
    }
    let dir = tempfile::tempdir()?;
    let mut ws = Workspace::open(&dir.path().join("a"))?;
    let c = client(&server, None)?;
    engine::discover::discover(&ws, &c, &Default::default(), &Quiet)?;
    let opts = engine::fetch::FetchOptions {
        reactions: true,
        ..Default::default()
    };
    engine::fetch::fetch_channels(&ws, &c, &[Snowflake(DM)], &opts, &Quiet)?;
    let poll = Snowflake(60);
    ws.index.set_mark(&[poll], Mark::Archive, true)?;
    engine::commit::commit(&mut ws, "poll", &Quiet)?;
    // The fake refused (404): reported, and the message is protected.
    let a = engine::audit::audit(&ws)?;
    assert_eq!(
        a.reactors_missing,
        vec![(poll, "poll answer 1: voters not captured".to_owned())]
    );
    let plan = engine::delete::plan(&ws, &[poll], false)?;
    assert_eq!(plan.deletable().count(), 0);
    let row = ws.index.message(poll)?.ok_or("poll")?;
    assert!(engine::delete::archive_invariant(&ws, &row)?.is_err());

    let path = format!("/channels/{DM}/polls/60/answers/1");
    canned(
        &state,
        &path,
        200,
        json!({"users": [user(FRIEND, "friend")]}),
    )?;
    let refresh = engine::fetch::FetchOptions {
        refresh: true,
        ..opts
    };
    engine::fetch::fetch_channels(&ws, &c, &[Snowflake(DM)], &refresh, &Quiet)?;
    engine::commit::commit(&mut ws, "voters", &Quiet)?;
    assert!(engine::audit::audit(&ws)?.reactors_missing.is_empty());
    assert!(ws.index.gaps()?.is_empty(), "{:?}", ws.index.gaps()?);
    assert_eq!(requests(&state, "/polls/60/answers/2")?, 0, "no votes");
    let plan = engine::delete::plan(&ws, &[poll], false)?;
    assert_eq!(plan.deletable().count(), 1);
    Ok(())
}

/// A group DM's icon and a person's banner count as part of the capture.
#[test]
fn missing_pictures_are_reported() -> R {
    let (_rt, server, state) = start()?;
    let mut friend = user(FRIEND, "friend");
    friend["banner"] = json!("b1");
    canned(
        &state,
        &format!("/users/{FRIEND}/profile"),
        200,
        json!({"user": friend}),
    )?;
    let group =
        json!([{"id": "3300", "type": 3, "icon": "i1", "last_message_id": null, "recipients": []}]);
    canned(&state, "/users/@me/channels", 200, group)?;
    let dir = tempfile::tempdir()?;
    let ws = Workspace::open(&dir.path().join("a"))?;
    let c = client(&server, None)?;
    engine::discover::discover(&ws, &c, &Default::default(), &Quiet)?;
    // Store the profile without contacting the real CDN for the banner.
    let cap = engine::capturer(&ws, &c, ws.repo.blobs())?;
    let mut sink = ws.sink()?;
    cap.user_profile(Snowflake(FRIEND), &mut sink)?;
    sink.checkpoint()?;
    let a = engine::audit::audit(&ws)?;
    let want = [
        (Snowflake(FRIEND), "banner"),
        (Snowflake(3300), "group icon"),
    ];
    assert_eq!(a.pictures_missing, want);
    assert!(!a.complete());
    Ok(())
}

/// An archive restored without its index still knows whose it is.
#[test]
fn account_survives_losing_the_index() -> R {
    let (_rt, server, _state) = start()?;
    let dir = tempfile::tempdir()?;
    let root = dir.path().join("a");
    let mut ws = Workspace::open(&root)?;
    let c = client(&server, None)?;
    engine::discover::discover(&ws, &c, &Default::default(), &Quiet)?;
    engine::commit::commit(&mut ws, "context", &Quiet)?;
    drop(ws);
    for f in ["index.sqlite", "index.sqlite-wal", "index.sqlite-shm"] {
        let _ = std::fs::remove_file(root.join(f));
    }
    assert_eq!(Workspace::open(&root)?.me()?, Some(Snowflake(ME)));
    Ok(())
}

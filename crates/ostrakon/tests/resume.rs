//! Every long operation resumes after an interruption without redoing
//! finished work. Interruptions are simulated with a request budget: the
//! client refuses the next request, exactly like Ctrl-C or a dead network.

use ostrakon::engine;
use ostrakon::engine::Workspace;
use ostrakon_discord::Snowflake;
use ostrakon_discord::client::Client;
use ostrakon_discord::client::ClientConfig;
use ostrakon_discord::client::Pacing;
use ostrakon_discord::client::Token;
use ostrakon_index::Mark;
use serde_json::json;

type R = Result<(), Box<dyn std::error::Error>>;

mod common;
use common::*;

/// A client against the fake that stops after `limit` requests.
fn client(
    server: &wiremock::MockServer,
    limit: Option<u64>,
) -> Result<Client, Box<dyn std::error::Error>> {
    let mut cfg = ClientConfig::new(Token::new("test-token"));
    cfg.api_base = server.uri();
    cfg.pacing = Pacing::unpaced_for_tests();
    cfg.max_requests = limit;
    Ok(Client::new(cfg)?)
}

fn urls(
    state: &std::sync::Arc<std::sync::Mutex<State>>,
) -> Result<Vec<String>, Box<dyn std::error::Error>> {
    Ok(state.lock().map_err(|_| "lock")?.urls.clone())
}

fn count(urls: &[String], f: impl Fn(&str) -> bool) -> usize {
    urls.iter().filter(|u| f(u)).count()
}

fn no_jobs(ws: &Workspace) -> R {
    let jobs = ws.index.unfinished_jobs()?;
    assert!(jobs.is_empty(), "{jobs:?}");
    Ok(())
}

fn absent(ws: &Workspace, key: &str) -> Result<usize, Box<dyn std::error::Error>> {
    let n: i64 = ws.index.conn().query_row(
        "SELECT COUNT(*) FROM records WHERE type = 'observation.absent' AND key = ?1",
        [key],
        |r| r.get(0),
    )?;
    Ok(usize::try_from(n)?)
}

fn many_messages(state: &std::sync::Arc<std::sync::Mutex<State>>) -> R {
    let mut st = state.lock().map_err(|_| "lock")?;
    for id in 100..350u64 {
        let author = if id % 2 == 0 { ME } else { FRIEND };
        st.messages
            .insert(id, message(id, author, &format!("m{id}"), None));
    }
    Ok(())
}

fn no_media() -> engine::fetch::FetchOptions {
    engine::fetch::FetchOptions {
        fetch_media: false,
        ..Default::default()
    }
}

/// An interrupted backfill continues from the oldest page it reached.
#[test]
fn backfill_resumes() -> R {
    let (_rt, server, state) = start()?;
    many_messages(&state)?;
    let dir = tempfile::tempdir()?;
    let ws = Workspace::open(&dir.path().join("archive"))?;
    let q = Quiet;
    engine::discover::discover(&ws, &client(&server, None)?, &Default::default(), &q)?;
    let before = urls(&state)?.len();
    let r = engine::fetch::fetch_channels(
        &ws,
        &client(&server, Some(2))?,
        &[Snowflake(DM)],
        &no_media(),
        &q,
    );
    assert!(r.is_err(), "interrupted");
    engine::fetch::fetch_channels(
        &ws,
        &client(&server, None)?,
        &[Snowflake(DM)],
        &no_media(),
        &q,
    )?;
    let u = urls(&state)?[before..].to_vec();
    let pages: Vec<&String> = u
        .iter()
        .filter(|u| u.contains(&format!("/channels/{DM}/messages?")))
        .collect();
    let mut uniq = pages.clone();
    uniq.sort();
    uniq.dedup();
    assert_eq!(
        pages.len(),
        uniq.len(),
        "a page was fetched twice: {pages:?}"
    );
    assert_eq!(ws.index.stats()?.messages, 255);
    Ok(())
}

/// An interrupted refresh resumes at the page where it stopped, and still
/// detects deletions in the part it re-reads.
#[test]
fn refresh_resumes_and_detects_deletions() -> R {
    let (_rt, server, state) = start()?;
    many_messages(&state)?;
    let dir = tempfile::tempdir()?;
    let ws = Workspace::open(&dir.path().join("archive"))?;
    let q = Quiet;
    let c = client(&server, None)?;
    engine::discover::discover(&ws, &c, &Default::default(), &q)?;
    engine::fetch::fetch_channels(&ws, &c, &[Snowflake(DM)], &no_media(), &q)?;
    // Deleted on Discord since: 120 (third page) and 300 (first page).
    state.lock().map_err(|_| "lock")?.messages.remove(&120);
    state.lock().map_err(|_| "lock")?.messages.remove(&300);
    let refresh = engine::fetch::FetchOptions {
        refresh: true,
        ..no_media()
    };
    let before = urls(&state)?.len();
    let r = engine::fetch::fetch_channels(
        &ws,
        &client(&server, Some(2))?,
        &[Snowflake(DM)],
        &refresh,
        &q,
    );
    assert!(r.is_err(), "interrupted");
    assert_eq!(ws.index.unfinished_jobs()?.len(), 1);
    assert_eq!(absent(&ws, &format!("discord:message:{DM}:300"))?, 1);
    let mid = urls(&state)?.len();
    engine::fetch::fetch_channels(&ws, &client(&server, None)?, &[Snowflake(DM)], &refresh, &q)?;
    let all = urls(&state)?;
    let first = &all[before..mid];
    let second = &all[mid..];
    assert_eq!(first.len(), 2);
    // Only the last page (and the empty one that ends the list) is read; the
    // first two are not read again.
    assert_eq!(second.len(), 2, "{second:?}");
    assert!(second[0].contains("before=149"), "{second:?}");
    assert_eq!(absent(&ws, &format!("discord:message:{DM}:120"))?, 1);
    assert_eq!(absent(&ws, &format!("discord:message:{DM}:300"))?, 1);
    for id in [10u64, 50, 100, 148, 149, 249, 349] {
        assert_eq!(
            absent(&ws, &format!("discord:message:{DM}:{id}"))?,
            0,
            "{id}"
        );
    }
    no_jobs(&ws)?;
    Ok(())
}

/// Profiles already captured are not fetched again after an interruption.
#[test]
fn people_resume() -> R {
    let (_rt, server, state) = start()?;
    {
        let mut st = state.lock().map_err(|_| "lock")?;
        st.messages.insert(60, message(60, 2001, "a", None));
        st.messages.insert(70, message(70, 2002, "b", None));
    }
    let dir = tempfile::tempdir()?;
    let ws = Workspace::open(&dir.path().join("archive"))?;
    let q = Quiet;
    let c = client(&server, None)?;
    engine::discover::discover(&ws, &c, &Default::default(), &q)?;
    engine::fetch::fetch_channels(&ws, &c, &[Snowflake(DM)], &no_media(), &q)?;
    let before = urls(&state)?.len();
    assert!(engine::people::fetch_people(&ws, &client(&server, Some(2))?, &q).is_err());
    engine::people::fetch_people(&ws, &client(&server, None)?, &q)?;
    let u = urls(&state)?[before..].to_vec();
    assert_eq!(count(&u, |u| u.ends_with("/users/@me/notes")), 1, "{u:?}");
    for id in [FRIEND, 2001, 2002] {
        assert_eq!(
            count(&u, |u| u.starts_with(&format!("GET /users/{id}/profile"))),
            1,
            "{id}: {u:?}"
        );
    }
    no_jobs(&ws)?;
    Ok(())
}

/// The closed-DM search continues from its saved cursor; lookups are not
/// repeated; what the first run found is still reported.
#[test]
fn closed_dm_search_resumes() -> R {
    let (_rt, server, state) = start()?;
    let dir = tempfile::tempdir()?;
    let ws = Workspace::open(&dir.path().join("archive"))?;
    let q = Quiet;
    let c = client(&server, None)?;
    engine::discover::discover(&ws, &c, &Default::default(), &q)?;
    engine::fetch::fetch_channels(&ws, &c, &[Snowflake(DM)], &no_media(), &q)?;
    engine::people::fetch_people(&ws, &c, &q)?;
    let opts = engine::closed::ClosedDmOptions {
        lookup: true,
        search: true,
        max_search_pages: None,
        restart_search: false,
    };
    let before = urls(&state)?.len();
    // Lookup, search page 1, read the group found there; stop before page 2.
    assert!(engine::closed::find_closed_dms(&ws, &client(&server, Some(3))?, &opts, &q).is_err());
    assert!(ws.index.meta("closed_dms_searched_at")?.is_none());
    let r = engine::closed::find_closed_dms(&ws, &client(&server, None)?, &opts, &q)?;
    assert_eq!(r.found_by_lookup, vec![Snowflake(CLOSED_DM)]);
    assert_eq!(r.found_by_search, vec![Snowflake(CLOSED_GROUP)]);
    assert_eq!((r.search_pages, r.search_finished), (2, true));
    let u = urls(&state)?[before..].to_vec();
    assert_eq!(
        count(&u, |u| u.contains(&format!("/users/@me/dms/{OLD}"))),
        1
    );
    assert_eq!(
        count(&u, |u| u.ends_with(&format!("/channels/{CLOSED_GROUP}"))),
        1
    );
    let st = state.lock().map_err(|_| "lock")?;
    assert_eq!(st.search_bodies.len(), 2, "page 1 was not searched again");
    assert_eq!(
        st.search_bodies[1]["tabs"]["messages"]["cursor"],
        json!({"timestamp": "1", "type": "timestamp"})
    );
    drop(st);
    assert!(ws.index.meta("closed_dms_searched_at")?.is_some());
    no_jobs(&ws)?;
    Ok(())
}

/// A search interrupted before job progress existed (an older build) is
/// continued from the last page in the archive; a completed one is not.
#[test]
fn older_interrupted_search_is_adopted() -> R {
    let (_rt, server, state) = start()?;
    let dir = tempfile::tempdir()?;
    let ws = Workspace::open(&dir.path().join("archive"))?;
    let q = Quiet;
    let c = client(&server, None)?;
    engine::discover::discover(&ws, &c, &Default::default(), &q)?;
    let search_only = engine::closed::ClosedDmOptions {
        lookup: false,
        search: true,
        max_search_pages: None,
        restart_search: false,
    };
    assert!(
        engine::closed::find_closed_dms(&ws, &client(&server, Some(2))?, &search_only, &q).is_err()
    );
    // An older build kept no job progress.
    ws.index.jobs_discard_all()?;
    let r = engine::closed::find_closed_dms(&ws, &client(&server, None)?, &search_only, &q)?;
    assert!(r.search_finished);
    {
        let st = state.lock().map_err(|_| "lock")?;
        assert_eq!(st.search_bodies.len(), 2, "page 1 was searched again");
    }
    // Lookups still pending, so the job stays; finish it.
    let all = engine::closed::ClosedDmOptions {
        lookup: true,
        ..search_only
    };
    engine::closed::find_closed_dms(&ws, &client(&server, None)?, &all, &q)?;
    no_jobs(&ws)?;
    assert!(ws.index.meta("closed_dms_searched_at")?.is_some());
    // Completed: a new run starts from the first page.
    engine::closed::find_closed_dms(&ws, &client(&server, None)?, &all, &q)?;
    let st = state.lock().map_err(|_| "lock")?;
    assert!(
        st.search_bodies[2]["tabs"]["messages"]
            .get("cursor")
            .is_none()
    );
    Ok(())
}

/// Media retries skip messages already tried (including refused ones).
#[test]
fn media_retry_resumes() -> R {
    let (_rt, server, state) = start()?;
    {
        let mut st = state.lock().map_err(|_| "lock")?;
        let gone = format!("{}/files/gone.png", st.base);
        st.messages.insert(60, message(60, ME, "gone", Some(&gone)));
    }
    let dir = tempfile::tempdir()?;
    let ws = Workspace::open(&dir.path().join("archive"))?;
    let q = Quiet;
    let c = client(&server, None)?;
    engine::discover::discover(&ws, &c, &Default::default(), &q)?;
    engine::fetch::fetch_channels(&ws, &c, &[Snowflake(DM)], &no_media(), &q)?;
    let before = urls(&state)?.len();
    assert!(
        engine::fetch::retry_media(&ws, &client(&server, Some(1))?, &[Snowflake(DM)], &q).is_err()
    );
    let (n, failed) =
        engine::fetch::retry_media(&ws, &client(&server, None)?, &[Snowflake(DM)], &q)?;
    // 30 was downloaded before the interruption; only 60 is left.
    assert_eq!((n, failed), (1, 1));
    let u = urls(&state)?[before..].to_vec();
    assert_eq!(count(&u, |u| u.contains("/files/photo.png")), 1, "{u:?}");
    assert_eq!(count(&u, |u| u.contains("/files/gone.png")), 1, "{u:?}");
    no_jobs(&ws)?;
    Ok(())
}

/// A liveness check skips messages it already checked.
#[test]
fn liveness_check_resumes() -> R {
    let (_rt, server, state) = start()?;
    let dir = tempfile::tempdir()?;
    let ws = Workspace::open(&dir.path().join("archive"))?;
    let q = Quiet;
    let c = client(&server, None)?;
    engine::discover::discover(&ws, &c, &Default::default(), &q)?;
    engine::fetch::fetch_channels(&ws, &c, &[Snowflake(DM)], &no_media(), &q)?;
    let ids = [Snowflake(10), Snowflake(50)];
    let before = urls(&state)?.len();
    assert!(engine::live::check_live(&ws, &client(&server, Some(1))?, &ids, &q).is_err());
    let r = engine::live::check_live(&ws, &client(&server, None)?, &ids, &q)?;
    assert_eq!((r.live, r.checked_before, r.requests), (1, 1, 1));
    let u = urls(&state)?[before..].to_vec();
    assert_eq!(count(&u, |u| u.contains("around=10")), 1, "{u:?}");
    assert_eq!(count(&u, |u| u.contains("around=50")), 1, "{u:?}");
    no_jobs(&ws)?;
    Ok(())
}

/// Searching for your own messages continues from the saved position, and
/// media of hits found before the interruption is still fetched.
#[test]
fn own_message_search_resumes() -> R {
    let (_rt, server, state) = start()?;
    let dir = tempfile::tempdir()?;
    let ws = Workspace::open(&dir.path().join("archive"))?;
    let q = Quiet;
    engine::discover::discover(&ws, &client(&server, None)?, &Default::default(), &q)?;
    let opts = engine::fetch::FetchOptions::default();
    let scope = ostrakon_discord::capture::SearchScope::Channel(Snowflake(DM));
    let before = urls(&state)?.len();
    // Page 1 (50, 30) is found; the next request is refused.
    assert!(engine::fetch::fetch_mine(&ws, &client(&server, Some(1))?, scope, &opts, &q).is_err());
    let n = engine::fetch::fetch_mine(&ws, &client(&server, None)?, scope, &opts, &q)?;
    assert_eq!(n, 3);
    let u = urls(&state)?[before..].to_vec();
    let searches: Vec<&String> = u
        .iter()
        .filter(|u| u.contains("/messages/search"))
        .collect();
    assert_eq!(
        count(&u, |u| u.contains("/messages/search")
            && !u.contains("max_id")),
        1,
        "{searches:?}"
    );
    assert_eq!(count(&u, |u| u.contains("/files/photo.png")), 1, "{u:?}");
    assert!(ws.index.message(Snowflake(10))?.is_some());
    no_jobs(&ws)?;
    Ok(())
}

/// Deletion interrupted at every possible point eventually completes, and
/// no message is ever sent a second DELETE.
#[test]
fn deletion_survives_repeated_interruptions() -> R {
    let (_rt, server, state) = start()?;
    let dir = tempfile::tempdir()?;
    let mut ws = Workspace::open(&dir.path().join("archive"))?;
    let q = Quiet;
    let c = client(&server, None)?;
    engine::discover::discover(&ws, &c, &Default::default(), &q)?;
    engine::fetch::fetch_channels(&ws, &c, &[Snowflake(DM)], &Default::default(), &q)?;
    let all: Vec<Snowflake> = [10, 20, 30, 40, 50].into_iter().map(Snowflake).collect();
    ws.index.set_mark(&all, Mark::Archive, true)?;
    engine::commit::commit(&mut ws, "archive", &q)?;
    let mine = [Snowflake(10), Snowflake(30), Snowflake(50)];
    let mut finished = false;
    for limit in 1..200u64 {
        let plan = engine::delete::plan(&ws, &mine, false)?;
        if plan.deletable().count() == 0 {
            finished = true;
            break;
        }
        let _ = engine::delete::execute(&ws, &client(&server, Some(limit))?, &plan, &q);
    }
    assert!(finished, "deletion never completed");
    let st = state.lock().map_err(|_| "lock")?;
    let mut deletes = st.deletes.clone();
    deletes.sort();
    assert_eq!(deletes, vec![10, 30, 50]);
    let delete_requests = st.urls.iter().filter(|u| u.starts_with("DELETE")).count();
    assert_eq!(delete_requests, 3, "a message was sent a second DELETE");
    Ok(())
}

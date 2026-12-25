//! Find DMs and group DMs that are closed (not in your DM list) but still
//! exist: read-only lookups and the DM-wide search. A Discord data package
//! remains the authoritative list (it also names group DMs you left, which
//! the API no longer lets you read).

use std::collections::BTreeSet;

use ostrakon_discord::Snowflake;
use ostrakon_discord::capture::dm_lookup_key;
use ostrakon_discord::client::Client;

use super::Reporter;
use super::Workspace;

/// What to do.
#[derive(Debug, Clone, Default)]
pub struct ClosedDmOptions {
    /// Look up the DM with every known user who has no known DM.
    pub lookup: bool,
    /// Sweep the DM-wide search for your own messages.
    pub search: bool,
    /// Stop the search after this many pages (25 hits each).
    pub max_search_pages: Option<u32>,
    /// Start the search over instead of continuing an interrupted one.
    pub restart_search: bool,
}

/// What was found.
#[derive(Debug, Default)]
pub struct ClosedDmReport {
    /// Users looked up.
    pub looked_up: u64,
    /// New DM channels found by lookup.
    pub found_by_lookup: Vec<Snowflake>,
    /// Search pages read.
    pub search_pages: u32,
    /// Discord's total of matching messages, if sent.
    pub search_total: Option<u64>,
    /// Whether the search reached its last page.
    pub search_finished: bool,
    /// New DM / group DM channels found by search.
    pub found_by_search: Vec<Snowflake>,
}

fn ids(v: &serde_json::Value) -> Vec<Snowflake> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|x| x.as_str()?.parse::<u64>().ok().map(Snowflake))
        .collect()
}

fn id_strings(v: &[Snowflake]) -> serde_json::Value {
    v.iter().map(|s| s.to_string()).collect()
}

/// The position of a DM search interrupted before this tool saved job
/// progress: the cursor of the newest search response in the archive,
/// unless a completed search came after it.
fn adopt_interrupted_search(
    ws: &Workspace,
) -> anyhow::Result<Option<(serde_json::Value, Option<u64>, String)>> {
    let row = ws.index.newest_record_with_prefix(
        "discord.response",
        "discord:response:/users/@me/messages/search/tabs",
    )?;
    let Some((at, line)) = row else {
        return Ok(None);
    };
    if let Some(done) = ws.index.meta("closed_dms_searched_at")? {
        let done: jiff::Timestamp = done.parse()?;
        let at: jiff::Timestamp = at.parse()?;
        if done >= at {
            return Ok(None);
        }
    }
    let env = ostrakon_format::envelope::Envelope::from_line(&line)?;
    let data: serde_json::Value = serde_json::from_str(env.data.get())?;
    let t = &data["tabs"]["messages"];
    let cursor = t["cursor"].clone();
    if cursor.is_null() || cursor.as_object().is_some_and(|o| o.is_empty()) {
        return Ok(None);
    }
    Ok(Some((cursor, t["total_results"].as_u64(), at)))
}

/// Find closed DMs. Everything read is staged with provenance; nothing is
/// opened, created or changed on Discord. Resumable: finished lookups and
/// the search position are saved after every request, and an interrupted
/// run continues where it stopped.
pub fn find_closed_dms(
    ws: &Workspace,
    client: &Client,
    opts: &ClosedDmOptions,
    rep: &dyn Reporter,
) -> anyhow::Result<ClosedDmReport> {
    let me = ws
        .me()?
        .ok_or_else(|| anyhow::anyhow!("run `discover` first"))?;
    let cap = super::capturer(ws, client, ws.repo.blobs())?;
    let mut sink = ws.sink()?;
    let mut job = super::job::Job::open(ws, "find-closed-dms", &serde_json::Value::Null, rep)?;
    let mut st = job.state()?;
    if opts.restart_search {
        for k in [
            "cursor",
            "pages",
            "total",
            "search_finished",
            "found_by_search",
            "unreadable",
        ] {
            st[k] = serde_json::Value::Null;
        }
        job.save(&st)?;
    } else if !job.resumed
        && let Some((cursor, total, at)) = adopt_interrupted_search(ws)?
    {
        rep.log(format!(
            "continuing an interrupted DM search from its last page ({at}); --restart-search starts over"
        ));
        st["cursor"] = cursor;
        st["total"] = serde_json::json!(total);
        st["pages"] = serde_json::json!(0);
        job.save(&st)?;
    }
    let mut out = ClosedDmReport {
        found_by_lookup: ids(&st["found_by_lookup"]),
        found_by_search: ids(&st["found_by_search"]),
        search_pages: st["pages"]
            .as_u64()
            .and_then(|p| u32::try_from(p).ok())
            .unwrap_or(0),
        search_total: st["total"].as_u64(),
        search_finished: st["search_finished"].as_bool().unwrap_or(false),
        ..Default::default()
    };
    let known: BTreeSet<Snowflake> = ws.index.channels()?.iter().map(|c| c.id).collect();
    let mut lookups_finished = st["lookups_finished"].as_bool().unwrap_or(false);
    if opts.lookup && !lookups_finished {
        let partners = ws.index.dm_partners()?;
        let asked = ws
            .index
            .absences_with_prefix(dm_lookup_key(Some(me), Snowflake(0)).trim_end_matches('0'))?;
        let candidates: Vec<Snowflake> = ws
            .index
            .known_user_ids()?
            .into_iter()
            .filter(|u| *u != me && !partners.contains(u))
            // Asked before, and there was none: a DM opened since then is
            // in the DM list, so `discover` finds it.
            .filter(|u| !asked.contains_key(&u.to_string()))
            .collect();
        let total = candidates.len() as u64;
        let mut failed = 0u64;
        for (i, u) in candidates.into_iter().enumerate() {
            let item = format!("u:{u}");
            if job.is_done(&item) {
                continue;
            }
            match cap.dm_with(u, &mut sink) {
                Ok(found) => {
                    if let Some(c) = found
                        && !known.contains(&c.id)
                        && !out.found_by_lookup.contains(&c.id)
                    {
                        rep.log(format!("closed DM with {u}: channel {}", c.id));
                        out.found_by_lookup.push(c.id);
                    }
                    sink.checkpoint()?;
                    st["found_by_lookup"] = id_strings(&out.found_by_lookup);
                    job.save(&st)?;
                    job.mark([item])?;
                },
                Err(e) if !e.is_fatal() => {
                    failed += 1;
                    rep.log(format!("DM lookup for {u}: {e}"));
                },
                Err(e) => return Err(e.into()),
            }
            out.looked_up += 1;
            rep.progress("DM lookups", i as u64 + 1, Some(total));
        }
        if failed == 0 {
            lookups_finished = true;
            st["lookups_finished"] = serde_json::json!(true);
            job.save(&st)?;
        } else {
            rep.log(format!(
                "{failed} lookups failed; run again to retry only those"
            ));
        }
    }
    // Conversations that failed during this run are not retried right away.
    let mut failed_now: BTreeSet<Snowflake> = BTreeSet::new();
    if opts.search && !out.search_finished {
        let mut cursor = Some(st["cursor"].clone()).filter(|c| !c.is_null());
        let mut seen: BTreeSet<Snowflake> = out.found_by_search.iter().copied().collect();
        let mut pages_now = 0u32;
        if out.search_pages > 0 {
            rep.log(format!(
                "continuing the DM search after page {}",
                out.search_pages
            ));
        }
        loop {
            if opts.max_search_pages.is_some_and(|m| pages_now >= m) {
                break;
            }
            let (channels, next, total) = cap.search_dms_page(me, cursor.as_ref(), &mut sink)?;
            pages_now += 1;
            out.search_pages += 1;
            out.search_total = total.or(out.search_total);
            for c in channels {
                let new =
                    !known.contains(&c) && !out.found_by_lookup.contains(&c) && seen.insert(c);
                if new {
                    match cap.channel(c, &mut sink) {
                        Ok(_) => {
                            rep.log(format!("closed conversation found by search: {c}"));
                            out.found_by_search.push(c);
                        },
                        Err(e) if !e.is_fatal() => {
                            // Not recorded as found: a resumed run would not
                            // see this page again, so keep it findable.
                            seen.remove(&c);
                            failed_now.insert(c);
                            rep.log(format!("channel {c}: {e}"));
                            st["unreadable"] = {
                                let mut u = ids(&st["unreadable"]);
                                if !u.contains(&c) {
                                    u.push(c);
                                }
                                id_strings(&u)
                            };
                        },
                        Err(e) => return Err(e.into()),
                    }
                }
            }
            sink.checkpoint()?;
            match next {
                Some(n) => cursor = Some(n),
                None => out.search_finished = true,
            }
            st["cursor"] = cursor.clone().unwrap_or(serde_json::Value::Null);
            st["pages"] = serde_json::json!(out.search_pages);
            st["total"] = serde_json::json!(out.search_total);
            st["search_finished"] = serde_json::json!(out.search_finished);
            st["found_by_search"] = id_strings(&out.found_by_search);
            job.save(&st)?;
            rep.progress("DM search pages", u64::from(out.search_pages), None);
            if out.search_finished {
                break;
            }
        }
    }
    let mut unreadable = Vec::new();
    for c in ids(&st["unreadable"]) {
        if out.found_by_search.contains(&c) {
            continue;
        }
        if failed_now.contains(&c) {
            unreadable.push(c);
            continue;
        }
        match cap.channel(c, &mut sink) {
            Ok(_) => {
                rep.log(format!("closed conversation found by search: {c}"));
                out.found_by_search.push(c);
            },
            Err(e) if !e.is_fatal() => {
                rep.log(format!("channel {c}: {e}"));
                unreadable.push(c);
            },
            Err(e) => return Err(e.into()),
        }
    }
    sink.checkpoint()?;
    st["unreadable"] = id_strings(&unreadable);
    st["found_by_search"] = id_strings(&out.found_by_search);
    job.save(&st)?;
    if !unreadable.is_empty() {
        rep.log(format!(
            "{} conversations found by search could not be read yet: {}",
            unreadable.len(),
            unreadable
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    // A search skipped on purpose still counts if an earlier run finished it
    // (e.g. looking up only the people found since).
    let searched = out.search_finished
        || (!opts.search
            && st["pages"].is_null()
            && ws.index.meta("closed_dms_searched_at")?.is_some());
    if lookups_finished && searched && unreadable.is_empty() {
        ws.index.set_meta(
            "closed_dms_searched_at",
            &jiff::Timestamp::now().to_string(),
        )?;
        job.finish()?;
    }
    Ok(out)
}

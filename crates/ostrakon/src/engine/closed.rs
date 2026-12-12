//! Find DMs and group DMs that are closed (not in your DM list) but still
//! exist: read-only lookups and the DM-wide search. A Discord data package
//! remains the authoritative list (it also names group DMs you left, which
//! the API no longer lets you read).

use std::collections::BTreeSet;

use ostrakon_discord::Snowflake;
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

/// Find closed DMs. Everything read is staged with provenance; nothing is
/// opened, created or changed on Discord.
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
    let mut out = ClosedDmReport::default();
    let known: BTreeSet<Snowflake> = ws.index.channels()?.iter().map(|c| c.id).collect();
    if opts.lookup {
        let partners = ws.index.dm_partners()?;
        let candidates: Vec<Snowflake> = ws
            .index
            .known_user_ids()?
            .into_iter()
            .filter(|u| *u != me && !partners.contains(u))
            .collect();
        let total = candidates.len() as u64;
        for (i, u) in candidates.into_iter().enumerate() {
            match cap.dm_with(u, &mut sink) {
                Ok(Some(c)) if !known.contains(&c.id) => {
                    rep.log(format!("closed DM with {u}: channel {}", c.id));
                    out.found_by_lookup.push(c.id);
                },
                Ok(_) => {},
                Err(e) if !e.is_fatal() => rep.log(format!("DM lookup for {u}: {e}")),
                Err(e) => return Err(e.into()),
            }
            out.looked_up += 1;
            sink.checkpoint()?;
            rep.progress("DM lookups", i as u64 + 1, Some(total));
        }
    }
    if opts.search {
        let mut cursor = None;
        let mut seen: BTreeSet<Snowflake> = BTreeSet::new();
        loop {
            if opts.max_search_pages.is_some_and(|m| out.search_pages >= m) {
                break;
            }
            let (channels, next, total) = cap.search_dms_page(me, cursor.as_ref(), &mut sink)?;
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
                        Err(e) if !e.is_fatal() => rep.log(format!("channel {c}: {e}")),
                        Err(e) => return Err(e.into()),
                    }
                }
            }
            sink.checkpoint()?;
            rep.progress("DM search pages", u64::from(out.search_pages), None);
            match next {
                Some(n) => cursor = Some(n),
                None => {
                    out.search_finished = true;
                    break;
                },
            }
        }
    }
    if opts.lookup && opts.search && out.search_finished {
        ws.index.set_meta(
            "closed_dms_searched_at",
            &jiff::Timestamp::now().to_string(),
        )?;
    }
    Ok(out)
}

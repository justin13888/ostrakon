//! Capture the people you talk to: profiles, avatars, banners.

use ostrakon_discord::client::Client;
use ostrakon_discord::model::view::UserView;

use super::Reporter;
use super::Workspace;

/// Fetch profile + assets for every friend / DM partner / group-DM member.
pub fn fetch_people(ws: &Workspace, client: &Client, rep: &dyn Reporter) -> anyhow::Result<u64> {
    let cap = super::capturer(ws, client, ws.repo.blobs())?;
    let people = ws.index.people()?;
    let me = ws.me()?;
    let mut sink = ws.sink()?;
    match cap.notes(&mut sink) {
        Ok(true) => rep.log("notes captured".into()),
        Ok(false) => rep.log("notes unavailable".into()),
        Err(e) if !e.is_fatal() => rep.log(format!("notes: {e}")),
        Err(e) => return Err(e.into()),
    }
    sink.checkpoint()?;
    let total = people.len() as u64;
    let mut n = 0;
    for (i, id) in people.into_iter().enumerate() {
        if Some(id) == me {
            continue;
        }
        match cap.user_profile(id, &mut sink) {
            Ok(true) => n += 1,
            Ok(false) => rep.log(format!("profile of {id} unavailable")),
            Err(e) if !e.is_fatal() => rep.log(format!("profile of {id}: {e}")),
            Err(e) => return Err(e.into()),
        }
        if let Some(env) = ws.index.latest(
            "discord.user_profile",
            &ostrakon_discord::capture::user_profile_key(me, id),
        )? && let Ok(v) = serde_json::from_str::<serde_json::Value>(env.data.get())
            && let Some(u) = v
                .get("user")
                .and_then(|u| serde_json::from_value::<UserView>(u.clone()).ok())
        {
            for w in cap.user_assets(&u, &mut sink)? {
                rep.log(format!("  warning: {w}"));
            }
        }
        sink.checkpoint()?;
        rep.progress("people", i as u64 + 1, Some(total));
    }
    Ok(n)
}

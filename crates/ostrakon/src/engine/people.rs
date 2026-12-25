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
    let mut job = super::job::Job::open(ws, "people", &serde_json::Value::Null, rep)?;
    let mut failed = 0u64;
    if !job.is_done("notes") {
        let asked = match cap.notes(&mut sink) {
            Ok(true) => {
                rep.log("notes captured".into());
                true
            },
            Ok(false) => {
                rep.log("notes unavailable".into());
                true
            },
            Err(e) if !e.is_fatal() => {
                rep.log(format!("notes: {e}"));
                false
            },
            Err(e) => return Err(e.into()),
        };
        sink.checkpoint()?;
        if asked {
            job.mark(["notes".to_string()])?;
        } else {
            failed += 1;
        }
    }
    let total = people.len() as u64;
    let mut n = 0;
    for (i, id) in people.into_iter().enumerate() {
        if Some(id) == me || job.is_done(&format!("u:{id}")) {
            continue;
        }
        let mut ok = true;
        match cap.user_profile(id, &mut sink) {
            Ok(None) => n += 1,
            Ok(Some(status)) => {
                rep.log(format!("profile of {id} unavailable (HTTP {status})"));
                // Looked for and refused: recorded, so an audit can tell
                // "unavailable" from "never fetched".
                let env = cap.authored(
                    "observation.absent",
                    ostrakon_discord::capture::user_profile_key(me, id),
                    "/users/{user_id}/profile",
                    &serde_json::json!({"event_id": ulid::Ulid::generate().to_string(), "reason": "profile unavailable", "http_status": status}),
                )?;
                ostrakon_discord::capture::Sink::emit(&mut sink, env)?;
            },
            Err(e) if !e.is_fatal() => {
                ok = false;
                rep.log(format!("profile of {id}: {e}"));
            },
            Err(e) => return Err(e.into()),
        }
        // The profile's user object; without a profile, the user as last
        // seen in a message or channel (avatar and banner hashes).
        let from_profile = ws
            .index
            .latest(
                "discord.user_profile",
                &ostrakon_discord::capture::user_profile_key(me, id),
            )?
            .and_then(|env| serde_json::from_str::<serde_json::Value>(env.data.get()).ok())
            .and_then(|v| {
                v.get("user")
                    .and_then(|u| serde_json::from_value::<UserView>(u.clone()).ok())
            });
        let user = match from_profile {
            Some(u) => Some(u),
            None => ws.index.person(id)?.and_then(|p| {
                serde_json::from_value::<UserView>(serde_json::json!({
                    "id": id.to_string(), "avatar": p.avatar_hash, "banner": p.banner_hash
                }))
                .ok()
            }),
        };
        if let Some(u) = user {
            for w in cap.user_assets(&u, &mut sink)? {
                rep.log(format!("  warning: {w}"));
            }
        }
        sink.checkpoint()?;
        if ok {
            job.mark([format!("u:{id}")])?;
        } else {
            failed += 1;
        }
        rep.progress("people", i as u64 + 1, Some(total));
    }
    if failed == 0 {
        job.finish()?;
    } else {
        rep.log(format!(
            "{failed} requests failed; run `people` again to retry only those"
        ));
    }
    Ok(n)
}

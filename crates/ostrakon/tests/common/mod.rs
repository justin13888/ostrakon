//! Shared stateful fake Discord for integration tests.
#![allow(dead_code, missing_docs)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::Mutex;

use ostrakon::engine::Reporter;
use serde_json::Value;
use serde_json::json;
use wiremock::Mock;
use wiremock::MockServer;
use wiremock::Request;
use wiremock::Respond;
use wiremock::ResponseTemplate;
use wiremock::matchers::any;

pub const ME: u64 = 1000;
pub const FRIEND: u64 = 2000;
pub const DM: u64 = 3000;

pub struct Quiet;
impl Reporter for Quiet {
    fn log(&self, _msg: String) {}
    fn progress(&self, _label: &str, _done: u64, _total: Option<u64>) {}
}

#[derive(Default)]
pub struct State {
    pub base: String,
    pub messages: BTreeMap<u64, Value>,
    pub deletes: Vec<u64>,
    /// Messages that appear the moment the first DELETE arrives (a reply
    /// racing with deletion).
    pub on_delete: Vec<(u64, Value)>,
}

/// A reply from `author` to message `to`.
pub fn reply(id: u64, author: u64, content: &str, to: u64) -> Value {
    let mut m = message(id, author, content, None);
    m["type"] = json!(19);
    m["message_reference"] =
        json!({"type": 0, "channel_id": DM.to_string(), "message_id": to.to_string()});
    m["referenced_message"] = Value::Null;
    m
}

pub fn user(id: u64, name: &str) -> Value {
    json!({"id": id.to_string(), "username": name, "discriminator": "0", "global_name": name, "avatar": null, "public_flags": 0})
}

pub fn message(id: u64, author: u64, content: &str, attachment: Option<&str>) -> Value {
    let attachments = match attachment {
        Some(url) => {
            json!([{"id": (id + 1).to_string(), "filename": "photo.png", "size": 9, "url": format!("{url}?ex=aa&is=bb&hm=cc"),
            "proxy_url": format!("{url}?ex=aa&is=bb&hm=cc"), "content_type": "image/png", "width": 1, "height": 1}])
        },
        None => json!([]),
    };
    json!({
        "id": id.to_string(), "channel_id": DM.to_string(), "type": 0,
        "author": user(author, if author == ME { "me" } else { "friend" }),
        "content": content, "timestamp": "2026-01-01T00:00:00.000000+00:00", "edited_timestamp": null,
        "tts": false, "mention_everyone": false, "mentions": [], "mention_roles": [], "attachments": attachments,
        "embeds": [], "pinned": false, "flags": 0, "components": []
    })
}

#[derive(Clone)]
pub struct Fake(pub Arc<Mutex<State>>);

impl Respond for Fake {
    fn respond(&self, req: &Request) -> ResponseTemplate {
        let Ok(mut st) = self.0.lock() else {
            return ResponseTemplate::new(500);
        };
        let path = req.url.path().to_owned();
        let q: BTreeMap<String, String> = req
            .url
            .query_pairs()
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        let ok = |v: Value| ResponseTemplate::new(200).set_body_json(v);
        if req.method.as_str() == "DELETE" {
            let id: u64 = path
                .rsplit('/')
                .next()
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
            for (k, v) in std::mem::take(&mut st.on_delete) {
                st.messages.insert(k, v);
            }
            return match st.messages.remove(&id) {
                Some(_) => {
                    st.deletes.push(id);
                    ResponseTemplate::new(204)
                },
                None => ResponseTemplate::new(404)
                    .set_body_json(json!({"message": "Unknown Message", "code": 10008})),
            };
        }
        match path.as_str() {
            "/users/@me" => ok(user(ME, "me")),
            "/users/@me/channels" => ok(
                json!([{"id": DM.to_string(), "type": 1, "last_message_id": null, "flags": 0,
                "recipients": [user(FRIEND, "friend")]}]),
            ),
            "/users/@me/relationships" => ok(
                json!([{"id": FRIEND.to_string(), "type": 1, "user": user(FRIEND, "friend"), "nickname": "Buddy",
                "since": "2020-01-01T00:00:00+00:00"}]),
            ),
            "/users/@me/guilds" => ok(json!([])),
            "/users/@me/notes" => ok(json!({FRIEND.to_string(): "met at uni"})),
            p if p == format!("/users/{FRIEND}/profile") => ok(json!({
                "user": user(FRIEND, "friend"),
                "user_profile": {"bio": "hello from my bio", "pronouns": "they/them"},
                "connected_accounts": [{"type": "github", "id": "9", "name": "friendgh", "verified": true}],
                "mutual_guilds": [], "mutual_friends": [], "legacy_username": "friend#0001"
            })),
            "/files/photo.png" => {
                ResponseTemplate::new(200).set_body_raw(b"PNGBYTES!".to_vec(), "image/png")
            },
            p if p == format!("/channels/{DM}/messages") => {
                let limit: usize = q.get("limit").and_then(|l| l.parse().ok()).unwrap_or(50);
                let mut list: Vec<(u64, Value)> =
                    st.messages.iter().map(|(k, v)| (*k, v.clone())).collect();
                let page: Vec<Value> =
                    if let Some(a) = q.get("around").and_then(|s| s.parse::<u64>().ok()) {
                        let mut v: Vec<(u64, Value)> = list.clone();
                        v.sort_by_key(|(id, _)| id.abs_diff(a));
                        v.into_iter().take(limit).map(|(_, m)| m).collect()
                    } else if let Some(a) = q.get("after").and_then(|s| s.parse::<u64>().ok()) {
                        list.retain(|(id, _)| *id > a);
                        list.into_iter().take(limit).rev().map(|(_, m)| m).collect()
                    } else {
                        if let Some(b) = q.get("before").and_then(|s| s.parse::<u64>().ok()) {
                            list.retain(|(id, _)| *id < b);
                        }
                        list.into_iter().rev().take(limit).map(|(_, m)| m).collect()
                    };
                ok(Value::Array(page))
            },
            _ => ResponseTemplate::new(404)
                .set_body_json(json!({"message": "404: Not Found", "code": 0})),
        }
    }
}

/// Start a fake Discord seeded with five DM messages (one with a photo).
/// A running fake: runtime (keep alive), server, shared state.
pub type Started = (tokio::runtime::Runtime, MockServer, Arc<Mutex<State>>);

pub fn start() -> Result<Started, Box<dyn std::error::Error>> {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()?;
    let server = rt.block_on(MockServer::start());
    let state = Arc::new(Mutex::new(State {
        base: server.uri(),
        ..Default::default()
    }));
    {
        let mut st = state.lock().map_err(|_| "lock")?;
        let photo = format!("{}/files/photo.png", st.base);
        st.messages
            .insert(10, message(10, ME, "hello from me", None));
        st.messages
            .insert(20, message(20, FRIEND, "hi from friend", None));
        st.messages
            .insert(30, message(30, ME, "my photo", Some(&photo)));
        st.messages
            .insert(40, message(40, FRIEND, "nice photo", None));
        st.messages.insert(50, message(50, ME, "bye", None));
    }
    rt.block_on(
        Mock::given(any())
            .respond_with(Fake(state.clone()))
            .mount(&server),
    );
    Ok((rt, server, state))
}

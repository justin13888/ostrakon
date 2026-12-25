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
/// A friend-of-friend with a closed DM (known only as a mutual friend).
pub const OLD: u64 = 4000;
/// The closed DM with OLD.
pub const CLOSED_DM: u64 = 3100;
/// A closed group DM, findable only through the DM-wide search.
pub const CLOSED_GROUP: u64 = 3200;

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
    /// Reactor-list requests seen: (emoji path segment, type).
    pub reaction_requests: Vec<(String, String)>,
    /// Every request: (method, path).
    pub requests: Vec<(String, String)>,
    /// DM-search request bodies.
    pub search_bodies: Vec<Value>,
    /// Every request: method, path and query.
    pub urls: Vec<String>,
    /// Canned answers by path (status, body), checked first.
    pub canned: BTreeMap<String, (u16, Value)>,
    /// Never return more messages than this in a page, whatever was asked.
    pub page_cap: Option<usize>,
}

/// Reactions for a message: 👍 (2 normal), custom :party: (1 normal + 1
/// super), 🔥 (1 normal, whose reactor list is forbidden).
pub fn reactions() -> Value {
    let r = |emoji: Value, normal: u64, burst: u64| {
        json!({"emoji": emoji, "count": normal + burst, "count_details": {"burst": burst, "normal": normal},
               "burst_colors": [], "me_burst": false, "burst_me": false, "me": true, "burst_count": burst})
    };
    json!([
        r(json!({"id": null, "name": "👍"}), 2, 0),
        r(json!({"id": "77", "name": "party"}), 1, 1),
        r(json!({"id": null, "name": "🔥"}), 1, 0),
    ])
}

/// Collects log lines.
#[derive(Default)]
pub struct Collect(pub Mutex<Vec<String>>);
impl Reporter for Collect {
    fn log(&self, msg: String) {
        if let Ok(mut v) = self.0.lock() {
            v.push(msg);
        }
    }
    fn progress(&self, _label: &str, _done: u64, _total: Option<u64>) {}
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
        st.requests
            .push((req.method.as_str().to_owned(), path.clone()));
        let url = match req.url.query() {
            Some(q) => format!("{} {path}?{q}", req.method.as_str()),
            None => format!("{} {path}", req.method.as_str()),
        };
        st.urls.push(url);
        if let Some((status, body)) = st.canned.get(&path) {
            return ResponseTemplate::new(*status).set_body_json(body.clone());
        }
        if path == format!("/channels/{DM}/messages/search") {
            // Own messages, newest first, two per page, at or below max_id.
            let max: u64 = q
                .get("max_id")
                .and_then(|s| s.parse().ok())
                .unwrap_or(u64::MAX);
            let mine: Vec<Value> = st
                .messages
                .iter()
                .rev()
                .filter(|(id, m)| {
                    **id <= max && m["author"]["id"].as_str() == Some(ME.to_string().as_str())
                })
                .take(2)
                .map(|(_, m)| json!([m]))
                .collect();
            return ok(json!({"messages": mine, "total_results": 3, "threads": []}));
        }
        if req.method.as_str() == "POST" && path == "/users/@me/messages/search/tabs" {
            let body: Value = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
            let first = body["tabs"]["messages"].get("cursor").is_none();
            st.search_bodies.push(body);
            return ok(if first {
                json!({"analytics_id": "a", "doing_deep_historical_index": false, "tabs": {"messages": {
                    "messages": [[{"id": "70", "channel_id": CLOSED_GROUP.to_string(), "type": 0, "content": "old group"}]],
                    "channels": [{"id": CLOSED_GROUP.to_string(), "type": 3}],
                    "cursor": {"timestamp": "1", "type": "timestamp"}, "total_results": 2, "time_spent_ms": 1}}})
            } else {
                json!({"analytics_id": "a", "doing_deep_historical_index": false, "tabs": {"messages": {
                    "messages": [[{"id": "80", "channel_id": DM.to_string(), "type": 0, "content": "x"}]],
                    "channels": [], "cursor": null, "total_results": 2, "time_spent_ms": 1}}})
            });
        }
        if path == "/attachments/refresh-urls" {
            // Nothing can be re-signed: the files really are gone.
            return ok(json!({"refreshed_urls": []}));
        }
        if let Some(u) = path.strip_prefix("/users/@me/dms/") {
            return if u == OLD.to_string() {
                ok(
                    json!({"id": CLOSED_DM.to_string(), "type": 1, "last_message_id": null, "flags": 0,
                          "recipients": [user(OLD, "oldfriend")]}),
                )
            } else if u == FRIEND.to_string() {
                ok(
                    json!({"id": DM.to_string(), "type": 1, "last_message_id": null, "flags": 0,
                          "recipients": [user(FRIEND, "friend")]}),
                )
            } else {
                ResponseTemplate::new(404)
                    .set_body_json(json!({"message": "Unknown Channel", "code": 10003}))
            };
        }
        if path == format!("/channels/{CLOSED_GROUP}") {
            return ok(
                json!({"id": CLOSED_GROUP.to_string(), "type": 3, "last_message_id": null, "flags": 0,
                             "name": "old group", "owner_id": FRIEND.to_string(),
                             "recipients": [user(FRIEND, "friend")]}),
            );
        }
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
        if let Some((_, seg)) = path.split_once("/reactions/") {
            let ty = q.get("type").cloned().unwrap_or_default();
            st.reaction_requests.push((seg.to_owned(), ty.clone()));
            return match (seg, ty.as_str()) {
                ("%F0%9F%91%8D", "0") => ok(json!([user(ME, "me"), user(FRIEND, "friend")])),
                ("party:77", "0") => ok(json!([user(FRIEND, "friend")])),
                ("party:77", "1") => ok(json!([user(ME, "me")])),
                ("%F0%9F%94%A5", _) => ResponseTemplate::new(403)
                    .set_body_json(json!({"message": "Missing Access", "code": 50001})),
                _ => ok(json!([])),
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
                "mutual_guilds": [], "mutual_friends": [user(OLD, "oldfriend")], "legacy_username": "friend#0001"
            })),
            "/files/photo.png" => {
                ResponseTemplate::new(200).set_body_raw(b"PNGBYTES!".to_vec(), "image/png")
            },
            p if p == format!("/channels/{DM}/messages") => {
                let limit: usize = q.get("limit").and_then(|l| l.parse().ok()).unwrap_or(50);
                let limit = limit.min(st.page_cap.unwrap_or(100));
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

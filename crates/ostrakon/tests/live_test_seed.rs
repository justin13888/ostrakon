//! The live-test seeder posts exactly the limited, marked set into DMs only.

use ostrakon::engine::Reporter;
use ostrakon::engine::live_test;
use ostrakon_discord::Snowflake;
use ostrakon_discord::client::Client;
use ostrakon_discord::client::ClientConfig;
use ostrakon_discord::client::Pacing;
use ostrakon_discord::client::Token;
use serde_json::json;
use wiremock::Mock;
use wiremock::MockServer;
use wiremock::ResponseTemplate;
use wiremock::matchers::method;
use wiremock::matchers::path;
use wiremock::matchers::path_regex;

type R = Result<(), Box<dyn std::error::Error>>;

struct Quiet;
impl Reporter for Quiet {
    fn log(&self, _: String) {}
    fn progress(&self, _: &str, _: u64, _: Option<u64>) {}
}

fn user(id: &str) -> serde_json::Value {
    json!({"id": id, "username": "u", "discriminator": "0"})
}

fn setup(
    kind: u8,
) -> Result<(tokio::runtime::Runtime, MockServer, Client), Box<dyn std::error::Error>> {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()?;
    let server = rt.block_on(MockServer::start());
    let msg = json!({"id": "500", "channel_id": "9", "type": 0, "content": "x", "timestamp": "2026-01-01T00:00:00+00:00", "author": user("1")});
    let friend_msg = json!({"id": "400", "channel_id": "9", "type": 0, "content": "hi", "timestamp": "2026-01-01T00:00:00+00:00", "author": user("2")});
    rt.block_on(async {
        Mock::given(method("GET"))
            .and(path("/users/@me"))
            .respond_with(ResponseTemplate::new(200).set_body_json(user("1")))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/channels/9"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"id": "9", "type": kind})),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/channels/9/messages"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([friend_msg])))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/channels/9/messages"))
            .respond_with(ResponseTemplate::new(200).set_body_json(&msg))
            .mount(&server)
            .await;
        Mock::given(method("PATCH"))
            .and(path("/channels/9/messages/500"))
            .respond_with(ResponseTemplate::new(200).set_body_json(&msg))
            .mount(&server)
            .await;
        Mock::given(method("PUT"))
            .and(path_regex("^/channels/9/messages/500/reactions/.+/@me$"))
            .respond_with(ResponseTemplate::new(204))
            .mount(&server)
            .await;
    });
    let mut cfg = ClientConfig::new(Token::new("tok"));
    cfg.api_base = server.uri();
    cfg.pacing = Pacing::unpaced_for_tests();
    let client = Client::new(cfg)?;
    Ok((rt, server, client))
}

#[test]
fn posts_exactly_the_marked_set_into_a_dm() -> R {
    let (rt, server, client) = setup(1)?;
    let r = live_test::seed(&client, Snowflake(9), &Quiet)?;
    assert_eq!(r.messages.len(), 5);
    let reqs = rt.block_on(server.received_requests()).unwrap_or_default();
    let writes: Vec<_> = reqs.iter().filter(|r| r.method.as_str() != "GET").collect();
    assert_eq!(writes.len(), 7, "5 posts + 1 edit + 1 reaction");
    let bodies: Vec<String> = writes
        .iter()
        .map(|r| String::from_utf8_lossy(&r.body).into_owned())
        .collect();
    for b in bodies.iter().filter(|b| !b.is_empty()) {
        assert!(b.contains(live_test::MARKER), "unmarked write: {b}");
    }
    assert_eq!(
        bodies
            .iter()
            .filter(|b| b.contains("filename=\"ostrakon-test."))
            .count(),
        2
    );
    assert!(
        bodies
            .iter()
            .any(|b| b.contains("\"message_id\":\"400\"") && b.contains("\"replied_user\":false"))
    );
    Ok(())
}

#[test]
fn refuses_guild_channels() -> R {
    let (rt, server, client) = setup(0)?;
    assert!(live_test::seed(&client, Snowflake(9), &Quiet).is_err());
    let reqs = rt.block_on(server.received_requests()).unwrap_or_default();
    assert!(reqs.iter().all(|r| r.method.as_str() == "GET"));
    Ok(())
}

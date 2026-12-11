//! Client behaviour against a fake Discord.

use std::time::Duration;
use std::time::Instant;

use ostrakon_discord::client::Class;
use ostrakon_discord::client::Client;
use ostrakon_discord::client::ClientConfig;
use ostrakon_discord::client::ClientError;
use ostrakon_discord::client::Pacing;
use ostrakon_discord::client::Token;
use reqwest::Method;
use wiremock::Mock;
use wiremock::MockServer;
use wiremock::ResponseTemplate;
use wiremock::matchers::header;
use wiremock::matchers::method;
use wiremock::matchers::path;

type R = Result<(), Box<dyn std::error::Error>>;

struct Fake {
    rt: tokio::runtime::Runtime,
    server: MockServer,
}

impl Fake {
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()?;
        let server = rt.block_on(MockServer::start());
        Ok(Self { rt, server })
    }
    fn mount(&self, m: Mock) {
        self.rt.block_on(m.mount(&self.server));
    }
    fn client(&self) -> Result<Client, ClientError> {
        let mut cfg = ClientConfig::new(Token::new("tok"));
        cfg.api_base = self.server.uri();
        cfg.pacing = Pacing::unpaced_for_tests();
        cfg.max_retries = 3;
        Client::new(cfg)
    }
    fn hits(&self, p: &str) -> usize {
        self.rt
            .block_on(self.server.received_requests())
            .unwrap_or_default()
            .iter()
            .filter(|r| r.url.path() == p)
            .count()
    }
}

fn get(c: &Client, p: &str) -> Result<ostrakon_discord::client::ApiResponse, ClientError> {
    c.api(Method::GET, p, p, Class::Read, None)
}

#[test]
fn sends_token_and_honours_429_retry_after() -> R {
    let f = Fake::new()?;
    f.mount(
        Mock::given(method("GET"))
            .and(path("/x"))
            .and(header("authorization", "tok"))
            .respond_with(ResponseTemplate::new(429).set_body_json(
                serde_json::json!({"message":"slow","retry_after":0.3,"global":false}),
            ))
            .up_to_n_times(1),
    );
    f.mount(
        Mock::given(method("GET"))
            .and(path("/x"))
            .respond_with(ResponseTemplate::new(200).set_body_string("[]")),
    );
    let c = f.client()?;
    let t = Instant::now();
    let r = get(&c, "/x")?;
    assert_eq!(r.text(), "[]");
    assert!(
        t.elapsed() >= Duration::from_millis(300),
        "must wait retry_after"
    );
    assert_eq!(f.hits("/x"), 2);
    Ok(())
}

#[test]
fn waits_for_exhausted_bucket() -> R {
    let f = Fake::new()?;
    f.mount(
        Mock::given(path("/channels/1/messages")).respond_with(
            ResponseTemplate::new(200)
                .set_body_string("[]")
                .insert_header("x-ratelimit-bucket", "abc")
                .insert_header("x-ratelimit-remaining", "0")
                .insert_header("x-ratelimit-reset-after", "0.4"),
        ),
    );
    let c = f.client()?;
    get(&c, "/channels/1/messages")?;
    let t = Instant::now();
    get(&c, "/channels/1/messages")?;
    assert!(
        t.elapsed() >= Duration::from_millis(400),
        "second call must wait for reset"
    );
    Ok(())
}

#[test]
fn captcha_and_401_trip_breaker_permanently() -> R {
    let f = Fake::new()?;
    f.mount(
        Mock::given(path("/captcha")).respond_with(ResponseTemplate::new(400).set_body_json(
            serde_json::json!({"captcha_key":["captcha-required"],"captcha_sitekey":"x"}),
        )),
    );
    f.mount(
        Mock::given(path("/ok")).respond_with(ResponseTemplate::new(200).set_body_string("{}")),
    );
    let c = f.client()?;
    assert!(matches!(get(&c, "/captcha"), Err(ClientError::Breaker(_))));
    assert!(
        matches!(get(&c, "/ok"), Err(ClientError::Breaker(_))),
        "no request after trip"
    );
    assert_eq!(f.hits("/ok"), 0);

    let f = Fake::new()?;
    f.mount(
        Mock::given(path("/a")).respond_with(
            ResponseTemplate::new(401)
                .set_body_json(serde_json::json!({"message":"401: Unauthorized","code":0})),
        ),
    );
    let c = f.client()?;
    assert!(matches!(get(&c, "/a"), Err(ClientError::Breaker(_))));
    Ok(())
}

#[test]
fn repeated_403_trips_and_html_429_trips() -> R {
    let f = Fake::new()?;
    f.mount(
        Mock::given(path("/f")).respond_with(
            ResponseTemplate::new(403)
                .set_body_json(serde_json::json!({"message":"Missing Access","code":50001})),
        ),
    );
    let c = f.client()?;
    for _ in 0..8 {
        let e = get(&c, "/f").err();
        assert!(
            matches!(
                e,
                Some(ClientError::Http {
                    status: 403,
                    code: Some(50001),
                    ..
                })
            ),
            "{e:?}"
        );
    }
    assert!(matches!(get(&c, "/f"), Err(ClientError::Breaker(_))));

    let f = Fake::new()?;
    f.mount(
        Mock::given(path("/cf")).respond_with(
            ResponseTemplate::new(429).set_body_raw("<html>banned</html>", "text/html"),
        ),
    );
    let c = f.client()?;
    assert!(matches!(get(&c, "/cf"), Err(ClientError::Breaker(_))));
    assert_eq!(f.hits("/cf"), 1, "never retry a Cloudflare block");
    Ok(())
}

#[test]
fn budget_and_cancel_stop_requests() -> R {
    let f = Fake::new()?;
    f.mount(
        Mock::given(path("/ok")).respond_with(ResponseTemplate::new(200).set_body_string("{}")),
    );
    let mut cfg = ClientConfig::new(Token::new("tok"));
    cfg.api_base = f.server.uri();
    cfg.pacing = Pacing::unpaced_for_tests();
    cfg.max_requests = Some(2);
    let c = Client::new(cfg)?;
    get(&c, "/ok")?;
    get(&c, "/ok")?;
    assert!(matches!(get(&c, "/ok"), Err(ClientError::Budget)));

    let c = f.client()?;
    c.cancel_flag()
        .store(true, std::sync::atomic::Ordering::Relaxed);
    assert!(matches!(get(&c, "/ok"), Err(ClientError::Cancelled)));
    Ok(())
}

#[test]
fn search_202_is_retried() -> R {
    let f = Fake::new()?;
    f.mount(Mock::given(path("/s")).respond_with(ResponseTemplate::new(202).set_body_json(serde_json::json!({"message":"Index not yet available","code":110000,"retry_after":1}))).up_to_n_times(1));
    f.mount(Mock::given(path("/s")).respond_with(ResponseTemplate::new(200).set_body_string("{}")));
    let c = f.client()?;
    let r = c.api(Method::GET, "/s", "/s", Class::Search, None)?;
    assert_eq!(r.status, 200);
    assert_eq!(f.hits("/s"), 2);
    Ok(())
}

#[test]
fn production_pacing_cannot_go_below_floor() {
    let p = Pacing::unpaced_for_tests().at_least_conservative();
    assert_eq!(p, Pacing::CONSERVATIVE);
}

struct VecSink(Vec<ostrakon_format::envelope::Envelope>);
impl ostrakon_discord::capture::Sink for VecSink {
    fn emit(
        &mut self,
        env: ostrakon_format::envelope::Envelope,
    ) -> Result<(), ostrakon_discord::capture::CaptureError> {
        self.0.push(env);
        Ok(())
    }
    fn blob_known(&self, _: &str) -> bool {
        false
    }
}

#[test]
fn thread_embedded_in_message_is_recorded_verbatim() -> R {
    let f = Fake::new()?;
    // Deliberately odd spacing: the channel record must keep these bytes.
    let thread = r#"{"id": "77", "type": 11, "guild_id": "3", "parent_id": "5", "name": "side chat",  "owner_id": "9"}"#;
    let body = format!(
        r#"[{{"id": "76", "channel_id": "5", "type": 0, "content": "x", "timestamp": "2026-01-01T00:00:00+00:00",
            "author": {{"id": "9", "username": "u", "discriminator": "0"}}, "thread": {thread}}}]"#
    );
    f.mount(
        Mock::given(method("GET"))
            .and(path("/channels/5/messages"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(body, "application/json")),
    );
    let c = f.client()?;
    let dir = tempfile::tempdir()?;
    let blobs = ostrakon_format::blob::BlobStore::open(dir.path().join("b"))?;
    let cap = ostrakon_discord::capture::Capturer::new(&c, &blobs);
    let mut sink = VecSink(Vec::new());
    cap.message_page(
        ostrakon_discord::Snowflake(5),
        ostrakon_discord::capture::Cursor::Latest,
        &mut sink,
    )?;
    let ch = sink
        .0
        .iter()
        .find(|e| e.record_type == "discord.channel")
        .ok_or("no channel record")?;
    assert_eq!(ch.key, "discord:channel:77");
    assert!(ch.data.get().contains("\"side chat\",  \"owner_id\""));
    assert_eq!(sink.0.len(), 2);
    Ok(())
}

#[test]
fn route_spacing_is_learned_from_429_and_reusable() -> R {
    let f = Fake::new()?;
    f.mount(
        Mock::given(method("GET"))
            .and(path("/g/1"))
            .respond_with(ResponseTemplate::new(429).set_body_json(
                serde_json::json!({"message":"slow","retry_after":0.4,"global":false}),
            ))
            .up_to_n_times(1),
    );
    f.mount(
        Mock::given(method("GET")).respond_with(ResponseTemplate::new(200).set_body_string("{}")),
    );
    let c = f.client()?;
    let route = "/g/{guild_id}";
    c.api(Method::GET, "/g/1", route, Class::Read, None)?;
    // A different guild on the same route: no 429 this time, but the learned
    // spacing applies before the request is sent.
    let t = Instant::now();
    c.api(Method::GET, "/g/2", route, Class::Read, None)?;
    assert!(
        t.elapsed() >= Duration::from_millis(350),
        "{:?}",
        t.elapsed()
    );
    assert_eq!(f.hits("/g/2"), 1);
    let floors = c.learned_floors();
    assert!(
        floors.get("GET /g/{guild_id}").is_some_and(|s| *s >= 0.4),
        "{floors:?}"
    );
    // A new client seeded with the learned floors starts spaced out.
    let mut cfg = ClientConfig::new(Token::new("tok"));
    cfg.api_base = f.server.uri();
    cfg.pacing = Pacing::unpaced_for_tests();
    cfg.route_floors = floors;
    let c2 = Client::new(cfg)?;
    c2.api(Method::GET, "/g/3", route, Class::Read, None)?;
    let t = Instant::now();
    c2.api(Method::GET, "/g/4", route, Class::Read, None)?;
    assert!(t.elapsed() >= Duration::from_millis(350));
    Ok(())
}

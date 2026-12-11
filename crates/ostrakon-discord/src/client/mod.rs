//! A deliberately slow, single-flight Discord HTTP client.
//!
//! Every request — API and CDN — goes through one mutex, so there is never
//! more than one request in flight. Before each request the client waits for
//! the larger of: the class's minimum spacing plus random jitter, the route
//! bucket's reset (from `X-RateLimit-*` headers), and any global limit. 429s
//! are honoured exactly; repeated auth/permission failures and anything that
//! looks like a captcha or Cloudflare block **trip a breaker** that stops all
//! further requests for the life of the client.

mod pacing;

use std::collections::HashMap;
use std::collections::VecDeque;
use std::io::Read;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::Instant;

pub use pacing::Pacing;
/// HTTP methods, re-exported for callers of [`Client::api`].
pub use reqwest::Method;
use reqwest::blocking::Response;
use reqwest::header::HeaderMap;
use serde::Deserialize;
use serde::de::DeserializeOwned;

/// Default API base.
pub const API_BASE: &str = "https://discord.com/api/v10";

/// Default User-Agent: an ordinary desktop browser string, as a user's client would send.
pub const DEFAULT_USER_AGENT: &str =
    "Mozilla/5.0 (X11; Linux x86_64; rv:140.0) Gecko/20100101 Firefox/140.0";

/// Upper bound on a per-route spacing learned from a 429.
const MAX_LEARNED_FLOOR_SECS: f64 = 120.0;

/// Invalid (401/403/429) responses tolerated per 10 minutes before tripping.
/// Cloudflare bans at 10,000; this stays two orders of magnitude below.
pub const MAX_INVALID_PER_10_MIN: usize = 50;

/// Consecutive 403s tolerated before tripping.
pub const MAX_CONSECUTIVE_403: u32 = 8;

/// A user token. `Debug` never prints it.
#[derive(Clone)]
pub struct Token(String);

impl Token {
    /// Wrap a token, trimming whitespace and surrounding quotes.
    pub fn new(s: impl AsRef<str>) -> Self {
        Self(s.as_ref().trim().trim_matches('"').to_owned())
    }
    fn expose(&self) -> &str {
        &self.0
    }
    /// True if empty.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl std::fmt::Debug for Token {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Token(<redacted>)")
    }
}

/// Request class; each has its own minimum spacing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Class {
    /// API reads.
    Read,
    /// API writes (DELETE, POST).
    Write,
    /// Search API.
    Search,
    /// CDN media downloads.
    Cdn,
}

/// Client configuration.
#[derive(Debug, Clone)]
pub struct ClientConfig {
    /// API base URL (no trailing slash).
    pub api_base: String,
    /// User token.
    pub token: Token,
    /// User-Agent header.
    pub user_agent: String,
    /// Spacing policy.
    pub pacing: Pacing,
    /// Stop after this many requests (daily budget remainder).
    pub max_requests: Option<u64>,
    /// Retries for 429/5xx/transport errors.
    pub max_retries: u32,
    /// Per-route minimum spacing learned from earlier 429s (route template
    /// with method, e.g. `GET /users/@me/guilds/{guild_id}/member` → seconds).
    pub route_floors: HashMap<String, f64>,
}

impl ClientConfig {
    /// Conservative production defaults.
    pub fn new(token: Token) -> Self {
        Self {
            api_base: API_BASE.into(),
            token,
            user_agent: DEFAULT_USER_AGENT.into(),
            pacing: Pacing::CONSERVATIVE,
            max_requests: None,
            max_retries: 6,
            route_floors: HashMap::new(),
        }
    }
}

/// Client errors.
#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    /// Discord answered with a non-success status that is not retried.
    #[error("HTTP {status} on {route}{}: {message}", code.map(|c| format!(" (code {c})")).unwrap_or_default())]
    Http {
        /// Status.
        status: u16,
        /// Discord JSON error code.
        code: Option<u64>,
        /// Message.
        message: String,
        /// Route template.
        route: String,
    },
    /// A breaker tripped; no more requests will be made.
    #[error("safety stop: {0}")]
    Breaker(String),
    /// Cancelled by the user.
    #[error("cancelled")]
    Cancelled,
    /// Request budget exhausted.
    #[error("request budget exhausted")]
    Budget,
    /// Network failure after retries.
    #[error("network error on {route}: {message}")]
    Transport {
        /// Route.
        route: String,
        /// Message (never contains the token).
        message: String,
    },
    /// A response body could not be parsed.
    #[error("unexpected response on {route}: {message}")]
    Decode {
        /// Route.
        route: String,
        /// Message.
        message: String,
    },
}

impl ClientError {
    /// HTTP status, if this is an HTTP error.
    pub fn status(&self) -> Option<u16> {
        match self {
            Self::Http { status, .. } => Some(*status),
            _ => None,
        }
    }
    /// Discord error code, if any.
    pub fn code(&self) -> Option<u64> {
        match self {
            Self::Http { code, .. } => *code,
            _ => None,
        }
    }
    /// True if this error must stop the whole run.
    pub fn is_fatal(&self) -> bool {
        matches!(self, Self::Breaker(_) | Self::Cancelled | Self::Budget)
    }
}

/// Result alias.
pub type Result<T, E = ClientError> = std::result::Result<T, E>;

/// Response metadata of a CDN download, kept as provenance.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct DownloadMeta {
    /// Status code.
    pub status: u16,
    /// `Content-Type`.
    pub content_type: Option<String>,
    /// `Date`, verbatim.
    pub date: Option<String>,
    /// `Content-Length`.
    pub content_length: Option<u64>,
    /// `Content-Disposition`, verbatim.
    pub content_disposition: Option<String>,
    /// `Last-Modified`, verbatim.
    pub last_modified: Option<String>,
    /// `ETag`, verbatim.
    pub etag: Option<String>,
}

/// A buffered API response.
#[derive(Debug, Clone)]
pub struct ApiResponse {
    /// Status code.
    pub status: u16,
    /// Body bytes.
    pub body: Vec<u8>,
    /// The server's `Date` header, verbatim.
    pub date: Option<String>,
}

impl ApiResponse {
    /// Body as UTF-8.
    pub fn text(&self) -> &str {
        std::str::from_utf8(&self.body).unwrap_or("")
    }
}

/// A file to upload with [`Client::api_multipart`].
#[derive(Debug, Clone)]
pub struct Upload {
    /// File name shown in Discord.
    pub filename: String,
    /// MIME type.
    pub content_type: String,
    /// Contents.
    pub bytes: Vec<u8>,
}

#[derive(Clone, Copy)]
enum Body<'a> {
    None,
    Json(&'a serde_json::Value),
    Multipart(&'a serde_json::Value, &'a [Upload]),
}

/// Live status for UIs.
#[derive(Debug, Clone, Default)]
pub struct ClientStatus {
    /// Requests sent.
    pub requests: u64,
    /// 429s received.
    pub rate_limited: u64,
    /// Last route.
    pub last_route: String,
    /// What the client is waiting for, if anything.
    pub waiting: Option<String>,
    /// Breaker reason, if tripped.
    pub tripped: Option<String>,
}

#[derive(Default)]
struct State {
    last_request: Option<Instant>,
    route_bucket: HashMap<String, String>,
    buckets: HashMap<String, (u32, Instant)>,
    global_until: Option<Instant>,
    /// Learned spacing and last request time per `METHOD route-template`.
    route_floor: HashMap<String, (Duration, Option<Instant>)>,
    invalid: VecDeque<Instant>,
    consecutive_403: u32,
    tripped: Option<String>,
    requests: u64,
}

/// The client. Cheap to share behind `Arc`.
pub struct Client {
    http: reqwest::blocking::Client,
    cfg: ClientConfig,
    state: Mutex<State>,
    cancel: Arc<AtomicBool>,
    status: Arc<Mutex<ClientStatus>>,
}

#[derive(Deserialize)]
struct ErrorBody {
    #[serde(default)]
    code: Option<u64>,
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    retry_after: Option<f64>,
    #[serde(default)]
    global: Option<bool>,
    #[serde(default)]
    captcha_key: Option<serde_json::Value>,
    #[serde(default)]
    captcha_sitekey: Option<serde_json::Value>,
}

impl Client {
    /// Build a client.
    pub fn new(cfg: ClientConfig) -> Result<Self> {
        let http = reqwest::blocking::Client::builder()
            .user_agent(cfg.user_agent.clone())
            .connect_timeout(Duration::from_secs(20))
            .timeout(Duration::from_secs(300))
            .build()
            .map_err(|e| ClientError::Transport {
                route: "init".into(),
                message: e.to_string(),
            })?;
        let state = State {
            route_floor: cfg
                .route_floors
                .iter()
                .map(|(k, v)| {
                    (
                        k.clone(),
                        (
                            Duration::from_secs_f64(v.clamp(0.0, MAX_LEARNED_FLOOR_SECS)),
                            None,
                        ),
                    )
                })
                .collect(),
            ..State::default()
        };
        Ok(Self {
            http,
            cfg,
            state: Mutex::new(state),
            cancel: Arc::new(AtomicBool::new(false)),
            status: Arc::new(Mutex::new(ClientStatus::default())),
        })
    }

    /// Per-route spacing learned so far (persist and pass back via
    /// [`ClientConfig::route_floors`] so later runs avoid the same 429s).
    pub fn learned_floors(&self) -> HashMap<String, f64> {
        self.state
            .lock()
            .map(|st| {
                st.route_floor
                    .iter()
                    .map(|(k, (d, _))| (k.clone(), d.as_secs_f64()))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Flag that cancels all waits and requests when set.
    pub fn cancel_flag(&self) -> Arc<AtomicBool> {
        self.cancel.clone()
    }

    /// Shared live status.
    pub fn status(&self) -> Arc<Mutex<ClientStatus>> {
        self.status.clone()
    }

    /// Requests sent so far.
    pub fn requests_sent(&self) -> u64 {
        self.state.lock().map(|s| s.requests).unwrap_or(0)
    }

    fn set_status(&self, f: impl FnOnce(&mut ClientStatus)) {
        if let Ok(mut s) = self.status.lock() {
            f(&mut s);
        }
    }

    /// Sleep until `until`, in small steps so cancellation is prompt.
    fn sleep_until(&self, until: Instant, why: &str) -> Result<()> {
        if until > Instant::now() {
            self.set_status(|s| s.waiting = Some(why.to_owned()));
        }
        while Instant::now() < until {
            if self.cancel.load(Ordering::Relaxed) {
                return Err(ClientError::Cancelled);
            }
            std::thread::sleep((until - Instant::now()).min(Duration::from_millis(100)));
        }
        self.set_status(|s| s.waiting = None);
        if self.cancel.load(Ordering::Relaxed) {
            Err(ClientError::Cancelled)
        } else {
            Ok(())
        }
    }

    fn trip(&self, st: &mut State, reason: String) -> ClientError {
        tracing::error!(%reason, "breaker tripped");
        st.tripped = Some(reason.clone());
        self.set_status(|s| s.tripped = Some(reason.clone()));
        ClientError::Breaker(reason)
    }

    fn note_invalid(&self, st: &mut State) -> Result<()> {
        let now = Instant::now();
        st.invalid.push_back(now);
        while st
            .invalid
            .front()
            .is_some_and(|t| now.duration_since(*t) > Duration::from_secs(600))
        {
            st.invalid.pop_front();
        }
        if st.invalid.len() > MAX_INVALID_PER_10_MIN {
            return Err(self.trip(
                st,
                format!("more than {MAX_INVALID_PER_10_MIN} invalid responses in 10 minutes"),
            ));
        }
        Ok(())
    }

    /// Perform an API request and buffer the response.
    pub fn api(
        &self,
        method: Method,
        path: &str,
        route: &str,
        class: Class,
        body: Option<&serde_json::Value>,
    ) -> Result<ApiResponse> {
        self.send(
            method,
            path,
            route,
            class,
            body.map_or(Body::None, Body::Json),
        )
    }

    /// `POST` a `multipart/form-data` request (`payload_json` plus files as
    /// `files[n]`), e.g. a message with attachments. Same pacing and breakers.
    pub fn api_multipart(
        &self,
        path: &str,
        route: &str,
        payload: &serde_json::Value,
        files: &[Upload],
    ) -> Result<ApiResponse> {
        self.send(
            Method::POST,
            path,
            route,
            Class::Write,
            Body::Multipart(payload, files),
        )
    }

    fn send(
        &self,
        method: Method,
        path: &str,
        route: &str,
        class: Class,
        body: Body<'_>,
    ) -> Result<ApiResponse> {
        let url = format!("{}{}", self.cfg.api_base, path);
        let bucket_key = format!("{method} {}", major_route(path, route));
        let route_key = format!("{method} {route}");
        let mut st = self
            .state
            .lock()
            .map_err(|_| ClientError::Breaker("client state poisoned".into()))?;
        let mut attempt = 0u32;
        loop {
            self.wait_turn(&mut st, class, &bucket_key)?;
            if let Some((floor, Some(last))) = st.route_floor.get(&route_key).copied() {
                self.sleep_until(last + floor, "learned route limit")?;
            }
            if let Some(f) = st.route_floor.get_mut(&route_key) {
                f.1 = Some(Instant::now());
            }
            let mut req = self
                .http
                .request(method.clone(), &url)
                .header("Authorization", self.cfg.token.expose());
            match body {
                Body::None => {},
                Body::Json(b) => req = req.json(b),
                Body::Multipart(payload, files) => {
                    // Forms are consumed by sending, so build one per attempt.
                    let mut form = reqwest::blocking::multipart::Form::new()
                        .text("payload_json", payload.to_string());
                    for (i, f) in files.iter().enumerate() {
                        let part = reqwest::blocking::multipart::Part::bytes(f.bytes.clone())
                            .file_name(f.filename.clone())
                            .mime_str(&f.content_type)
                            .map_err(|e| ClientError::Transport {
                                route: route.into(),
                                message: e.to_string(),
                            })?;
                        form = form.part(format!("files[{i}]"), part);
                    }
                    req = req.multipart(form);
                },
            }
            self.set_status(|s| {
                s.requests += 1;
                s.last_route = format!("{method} {route}");
            });
            let resp = req.send();
            st.last_request = Some(Instant::now());
            let resp = match resp {
                Ok(r) => r,
                Err(e) => {
                    attempt += 1;
                    if attempt > self.cfg.max_retries {
                        return Err(ClientError::Transport {
                            route: route.into(),
                            message: redact(&e.to_string()),
                        });
                    }
                    let backoff = Instant::now() + Duration::from_secs(2u64.pow(attempt.min(6)));
                    drop_and_sleep(self, &mut st, backoff, "network error backoff")?;
                    continue;
                },
            };
            let status = resp.status().as_u16();
            let headers = resp.headers().clone();
            self.update_bucket(&mut st, &bucket_key, &headers);
            let is_html = headers
                .get("content-type")
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.contains("text/html"));
            let bytes = resp.bytes().map(|b| b.to_vec()).unwrap_or_default();
            let err: Option<ErrorBody> = if (200..300).contains(&status) && status != 202 {
                None
            } else {
                serde_json::from_slice(&bytes).ok()
            };
            if err
                .as_ref()
                .is_some_and(|e| e.captcha_key.is_some() || e.captcha_sitekey.is_some())
            {
                return Err(self.trip(&mut st, format!("captcha requested on {route}")));
            }
            if err.as_ref().is_some_and(|e| e.code == Some(40002)) {
                return Err(self.trip(
                    &mut st,
                    "Discord requires account verification (40002)".into(),
                ));
            }
            match status {
                202 => {
                    attempt += 1;
                    if attempt > self.cfg.max_retries {
                        return Err(ClientError::Http {
                            status,
                            code: None,
                            message: "search index not ready".into(),
                            route: route.into(),
                        });
                    }
                    let secs = err
                        .and_then(|e| e.retry_after)
                        .unwrap_or(5.0)
                        .clamp(1.0, 120.0);
                    let until = Instant::now() + Duration::from_secs_f64(secs);
                    drop_and_sleep(self, &mut st, until, "search index warming up")?;
                },
                200..=299 => {
                    st.consecutive_403 = 0;
                    return Ok(ApiResponse {
                        status,
                        body: bytes,
                        date: headers
                            .get("date")
                            .and_then(|v| v.to_str().ok())
                            .map(str::to_owned),
                    });
                },
                429 => {
                    self.set_status(|s| s.rate_limited += 1);
                    self.note_invalid(&mut st)?;
                    if is_html || err.is_none() {
                        return Err(self.trip(
                            &mut st,
                            "429 without a Discord JSON body (Cloudflare block?)".into(),
                        ));
                    }
                    attempt += 1;
                    if attempt > self.cfg.max_retries {
                        return Err(self.trip(
                            &mut st,
                            format!(
                                "still rate limited after {} retries on {route}",
                                self.cfg.max_retries
                            ),
                        ));
                    }
                    let e = err.unwrap_or(ErrorBody {
                        code: None,
                        message: None,
                        retry_after: None,
                        global: None,
                        captcha_key: None,
                        captcha_sitekey: None,
                    });
                    let header_secs = header_f64(&headers, "retry-after");
                    let secs = e.retry_after.or(header_secs).unwrap_or(5.0).max(0.0) + 0.25;
                    let until = Instant::now() + Duration::from_secs_f64(secs);
                    let global =
                        e.global.unwrap_or(false) || headers.get("x-ratelimit-global").is_some();
                    if global {
                        st.global_until = Some(until);
                    } else {
                        // Learn: space this route at least this far apart from
                        // now on, so the next request does not hit the limit.
                        let learned = Duration::from_secs_f64(secs.min(MAX_LEARNED_FLOOR_SECS));
                        let f = st
                            .route_floor
                            .entry(route_key.clone())
                            .or_insert((learned, None));
                        f.0 = f.0.max(learned);
                        f.1 = Some(Instant::now());
                    }
                    tracing::warn!(route, secs, global, "rate limited; route spacing learned");
                    drop_and_sleep(self, &mut st, until, "rate limited (429)")?;
                },
                401 => {
                    self.note_invalid(&mut st).ok();
                    return Err(
                        self.trip(&mut st, "401 Unauthorized: token invalid or revoked".into())
                    );
                },
                403 => {
                    self.note_invalid(&mut st)?;
                    if is_html {
                        return Err(self.trip(&mut st, "403 HTML page (Cloudflare block?)".into()));
                    }
                    st.consecutive_403 += 1;
                    let n = st.consecutive_403;
                    if n > MAX_CONSECUTIVE_403 {
                        return Err(self.trip(&mut st, format!("{n} consecutive 403 responses")));
                    }
                    return Err(http_err(status, err, route));
                },
                500..=599 => {
                    attempt += 1;
                    if attempt > self.cfg.max_retries {
                        return Err(http_err(status, err, route));
                    }
                    let until = Instant::now() + Duration::from_secs(2u64.pow(attempt.min(6)));
                    drop_and_sleep(self, &mut st, until, "server error backoff")?;
                },
                _ => return Err(http_err(status, err, route)),
            }
        }
    }

    fn wait_turn(&self, st: &mut State, class: Class, bucket_key: &str) -> Result<()> {
        if let Some(r) = &st.tripped {
            return Err(ClientError::Breaker(r.clone()));
        }
        if self.cancel.load(Ordering::Relaxed) {
            return Err(ClientError::Cancelled);
        }
        if self.cfg.max_requests.is_some_and(|m| st.requests >= m) {
            return Err(ClientError::Budget);
        }
        let now = Instant::now();
        let mut until = now;
        if let Some(last) = st.last_request {
            until = until.max(last + self.cfg.pacing.spacing(class) + self.cfg.pacing.jitter());
        }
        if let Some(g) = st.global_until {
            until = until.max(g);
        }
        if let Some(b) = st.route_bucket.get(bucket_key)
            && let Some((remaining, reset)) = st.buckets.get(b)
            && *remaining == 0
        {
            until = until.max(*reset + Duration::from_millis(50));
        }
        self.sleep_until(until, "pacing")?;
        st.requests += 1;
        Ok(())
    }

    fn update_bucket(&self, st: &mut State, bucket_key: &str, h: &HeaderMap) {
        let Some(bucket) = h.get("x-ratelimit-bucket").and_then(|v| v.to_str().ok()) else {
            return;
        };
        st.route_bucket
            .insert(bucket_key.to_owned(), bucket.to_owned());
        let remaining = h
            .get("x-ratelimit-remaining")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse().ok());
        let reset_after = header_f64(h, "x-ratelimit-reset-after");
        if let (Some(rem), Some(after)) = (remaining, reset_after) {
            st.buckets.insert(
                bucket.to_owned(),
                (
                    rem,
                    Instant::now() + Duration::from_secs_f64(after.max(0.0)),
                ),
            );
        }
    }

    /// GET and deserialize JSON.
    pub fn get_json<T: DeserializeOwned>(
        &self,
        path: &str,
        route: &str,
        class: Class,
    ) -> Result<T> {
        let r = self.api(Method::GET, path, route, class, None)?;
        serde_json::from_slice(&r.body).map_err(|e| ClientError::Decode {
            route: route.into(),
            message: e.to_string(),
        })
    }

    /// Stream a CDN URL into `sink`. No Authorization header is sent to CDNs.
    pub fn download<R>(
        &self,
        url: &str,
        sink: impl FnOnce(&mut dyn Read) -> std::io::Result<R>,
    ) -> Result<(R, DownloadMeta)> {
        let mut st = self
            .state
            .lock()
            .map_err(|_| ClientError::Breaker("client state poisoned".into()))?;
        let mut attempt = 0;
        let resp: Response = loop {
            self.wait_turn(&mut st, Class::Cdn, "cdn")?;
            self.set_status(|s| {
                s.requests += 1;
                s.last_route = "GET cdn".into();
            });
            let r = self.http.get(url).send();
            st.last_request = Some(Instant::now());
            match r {
                Ok(r) if r.status().is_success() => break r,
                Ok(r) if r.status().as_u16() == 429 || r.status().is_server_error() => {
                    attempt += 1;
                    if attempt > self.cfg.max_retries {
                        return Err(ClientError::Http {
                            status: r.status().as_u16(),
                            code: None,
                            message: "CDN".into(),
                            route: "cdn".into(),
                        });
                    }
                    let secs =
                        header_f64(r.headers(), "retry-after").unwrap_or(2f64.powi(attempt as i32));
                    drop_and_sleep(
                        self,
                        &mut st,
                        Instant::now() + Duration::from_secs_f64(secs.min(300.0)),
                        "CDN backoff",
                    )?;
                },
                Ok(r) => {
                    return Err(ClientError::Http {
                        status: r.status().as_u16(),
                        code: None,
                        message: "CDN download failed".into(),
                        route: "cdn".into(),
                    });
                },
                Err(e) => {
                    attempt += 1;
                    if attempt > self.cfg.max_retries {
                        return Err(ClientError::Transport {
                            route: "cdn".into(),
                            message: redact(&e.to_string()),
                        });
                    }
                    drop_and_sleep(
                        self,
                        &mut st,
                        Instant::now() + Duration::from_secs(2u64.pow(attempt.min(6))),
                        "CDN network backoff",
                    )?;
                },
            }
        };
        let h = |name: &str| {
            resp.headers()
                .get(name)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned)
        };
        let meta = DownloadMeta {
            status: resp.status().as_u16(),
            content_type: h("content-type"),
            date: h("date"),
            content_length: h("content-length").and_then(|v| v.parse().ok()),
            content_disposition: h("content-disposition"),
            last_modified: h("last-modified"),
            etag: h("etag"),
        };
        let mut resp = resp;
        let out = sink(&mut resp).map_err(|e| ClientError::Transport {
            route: "cdn".into(),
            message: e.to_string(),
        })?;
        Ok((out, meta))
    }
}

/// Sleep while still holding the state lock: the client is single-flight by
/// design, so blocking other callers during a backoff is exactly the intent.
fn drop_and_sleep(c: &Client, _st: &mut State, until: Instant, why: &str) -> Result<()> {
    c.sleep_until(until, why)
}

fn http_err(status: u16, err: Option<ErrorBody>, route: &str) -> ClientError {
    let (code, message) = err
        .map(|e| (e.code, e.message.unwrap_or_default()))
        .unwrap_or((None, String::new()));
    ClientError::Http {
        status,
        code,
        message,
        route: route.into(),
    }
}

fn header_f64(h: &HeaderMap, name: &str) -> Option<f64> {
    h.get(name)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse().ok())
}

/// Bucket identity: the route template plus the "major parameter" (the first
/// id of a channel/guild/webhook route), as Discord buckets by them.
fn major_route(path: &str, route: &str) -> String {
    let mut parts = path.trim_start_matches('/').split('/');
    match (parts.next(), parts.next()) {
        (Some(k @ ("channels" | "guilds" | "webhooks")), Some(id)) => format!("{route}#{k}/{id}"),
        _ => route.to_owned(),
    }
}

fn redact(s: &str) -> String {
    // reqwest errors carry URLs, never headers; strip query strings anyway.
    s.split_whitespace()
        .map(|w| {
            if w.contains("://") {
                w.split('?').next().unwrap_or(w)
            } else {
                w
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn major_route_includes_major_param() {
        assert_eq!(
            major_route("/channels/5/messages", "/channels/{channel_id}/messages"),
            "/channels/{channel_id}/messages#channels/5"
        );
        assert_eq!(major_route("/users/@me", "/users/@me"), "/users/@me");
        assert_eq!(format!("{:?}", Token::new("secret")), "Token(<redacted>)");
    }
}

//! The engine: every operation the CLI and TUI expose, independent of UI.

pub mod audit;
pub mod closed;
pub mod commit;
pub mod compare;
pub mod delete;
pub mod discover;
pub mod errata;
pub mod export;
pub mod fetch;
pub mod job;
pub mod live;
pub mod live_test;
pub mod maintenance;
pub mod people;
pub mod workspace;

use std::sync::Arc;

use ostrakon_discord::client::Client;
use ostrakon_discord::client::ClientConfig;
use ostrakon_discord::client::Pacing;
use ostrakon_discord::client::Token;
pub use workspace::StagingSink;
pub use workspace::Workspace;

/// Progress/log reporting from long operations.
pub trait Reporter: Send + Sync {
    /// A log line.
    fn log(&self, msg: String);
    /// Progress of a phase.
    fn progress(&self, label: &str, done: u64, total: Option<u64>);
}

/// Reporter that prints to stderr.
pub struct StderrReporter;

impl Reporter for StderrReporter {
    fn log(&self, msg: String) {
        eprintln!("{msg}");
    }
    fn progress(&self, label: &str, done: u64, total: Option<u64>) {
        match total {
            Some(t) => eprintln!("  {label}: {done}/{t}"),
            None => eprintln!("  {label}: {done}"),
        }
    }
}

/// Network settings.
#[derive(Debug, Clone)]
pub struct NetSettings {
    /// API base (tests point this at a fake server).
    pub api_base: String,
    /// Pacing.
    pub pacing: Pacing,
    /// Max requests per UTC day (across runs).
    pub daily_budget: u64,
    /// User-Agent.
    pub user_agent: String,
}

impl Default for NetSettings {
    fn default() -> Self {
        Self {
            api_base: ostrakon_discord::client::API_BASE.into(),
            pacing: Pacing::CONSERVATIVE,
            daily_budget: 20_000,
            user_agent: ostrakon_discord::client::DEFAULT_USER_AGENT.into(),
        }
    }
}

/// Today's UTC date (budget key).
pub fn today() -> String {
    jiff::Timestamp::now().strftime("%Y-%m-%d").to_string()
}

/// Build a client honouring the remaining daily budget.
pub fn make_client(ws: &Workspace, token: Token, net: &NetSettings) -> anyhow::Result<Arc<Client>> {
    let used = ws.index.requests_on(&today())?;
    let remaining = net.daily_budget.saturating_sub(used);
    if remaining == 0 {
        anyhow::bail!(
            "daily request budget of {} is used up; try again tomorrow or raise --daily-budget",
            net.daily_budget
        );
    }
    let mut cfg = ClientConfig::new(token);
    cfg.api_base = net.api_base.clone();
    cfg.pacing = net.pacing;
    cfg.user_agent = net.user_agent.clone();
    cfg.max_requests = Some(remaining);
    if let Some(j) = ws.index.meta(ROUTE_FLOORS_META)? {
        cfg.route_floors = serde_json::from_str(&j).unwrap_or_default();
    }
    Ok(Arc::new(Client::new(cfg)?))
}

/// Index meta key holding per-route spacing learned from 429s.
const ROUTE_FLOORS_META: &str = "route_floors";

/// Add the client's requests to today's budget (and persist learned spacing).
pub fn record_usage(ws: &Workspace, client: &Client) -> anyhow::Result<()> {
    ws.index.add_requests(&today(), client.requests_sent())?;
    let floors = client.learned_floors();
    if !floors.is_empty() {
        ws.index
            .set_meta(ROUTE_FLOORS_META, &serde_json::to_string(&floors)?)?;
    }
    Ok(())
}

/// The capturing build, recorded in every captured record's `source.tool`:
/// `ostrakon <version>+<git commit>` (`-dirty` = uncommitted changes).
pub fn tool_id() -> String {
    match option_env!("OSTRAKON_GIT_COMMIT") {
        Some(c) => format!("ostrakon {}+{c}", env!("CARGO_PKG_VERSION")),
        None => format!("ostrakon {}", env!("CARGO_PKG_VERSION")),
    }
}

/// A capturer for this workspace: records the account and the tool build.
pub fn capturer<'a>(
    ws: &Workspace,
    client: &'a ostrakon_discord::client::Client,
    blobs: &'a ostrakon_format::blob::BlobStore,
) -> anyhow::Result<ostrakon_discord::capture::Capturer<'a>> {
    Ok(ostrakon_discord::capture::Capturer::new(client, blobs)
        .with_account(ws.me()?)
        .with_tool(tool_id()))
}

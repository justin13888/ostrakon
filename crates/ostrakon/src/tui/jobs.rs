//! Background jobs: every network or long operation runs off the UI thread
//! with its own index connection, reporting through a channel.

use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::Sender;

use ostrakon_discord::Snowflake;
use ostrakon_discord::client::ClientStatus;

use crate::engine;
use crate::engine::NetSettings;
use crate::engine::Reporter;
use crate::engine::Workspace;
use crate::engine::fetch::FetchOptions;

/// What to run.
#[derive(Debug, Clone)]
pub enum JobKind {
    /// Discover account, DMs, servers, channels.
    Discover,
    /// Fetch channels.
    Fetch(Vec<Snowflake>, FetchOptions),
    /// Fetch people profiles.
    People,
    /// Seal selected.
    Commit,
    /// Liveness check.
    CheckLive(Vec<Snowflake>),
    /// Compute a deletion plan.
    PlanDelete(Vec<Snowflake>, bool),
    /// Execute deletion.
    Delete(Vec<Snowflake>, bool),
    /// Verify bundles.
    Verify,
}

impl JobKind {
    /// Short label.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Discover => "discover",
            Self::Fetch(..) => "fetch",
            Self::People => "people",
            Self::Commit => "commit",
            Self::CheckLive(_) => "check-live",
            Self::PlanDelete(..) => "plan-delete",
            Self::Delete(..) => "delete",
            Self::Verify => "verify",
        }
    }
}

/// Events from a job.
pub enum JobEvent {
    /// Log line.
    Log(String),
    /// Progress.
    Progress(String, u64, Option<u64>),
    /// Network client status handle.
    Client(Arc<Mutex<ClientStatus>>, Arc<AtomicBool>),
    /// Finished: summary or error.
    Done(Result<String, String>),
    /// Deletion plan ready: (summary lines, deletable count).
    Plan(Vec<String>, usize),
}

struct ChanReporter(Sender<JobEvent>);

impl Reporter for ChanReporter {
    fn log(&self, msg: String) {
        let _ = self.0.send(JobEvent::Log(msg));
    }
    fn progress(&self, label: &str, done: u64, total: Option<u64>) {
        let _ = self
            .0
            .send(JobEvent::Progress(label.to_owned(), done, total));
    }
}

fn with_client<T>(
    ws: &Workspace,
    net: &NetSettings,
    tx: &Sender<JobEvent>,
    f: impl FnOnce(&ostrakon_discord::client::Client) -> anyhow::Result<T>,
) -> anyhow::Result<T> {
    let token = crate::token::load()?;
    let client = engine::make_client(ws, token, net)?;
    let _ = tx.send(JobEvent::Client(client.status(), client.cancel_flag()));
    let r = f(&client);
    engine::record_usage(ws, &client)?;
    r
}

/// Spawn `kind` on a worker thread.
pub fn spawn(
    ws: &Workspace,
    net: NetSettings,
    kind: JobKind,
    tx: Sender<JobEvent>,
) -> anyhow::Result<()> {
    let mut ws = ws.second_handle()?;
    std::thread::Builder::new()
        .name(format!("job-{}", kind.label()))
        .spawn(move || {
            let rep = ChanReporter(tx.clone());
            let res: anyhow::Result<String> = (|| match kind {
                JobKind::Discover => {
                    let opts = engine::discover::DiscoverOptions::default();
                    let r = with_client(&ws, &net, &tx, |c| {
                        engine::discover::discover(&ws, c, &opts, &rep)
                    })?;
                    Ok(format!(
                        "{} DMs, {} friends, {} servers, {} server channels",
                        r.private_channels, r.relationships, r.guilds, r.guild_channels
                    ))
                },
                JobKind::Fetch(ids, opts) => {
                    let r = with_client(&ws, &net, &tx, |c| {
                        engine::fetch::fetch_channels(&ws, c, &ids, &opts, &rep)
                    })?;
                    Ok(format!(
                        "{} channels, {} messages seen, {} new records, {} failed",
                        r.channels, r.messages, r.new_records, r.failed
                    ))
                },
                JobKind::People => {
                    let n = with_client(&ws, &net, &tx, |c| {
                        engine::people::fetch_people(&ws, c, &rep)
                    })?;
                    Ok(format!("{n} profiles staged"))
                },
                JobKind::Commit => {
                    let r = engine::commit::commit(&mut ws, "tui", &rep)?;
                    for m in r.missing_media.iter().take(20) {
                        rep.log(format!("warning: media not fetched for {m}"));
                    }
                    Ok(match r.bundle_id {
                        Some(id) => format!(
                            "sealed {id}: {} records, {} messages",
                            r.records, r.messages
                        ),
                        None => "nothing new to seal".into(),
                    })
                },
                JobKind::CheckLive(ids) => {
                    let r = with_client(&ws, &net, &tx, |c| {
                        engine::live::check_live(&ws, c, &ids, &rep)
                    })?;
                    Ok(format!("{} live, {} gone", r.live, r.gone))
                },
                JobKind::PlanDelete(ids, allow_mod) => {
                    let plan = engine::delete::plan(&ws, &ids, allow_mod)?;
                    let lines = plan
                        .summary()
                        .into_iter()
                        .map(|(k, n)| format!("{n:>7}  {k}"))
                        .collect();
                    let _ = tx.send(JobEvent::Plan(lines, plan.deletable().count()));
                    Ok("deletion plan ready".into())
                },
                JobKind::Delete(ids, allow_mod) => {
                    let plan = engine::delete::plan(&ws, &ids, allow_mod)?;
                    let r = with_client(&ws, &net, &tx, |c| {
                        engine::delete::execute(&ws, c, &plan, &rep)
                    })?;
                    let c = engine::commit::commit(&mut ws, "deletion audit records", &rep)?;
                    Ok(format!(
                        "{} deleted, {} already gone, {} failed, {} skipped; {} replies archived first{}",
                        r.deleted,
                        r.already_gone,
                        r.failed,
                        r.skipped,
                        r.replies_archived,
                        c.bundle_id.map(|b| format!("; audit {b}")).unwrap_or_default()
                    ))
                },
                JobKind::Verify => {
                    let p = engine::maintenance::verify(&ws, true, &rep)?;
                    for x in &p {
                        rep.log(format!("PROBLEM {x}"));
                    }
                    Ok(if p.is_empty() {
                        "verify OK".into()
                    } else {
                        format!("{} problems", p.len())
                    })
                },
            })();
            let _ = tx.send(JobEvent::Done(res.map_err(|e| format!("{e:#}"))));
        })?;
    Ok(())
}

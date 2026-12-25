//! Command-line interface.

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use anyhow::Context;
use clap::Parser;
use clap::Subcommand;
use clap::ValueEnum;
use ostrakon_discord::Snowflake;
use ostrakon_discord::capture::SearchScope;
use ostrakon_discord::client::Client;
use ostrakon_discord::model::view::channel_type;
use ostrakon_index::Mark;
use ostrakon_index::MessageFilter;

use crate::engine;
use crate::engine::NetSettings;
use crate::engine::Reporter;
use crate::engine::StderrReporter;
use crate::engine::Workspace;

/// Archive your Discord account for a lifetime, then delete selectively.
#[derive(Debug, Parser)]
#[command(name = "ostrakon", version, about, long_about = None)]
pub struct Cli {
    /// Archive directory.
    #[arg(
        long,
        short = 'a',
        env = "OSTRAKON_ARCHIVE",
        default_value = "ostrakon-archive",
        global = true
    )]
    pub archive: PathBuf,
    /// Make every request this many times slower than the conservative default (≥ 1).
    #[arg(long, default_value_t = 1.0, global = true)]
    pub slower: f64,
    /// Maximum API+CDN requests per UTC day, across runs.
    #[arg(long, default_value_t = 20_000, global = true)]
    pub daily_budget: u64,
    /// Verbose logging.
    #[arg(long, short, global = true)]
    pub verbose: bool,
    /// Command (default: tui).
    #[command(subcommand)]
    pub cmd: Option<Cmd>,
}

/// Selection target.
#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum MarkArg {
    /// Archive selection.
    Archive,
    /// Delete selection.
    Delete,
}

/// Export format.
#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum ExportFormat {
    /// JSON Lines.
    Jsonl,
    /// Apache Parquet.
    Parquet,
}

/// Commands.
#[derive(Debug, Subcommand)]
pub enum Cmd {
    /// Store your user token in the OS keyring (hidden prompt).
    Login,
    /// Remove the stored token.
    Logout,
    /// Read-only check of every endpoint ostrakon uses (~10 requests).
    Probe,
    /// Post a small marked test set into one DM (for live validation).
    #[command(hide = true)]
    LiveTestSeed {
        /// DM or group DM channel id.
        channel: Snowflake,
        /// Actually post (otherwise only describe).
        #[arg(long)]
        yes: bool,
    },
    /// Fetch identity, your DMs and group DMs, and friends.
    Discover {
        /// Also list servers and their channels (outside the supported scope:
        /// ostrakon archives and deletes DMs and group DMs).
        #[arg(long, hide = true)]
        servers: bool,
        /// Only these servers (with --servers).
        #[arg(long = "guild", hide = true)]
        guilds: Vec<Snowflake>,
    },
    /// Find closed DMs (not in your DM list) via read-only lookups of every
    /// known user and the DM-wide search. Nothing is opened on Discord.
    FindClosedDms {
        /// Skip the per-user DM lookups.
        #[arg(long)]
        no_lookup: bool,
        /// Skip the DM-wide search for your own messages.
        #[arg(long)]
        no_search: bool,
        /// Stop the search after this many pages (25 messages each).
        #[arg(long)]
        max_search_pages: Option<u32>,
        /// Start the DM-wide search over instead of continuing where an
        /// interrupted one stopped.
        #[arg(long)]
        restart_search: bool,
    },
    /// List known channels.
    Channels,
    /// Fetch messages (+media) into staging, incrementally.
    Fetch {
        /// Channel ids.
        channels: Vec<Snowflake>,
        /// All DMs and group DMs.
        #[arg(long)]
        all_dms: bool,
        /// Every readable channel of these servers (outside the supported scope).
        #[arg(long = "guild", hide = true)]
        guilds: Vec<Snowflake>,
        /// Only your own messages in this server or DM channel, via search.
        #[arg(long, hide = true)]
        mine_in: Option<Snowflake>,
        /// Only retry media that was never downloaded (no message paging).
        #[arg(long)]
        retry_media: bool,
        /// Re-page whole channels to capture edits and deletions.
        #[arg(long)]
        refresh: bool,
        /// Also fetch full reactor lists (expensive).
        #[arg(long)]
        reactions: bool,
        /// Do not download media.
        #[arg(long)]
        no_media: bool,
        /// Do not follow threads.
        #[arg(long)]
        no_threads: bool,
        /// Stop at messages older than this date (YYYY-MM-DD).
        #[arg(long)]
        since: Option<String>,
        /// At most this many pages (×100 messages) per channel.
        #[arg(long)]
        max_pages: Option<u32>,
    },
    /// Fetch profiles, avatars and banners of friends and DM partners.
    People,
    /// Mark or unmark messages for archiving or deletion.
    Select {
        /// Which selection.
        #[arg(value_enum)]
        mark: MarkArg,
        /// Unmark instead.
        #[arg(long)]
        clear: bool,
        /// Messages in this channel (default: all channels).
        #[arg(long)]
        channel: Option<Snowflake>,
        /// Only your own messages.
        #[arg(long)]
        mine: bool,
        /// Only messages with media.
        #[arg(long)]
        media: bool,
        /// Full-text phrase.
        #[arg(long)]
        text: Option<String>,
        /// Explicit message ids.
        #[arg(long = "id")]
        ids: Vec<Snowflake>,
        /// Only messages that are already archived.
        #[arg(long)]
        archived: bool,
    },
    /// Seal selected staged messages (and all context) into a new bundle.
    Commit {
        /// Free-text note stored in the manifest.
        #[arg(long, default_value = "")]
        note: String,
    },
    /// Check which delete-marked (or given) messages still exist on Discord.
    CheckLive {
        /// Explicit ids (default: delete-marked).
        #[arg(long = "id")]
        ids: Vec<Snowflake>,
    },
    /// Plan (default) or execute deletion of delete-marked messages.
    Delete {
        /// Actually delete (asks for typed confirmation).
        #[arg(long)]
        execute: bool,
        /// Skip the confirmation prompt.
        #[arg(long, requires = "execute")]
        yes: bool,
        /// Allow deleting others' messages where you have Manage Messages
        /// (server channels only, which are outside the supported scope).
        #[arg(long, hide = true)]
        allow_moderation_deletes: bool,
    },
    /// Verify every bundle's checksums and records.
    Verify {
        /// Also re-hash every referenced blob.
        #[arg(long)]
        rehash_blobs: bool,
    },
    /// Rebuild the index from bundles and staging.
    Reindex,
    /// Show fields/types the strict models do not cover yet.
    Gaps,
    /// List everything in scope not yet captured and sealed (no network).
    Audit {
        /// List every item, not just the first few per section.
        #[arg(long)]
        all: bool,
    },
    /// List interrupted jobs (they resume when the same command runs again).
    Jobs {
        /// Forget all saved progress, so the next run starts over.
        #[arg(long)]
        discard: bool,
    },
    /// Compare this archive with another archive or with an extracted Discord
    /// data package, and list every difference. Offline; changes nothing.
    /// Fails if any difference is left unexplained.
    #[command(group(clap::ArgGroup::new("reference").required(true).args(["with", "package"])))]
    Compare {
        /// The other archive's directory.
        #[arg(long)]
        with: Option<PathBuf>,
        /// Extracted data package directory (contains `Messages/index.json`).
        #[arg(long)]
        package: Option<PathBuf>,
    },
    /// Archive statistics.
    Stats,
    /// Export the current message view (derived, not archival).
    Export {
        /// Format.
        #[arg(value_enum)]
        format: ExportFormat,
        /// Output file.
        out: PathBuf,
        /// Only archived messages.
        #[arg(long)]
        archived_only: bool,
    },
    /// Write a .tar.zst of the archival parts (bundles + referenced blobs).
    Pack {
        /// Output file.
        out: PathBuf,
    },
    /// Delete blobs nothing references (e.g. previews never committed).
    Gc {
        /// Only report.
        #[arg(long)]
        dry_run: bool,
    },
    /// Discover closed DMs from an extracted Discord data package.
    ImportPackage {
        /// Extracted package directory (contains `Messages/index.json`).
        dir: PathBuf,
    },
    /// Interactive terminal UI.
    Tui,
    /// Stage a `note.erratum` about records already sealed in a bundle.
    #[command(hide = true)]
    Erratum {
        /// Affected bundle id.
        #[arg(long)]
        bundle: String,
        /// Short identifier, unique per bundle.
        #[arg(long)]
        slug: String,
        /// Affected record type.
        #[arg(long = "type")]
        record_type: String,
        /// Affected representation.
        #[arg(long, default_value = "full")]
        representation: String,
        /// Affected envelope paths (repeatable).
        #[arg(long = "field")]
        fields: Vec<String>,
        /// What is wrong.
        #[arg(long)]
        description: String,
    },
}

/// Entry point.
pub fn main() -> ExitCode {
    let cli = Cli::parse();
    let filter = if cli.verbose { "info" } else { "warn" };
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(filter)),
        )
        .with_writer(std::io::stderr)
        .try_init();
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        },
    }
}

/// Network settings from CLI flags.
pub fn net_settings(cli: &Cli) -> NetSettings {
    let mut net = NetSettings {
        daily_budget: cli.daily_budget,
        ..Default::default()
    };
    if let Ok(base) = std::env::var("OSTRAKON_API_BASE") {
        // Test hook: point at a local fake Discord. Pacing is still enforced
        // unless OSTRAKON_UNPACED_TESTS is also set.
        let loopback =
            base.starts_with("http://127.0.0.1:") || base.starts_with("http://localhost:");
        net.api_base = base;
        // Unpaced mode is honoured only against a loopback fake server, never Discord.
        if loopback && std::env::var_os("OSTRAKON_UNPACED_TESTS").is_some() {
            net.pacing = ostrakon_discord::client::Pacing::unpaced_for_tests();
            return net;
        }
    }
    let f = cli.slower.max(1.0);
    let p = net.pacing;
    net.pacing = ostrakon_discord::client::Pacing {
        read: p.read.mul_f64(f),
        write: p.write.mul_f64(f),
        search: p.search.mul_f64(f),
        cdn: p.cdn.mul_f64(f),
        jitter: p.jitter.mul_f64(f),
    }
    .at_least_conservative();
    net
}

fn parse_date(s: &str) -> anyhow::Result<Snowflake> {
    let d: jiff::civil::Date = s
        .parse()
        .with_context(|| format!("bad date {s:?}, expected YYYY-MM-DD"))?;
    let ts = d.to_zoned_datetime(jiff::tz::TimeZone::UTC)?.timestamp();
    Ok(Snowflake::from_timestamp(ts))
}

/// Run `f` with a client; always records request usage, and wires Ctrl-C to cancel.
fn with_client<T>(
    ws: &Workspace,
    net: &NetSettings,
    f: impl FnOnce(&Arc<Client>) -> anyhow::Result<T>,
) -> anyhow::Result<T> {
    let token = crate::token::load()?;
    let client = engine::make_client(ws, token, net)?;
    let cancel = client.cancel_flag();
    let _ = ctrlc::set_handler(move || {
        eprintln!("\ncancelling after the current request…");
        cancel.store(true, Ordering::Relaxed);
    });
    let r = f(&client);
    engine::record_usage(ws, &client)?;
    r
}

fn run(cli: Cli) -> anyhow::Result<()> {
    let net = net_settings(&cli);
    let rep = StderrReporter;
    let cmd = cli.cmd.unwrap_or(Cmd::Tui);
    match cmd {
        Cmd::Login => return crate::token::login(),
        Cmd::Logout => return crate::token::logout(),
        // Never opens the archive for writing (or creates one).
        Cmd::Compare {
            ref with,
            ref package,
        } => {
            let r = match (with, package) {
                (Some(other), _) => engine::compare::compare_archives(&cli.archive, other)?,
                (None, Some(dir)) => engine::compare::compare_package(&cli.archive, dir)?,
                (None, None) => anyhow::bail!("give --with or --package"),
            };
            return print_comparison(&r);
        },
        _ => {},
    }
    let mut ws = match Workspace::open(&cli.archive) {
        Ok(ws) => ws,
        // Read-only commands still work while a fetch is writing.
        Err(e)
            if matches!(
                cmd,
                Cmd::Tui
                    | Cmd::Audit { .. }
                    | Cmd::Stats
                    | Cmd::Gaps
                    | Cmd::Jobs { discard: false }
            ) && is_locked(&e) =>
        {
            eprintln!("note: another ostrakon process is writing; showing a read-only view");
            Workspace::open_read_only(&cli.archive)?
        },
        Err(e) => return Err(e),
    };
    match cmd {
        Cmd::Login | Cmd::Logout | Cmd::Compare { .. } => {},
        Cmd::Probe => with_client(&ws, &net, |c| probe(c))?,
        Cmd::Erratum {
            bundle,
            slug,
            record_type,
            representation,
            fields,
            description,
        } => {
            engine::errata::record(
                &ws,
                &bundle,
                &slug,
                &record_type,
                &representation,
                fields,
                &description,
            )?;
            println!("erratum staged; it is sealed with the next commit");
        },
        Cmd::LiveTestSeed { channel, yes } => {
            if !yes {
                println!(
                    "Would post 5 messages containing {:?} into {channel} (text + reaction, edited, image, file, reply), 7 write requests. Re-run with --yes.",
                    engine::live_test::MARKER
                );
                return Ok(());
            }
            let r = with_client(&ws, &net, |c| engine::live_test::seed(c, channel, &rep))?;
            for id in r.messages {
                println!("{id}");
            }
        },
        Cmd::Discover { servers, guilds } => {
            let opts = engine::discover::DiscoverOptions {
                servers,
                guild_channels: servers,
                only_guilds: guilds,
            };
            let r = with_client(&ws, &net, |c| {
                engine::discover::discover(&ws, c, &opts, &rep)
            })?;
            println!(
                "{} DMs/group DMs, {} relationships, {} servers, {} server channels",
                r.private_channels, r.relationships, r.guilds, r.guild_channels
            );
        },
        Cmd::Channels => {
            for c in ws.index.channels()? {
                let place = c
                    .guild_name
                    .clone()
                    .unwrap_or_else(|| kind_name(c.kind).into());
                println!(
                    "{:>20}  {:<12} {:<24} {:<32} msgs={} archived={} pending={}{}",
                    c.id.to_string(),
                    kind_name(c.kind),
                    truncate(&place, 24),
                    truncate(&c.display, 32),
                    c.messages,
                    c.sealed,
                    c.pending,
                    if c.backfill_done { " complete" } else { "" }
                );
            }
        },
        Cmd::Fetch {
            channels,
            all_dms,
            guilds,
            mine_in,
            refresh,
            retry_media,
            reactions,
            no_media,
            no_threads,
            since,
            max_pages,
        } => {
            let mut opts = engine::fetch::FetchOptions {
                refresh,
                reactions,
                threads: !no_threads,
                max_pages,
                ..Default::default()
            };
            opts.fetch_media = !no_media;
            opts.since = since.as_deref().map(parse_date).transpose()?;
            if let Some(scope) = mine_in {
                let is_channel = ws
                    .index
                    .channel_view(scope)?
                    .is_some_and(|c| c.guild_id.is_none());
                let scope = if is_channel {
                    SearchScope::Channel(scope)
                } else {
                    SearchScope::Guild(scope)
                };
                let n = with_client(&ws, &net, |c| {
                    engine::fetch::fetch_mine(&ws, c, scope, &opts, &rep)
                })?;
                println!("{n} of your messages staged");
                return Ok(());
            }
            let mut targets = channels;
            for c in ws.index.channels()? {
                let dm = matches!(c.kind, channel_type::DM | channel_type::GROUP_DM);
                let in_guild = c.guild_id.is_some_and(|g| guilds.contains(&g))
                    && !channel_type::is_thread(c.kind);
                if (all_dms && dm) || in_guild {
                    targets.push(c.id);
                }
            }
            if targets.is_empty() {
                anyhow::bail!(
                    "nothing to fetch: give channel ids, --all-dms, --guild or --mine-in (run `discover` first)"
                );
            }
            if retry_media {
                let (n, failed) = with_client(&ws, &net, |c| {
                    engine::fetch::retry_media(&ws, c, &targets, &rep)
                })?;
                println!("{n} messages had missing media; {failed} downloads still failed");
                return Ok(());
            }
            let r = with_client(&ws, &net, |c| {
                engine::fetch::fetch_channels(&ws, c, &targets, &opts, &rep)
            })?;
            println!(
                "{} channels, {} messages seen, {} new records staged, {} channels failed",
                r.channels, r.messages, r.new_records, r.failed
            );
        },
        Cmd::People => {
            let n = with_client(&ws, &net, |c| engine::people::fetch_people(&ws, c, &rep))?;
            println!("{n} profiles staged");
        },
        Cmd::Select {
            mark,
            clear,
            channel,
            mine,
            media,
            text,
            ids,
            archived,
        } => {
            let mark = match mark {
                MarkArg::Archive => Mark::Archive,
                MarkArg::Delete => Mark::Delete,
            };
            let ids = if ids.is_empty() {
                let author = if mine {
                    Some(
                        ws.me()?
                            .ok_or_else(|| anyhow::anyhow!("run `discover` first"))?,
                    )
                } else {
                    None
                };
                let f = MessageFilter {
                    author,
                    has_media: media,
                    text,
                    sealed: archived,
                    ..Default::default()
                };
                ws.index.message_ids(channel, &f)?
            } else {
                ids
            };
            ws.index.tx(|ix| ix.set_mark(&ids, mark, !clear))?;
            println!(
                "{} {} messages",
                if clear { "unmarked" } else { "marked" },
                ids.len()
            );
        },
        Cmd::Commit { note } => {
            let r = engine::commit::commit(&mut ws, &note, &rep)?;
            for m in &r.missing_media {
                eprintln!("warning: media not fetched for {m}");
            }
            match r.bundle_id {
                Some(id) => println!(
                    "sealed bundle {id}: {} records, {} messages",
                    r.records, r.messages
                ),
                None => println!("nothing new to seal"),
            }
        },
        Cmd::CheckLive { ids } => {
            let ids = if ids.is_empty() {
                ws.index.marked(Mark::Delete)?
            } else {
                ids
            };
            let r = with_client(&ws, &net, |c| engine::live::check_live(&ws, c, &ids, &rep))?;
            println!("{} live, {} gone ({} requests)", r.live, r.gone, r.requests);
            if r.checked_before > 0 {
                println!(
                    "{} more were checked before the interruption",
                    r.checked_before
                );
            }
        },
        Cmd::Delete {
            execute,
            yes,
            allow_moderation_deletes,
        } => {
            let ids = ws.index.marked(Mark::Delete)?;
            let plan = engine::delete::plan(&ws, &ids, allow_moderation_deletes)?;
            for (k, n) in plan.summary() {
                println!("{n:>8}  {k}");
            }
            let n = plan.deletable().count();
            if !execute {
                println!(
                    "dry run: {n} messages would be deleted. Re-run with --execute to delete."
                );
                return Ok(());
            }
            if n == 0 {
                println!("nothing to delete");
                return Ok(());
            }
            if !yes {
                eprint!(
                    "This permanently deletes {n} messages from Discord. Type {n} to confirm: "
                );
                let mut line = String::new();
                std::io::stdin().read_line(&mut line)?;
                if line.trim() != n.to_string() {
                    anyhow::bail!("not confirmed");
                }
            }
            let r = with_client(&ws, &net, |c| engine::delete::execute(&ws, c, &plan, &rep))?;
            let c = engine::commit::commit(&mut ws, "deletion audit records", &rep)?;
            println!(
                "{} deleted, {} already gone, {} failed, {} skipped at the last check; {} replies archived first; {} conversations",
                r.deleted, r.already_gone, r.failed, r.skipped, r.replies_archived, r.conversations
            );
            if let Some(b) = c.bundle_id {
                println!("remaining audit records sealed in {b}");
            }
        },
        Cmd::Verify { rehash_blobs } => {
            let problems = engine::maintenance::verify(&ws, rehash_blobs, &rep)?;
            if problems.is_empty() {
                println!("OK: {} bundles verified", ws.repo.bundles()?.len());
            } else {
                for p in &problems {
                    println!("PROBLEM {p}");
                }
                anyhow::bail!("{} problems", problems.len());
            }
        },
        Cmd::Reindex => {
            let r = ws.reindex()?;
            println!(
                "{} bundles, {} sealed records, {} staged records",
                r.bundles, r.sealed, r.staged
            );
            for v in &r.unsupported {
                eprintln!("skipped (newer format; upgrade ostrakon): {v}");
            }
        },
        Cmd::FindClosedDms {
            no_lookup,
            no_search,
            max_search_pages,
            restart_search,
        } => {
            let opts = engine::closed::ClosedDmOptions {
                lookup: !no_lookup,
                search: !no_search,
                max_search_pages,
                restart_search,
            };
            let r = with_client(&ws, &net, |c| {
                engine::closed::find_closed_dms(&ws, c, &opts, &rep)
            })?;
            println!(
                "{} users looked up: {} closed DMs found",
                r.looked_up,
                r.found_by_lookup.len()
            );
            println!(
                "DM search: {} pages{}{}: {} more conversations found",
                r.search_pages,
                r.search_total
                    .map(|t| format!(" of {} of your messages", t))
                    .unwrap_or_default(),
                if r.search_finished {
                    " (complete)"
                } else {
                    " (stopped early)"
                },
                r.found_by_search.len()
            );
            if !(r.found_by_lookup.is_empty() && r.found_by_search.is_empty()) {
                println!("Next: `fetch --all-dms --reactions`, then `select` and `commit`.");
            }
        },
        Cmd::Audit { all } => print_audit(&engine::audit::audit(&ws)?, all),
        Cmd::Jobs { discard } => {
            if discard {
                let n = ws.index.jobs_discard_all()?;
                println!("forgot the progress of {n} interrupted jobs");
            } else {
                let jobs = ws.index.unfinished_jobs()?;
                if jobs.is_empty() {
                    println!("no interrupted jobs");
                }
                for j in jobs {
                    println!(
                        "{}: started {}, {} steps done (run the same command again to resume)",
                        j.job, j.started_at, j.items_done
                    );
                }
            }
        },
        Cmd::Gaps => {
            let gaps = ws.index.gaps()?;
            if gaps.is_empty() {
                println!("no gaps: every captured record matches the strict models");
            }
            for g in gaps {
                println!(
                    "{:>6}  {}  {}  {}\n        e.g. {}",
                    g.count, g.record_type, g.path, g.message, g.example_key
                );
            }
        },
        Cmd::Stats => {
            let s = ws.index.stats()?;
            println!("records {} (unsealed {})", s.records, s.unsealed);
            println!("messages {} (archived {})", s.messages, s.messages_sealed);
            println!(
                "channels {}  users {}  blobs {}  gap kinds {}",
                s.channels, s.users, s.blobs, s.gaps
            );
            println!("bundles {}", ws.repo.bundles()?.len());
            println!(
                "requests today {} / {}",
                ws.index.requests_on(&engine::today())?,
                net.daily_budget
            );
        },
        Cmd::Export {
            format,
            out,
            archived_only,
        } => {
            let n = match format {
                ExportFormat::Jsonl => engine::export::export_jsonl(&ws, &out, archived_only)?,
                #[cfg(feature = "parquet")]
                ExportFormat::Parquet => engine::export::export_parquet(&ws, &out, archived_only)?,
                #[cfg(not(feature = "parquet"))]
                ExportFormat::Parquet => anyhow::bail!("built without the `parquet` feature"),
            };
            println!("{n} messages written to {}", out.display());
        },
        Cmd::Pack { out } => {
            let n = engine::maintenance::pack(&ws, &out, &rep)?;
            println!("{n} bundles packed into {}", out.display());
        },
        Cmd::Gc { dry_run } => {
            let (f, b) = engine::maintenance::gc(&ws, dry_run)?;
            println!(
                "{} {f} unreferenced blobs ({b} bytes)",
                if dry_run { "would remove" } else { "removed" }
            );
        },
        Cmd::ImportPackage { dir } => {
            let n = with_client(&ws, &net, |c| {
                engine::maintenance::import_package(&ws, c, &dir, &rep)
            })?;
            println!(
                "{} DMs and group DMs in the package: {} previously unknown ones captured, {} refused by Discord (recorded), {} failed; {} server channels skipped (out of scope)",
                n.conversations,
                n.discovered,
                n.refused.len(),
                n.failed,
                n.server_channels
            );
            if n.failed > 0 {
                anyhow::bail!("{} lookups failed; run again to retry them", n.failed);
            }
        },
        Cmd::Tui => crate::tui::run(ws, net)?,
    }
    Ok(())
}

/// Every difference on its own line (tab-separated: why, what, id, detail),
/// then the totals.
fn print_comparison(r: &engine::compare::Comparison) -> anyhow::Result<()> {
    use std::io::Write;
    let mut out = std::io::BufWriter::new(std::io::stdout().lock());
    let mut totals = std::collections::BTreeMap::new();
    for d in &r.differences {
        writeln!(out, "{d}")?;
        *totals.entry((d.why, d.what)).or_insert(0u64) += 1;
    }
    writeln!(out)?;
    for (what, here, there) in &r.compared {
        writeln!(out, "compared {what}: {here} here, {there} there")?;
    }
    for ((why, what), n) in totals {
        writeln!(out, "{n:>8}  {}  {}", why.as_str(), what.as_str())?;
    }
    writeln!(
        out,
        "{} differences, {} unexplained",
        r.differences.len(),
        r.unexplained()
    )?;
    out.flush()?;
    if r.unexplained() > 0 {
        anyhow::bail!("{} differences are unexplained", r.unexplained());
    }
    Ok(())
}

fn print_audit(a: &engine::audit::Audit, all: bool) {
    let limit = if all { usize::MAX } else { 5 };
    fn section<T>(title: &str, items: &[T], limit: usize, show: impl Fn(&T) -> String) {
        let mark = if items.is_empty() { "ok " } else { "!! " };
        println!("{mark}{title}: {}", items.len());
        for i in items.iter().take(limit) {
            println!("      {}", show(i));
        }
        if items.len() > limit {
            println!(
                "      … {} more (--all lists everything)",
                items.len() - limit
            );
        }
    }
    println!(
        "Conversations in scope (DMs, group DMs): {}",
        a.conversations
    );
    section(
        "conversations not fully fetched",
        &a.conversations_incomplete,
        limit,
        |(id, n, r)| format!("{n} ({id}): {r}"),
    );
    println!(
        "{}messages not archived (latest revision unsealed): {}",
        if a.messages_unsealed == 0 {
            "ok "
        } else {
            "!! "
        },
        a.messages_unsealed
    );
    section(
        "record types with unsealed records",
        &a.unsealed,
        limit,
        |(t, n)| format!("{t}: {n}"),
    );
    section(
        "media not downloaded",
        &a.media_missing,
        limit,
        |(m, k, r)| format!("message {m} {r}: {k}"),
    );
    println!(
        "    media gone at the source (refusal recorded, cannot be captured): {}",
        a.media_unavailable.len()
    );
    for (m, k, r, why) in a.media_unavailable.iter().take(limit) {
        println!("      message {m} {r} ({why}): {k}");
    }
    println!("Messages with reactions: {}", a.messages_with_reactions);
    section(
        "reactor and poll voter lists not captured",
        &a.reactors_missing,
        limit,
        |(m, p)| format!("message {m}: {p}"),
    );
    println!(
        "    reactor lists of messages already deleted (cannot be captured): {}",
        a.reactors_lost.len()
    );
    for (m, p) in a.reactors_lost.iter().take(limit) {
        println!("      message {m}: {p}");
    }
    println!("People you talk to: {}", a.people);
    section(
        "profiles never fetched",
        &a.profiles_never_fetched,
        limit,
        |id| id.to_string(),
    );
    println!(
        "    profiles Discord refused (recorded): {}",
        a.profiles_unavailable.len()
    );
    section(
        "current profile pictures, banners and group icons not archived",
        &a.pictures_missing,
        limit,
        |(id, what)| format!("{what} of {id}"),
    );
    println!(
        "    pictures gone at the source (recorded, cannot be captured): {}",
        a.pictures_unavailable.len()
    );
    for (id, what, why) in a.pictures_unavailable.iter().take(limit) {
        println!("      {what} of {id} ({why})");
    }
    println!(
        "{}private notes captured: {}",
        if a.notes_captured { "ok " } else { "!! " },
        if a.notes_captured {
            "yes"
        } else {
            "no (run `people`)"
        }
    );
    println!(
        "{}closed DMs searched: {}",
        if a.closed_dms_searched.is_some() {
            "ok "
        } else {
            "!! "
        },
        match &a.closed_dms_searched {
            Some(t) => format!("lookups and DM-wide search completed {t}"),
            None => "not yet (`find-closed-dms`)".into(),
        }
    );
    section(
        "people never checked for a closed DM (`find-closed-dms`)",
        &a.dm_lookups_missing,
        limit,
        |id| id.to_string(),
    );
    println!(
        "    people for whom Discord refused the DM lookup (recorded): {}",
        a.dm_lookups_refused.len()
    );
    for (id, status) in a.dm_lookups_refused.iter().take(limit) {
        println!("      {id} (HTTP {status})");
    }
    section(
        "your messages found by the DM search but not captured",
        &a.search_hits_missing,
        limit,
        |(c, m)| format!("message {m} in channel {c}"),
    );
    println!(
        "    data package conversations Discord refused (recorded, cannot be captured): {}",
        a.package_refused.len()
    );
    for (id, status) in a.package_refused.iter().take(limit) {
        println!("      channel {id} (HTTP {status})");
    }
    section(
        "bundles this build cannot read",
        &a.bundles_unreadable,
        limit,
        Clone::clone,
    );
    println!(
        "{}closed DMs: {}",
        if a.package_imported.is_some() {
            "ok "
        } else {
            "!! "
        },
        match &a.package_imported {
            Some(t) => format!("data package imported {t}"),
            None => "unknown until a Discord data package is imported (`import-package`)".into(),
        }
    );
    println!(
        "{}strict-model gaps: {}",
        if a.model_gaps == 0 { "ok " } else { "!! " },
        a.model_gaps
    );
    section(
        "interrupted jobs (rerun the same command to resume)",
        &a.unfinished_jobs,
        limit,
        |j| {
            format!(
                "{}: started {}, {} steps done",
                j.job, j.started_at, j.items_done
            )
        },
    );
    println!();
    if a.complete() {
        println!("COMPLETE: everything in scope is captured and sealed.");
    } else {
        println!("INCOMPLETE: see the !! lines above.");
    }
}

fn is_locked(e: &anyhow::Error) -> bool {
    e.chain().any(|c| {
        matches!(
            c.downcast_ref::<ostrakon_format::Error>(),
            Some(ostrakon_format::Error::Locked(_))
        )
    })
}

fn probe(c: &Client) -> anyhow::Result<()> {
    use reqwest_free::get_status;
    let me: serde_json::Value = c.get_json(
        "/users/@me",
        "/users/@me",
        ostrakon_discord::client::Class::Read,
    )?;
    let me_id = me
        .get("id")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_owned();
    println!(
        "OK   /users/@me  ({})",
        me.get("username").and_then(|v| v.as_str()).unwrap_or("?")
    );
    let dms: Vec<serde_json::Value> = c.get_json(
        "/users/@me/channels",
        "/users/@me/channels",
        ostrakon_discord::client::Class::Read,
    )?;
    println!("OK   /users/@me/channels  ({} channels)", dms.len());
    get_status(c, "/users/@me/relationships", "/users/@me/relationships");
    if let Some(d) = dms
        .first()
        .and_then(|d| d.get("id"))
        .and_then(|v| v.as_str())
    {
        get_status(
            c,
            &format!("/channels/{d}/messages?limit=1"),
            "/channels/{channel_id}/messages",
        );
        get_status(
            c,
            &format!("/channels/{d}/messages/search?author_id={me_id}"),
            "/channels/{channel_id}/messages/search",
        );
    }
    get_status(
        c,
        &format!("/users/{me_id}/profile"),
        "/users/{user_id}/profile",
    );
    println!("probe complete ({} requests)", c.requests_sent());
    Ok(())
}

mod reqwest_free {
    use ostrakon_discord::client::Class;
    use ostrakon_discord::client::Client;

    pub fn get_status(c: &Client, path: &str, route: &str) {
        let class = if route.contains("search") {
            Class::Search
        } else {
            Class::Read
        };
        match c.get_json::<serde_json::Value>(path, route, class) {
            Ok(_) => println!("OK   {route}"),
            Err(e) => println!("FAIL {route}: {e}"),
        }
    }
}

/// Short name for a channel type.
pub fn kind_name(k: u8) -> &'static str {
    match k {
        channel_type::DM => "dm",
        channel_type::GROUP_DM => "group-dm",
        channel_type::GUILD_TEXT => "text",
        channel_type::GUILD_VOICE => "voice",
        channel_type::GUILD_CATEGORY => "category",
        channel_type::GUILD_ANNOUNCEMENT => "announce",
        channel_type::ANNOUNCEMENT_THREAD
        | channel_type::PUBLIC_THREAD
        | channel_type::PRIVATE_THREAD => "thread",
        channel_type::GUILD_STAGE_VOICE => "stage",
        channel_type::GUILD_FORUM => "forum",
        channel_type::GUILD_MEDIA => "media",
        _ => "other",
    }
}

/// Truncate to `n` chars.
pub fn truncate(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_owned()
    } else {
        s.chars()
            .take(n.saturating_sub(1))
            .chain(std::iter::once('…'))
            .collect()
    }
}

#[allow(dead_code)]
fn _assert_reporter_object_safe(_: &dyn Reporter) {}

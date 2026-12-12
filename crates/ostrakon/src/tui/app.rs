//! TUI state and key handling.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::sync::mpsc::Receiver;
use std::sync::mpsc::Sender;

use std::collections::HashMap;

use crossterm::event::KeyCode;
use crossterm::event::KeyEvent;
use crossterm::event::KeyModifiers;
use crossterm::event::MouseButton;
use crossterm::event::MouseEvent;
use crossterm::event::MouseEventKind;
use ostrakon_discord::Snowflake;
use ostrakon_discord::client::ClientStatus;
use ostrakon_discord::model::view::channel_type;
use ostrakon_index::ChannelRow;
use ostrakon_index::Mark;
use ostrakon_index::MessageBlob;
use ostrakon_index::MessageFilter;
use ostrakon_index::MessageRow;
use ostrakon_index::PersonRow;
use ostrakon_index::Stats;
use ratatui::layout::Rect;

use super::jobs;
use super::jobs::JobEvent;
use super::jobs::JobKind;
use super::ui::Hits;
use crate::engine::NetSettings;
use crate::engine::Workspace;
use crate::engine::fetch::FetchOptions;

/// Rows loaded per window.
const WINDOW: u64 = 300;

/// Which pane has focus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    /// Channel tree.
    Channels,
    /// Message list.
    Messages,
}

/// What the right-hand pane shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InfoTab {
    /// The selected message.
    Message,
    /// The people in the open conversation.
    People,
}

/// A row in the channel tree.
#[derive(Debug, Clone)]
pub enum TreeItem {
    /// Section header (DMs, a server).
    Header(String),
    /// A channel (index into `channels`, indent depth).
    Channel(usize, u8),
}

/// Status filter cycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusFilter {
    /// Everything.
    All,
    /// Not yet archived (latest revision).
    Pending,
    /// Archived.
    Archived,
    /// Marked for archive.
    MarkedArchive,
    /// Marked for delete.
    MarkedDelete,
}

impl StatusFilter {
    fn next(self) -> Self {
        match self {
            Self::All => Self::Pending,
            Self::Pending => Self::Archived,
            Self::Archived => Self::MarkedArchive,
            Self::MarkedArchive => Self::MarkedDelete,
            Self::MarkedDelete => Self::All,
        }
    }
    /// Label.
    pub fn label(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Pending => "not archived",
            Self::Archived => "archived",
            Self::MarkedArchive => "marked:archive",
            Self::MarkedDelete => "marked:delete",
        }
    }
}

/// Modal dialogs.
pub enum Dialog {
    /// Help screen.
    Help,
    /// Commit confirmation.
    ConfirmCommit(u64),
    /// Deletion confirmation: summary, count, typed input, allow moderation.
    ConfirmDelete {
        lines: Vec<String>,
        count: usize,
        input: String,
        allow_mod: bool,
        ids: Vec<Snowflake>,
    },
    /// Text filter input.
    Search(String),
    /// Conversation finder input (filters the list as you type).
    FindChannel(String),
    /// Raw JSON of the selected message's latest revision.
    Raw(String, u16),
}

/// Detail of the selected message.
pub struct Detail {
    /// Revisions: (content, edited, sealed).
    pub revisions: Vec<(String, Option<String>, bool)>,
    /// Media.
    pub blobs: Vec<MessageBlob>,
    /// Reaction summary lines.
    pub reactions: Vec<String>,
    /// Embed titles/urls.
    pub embeds: Vec<String>,
    /// Reply target.
    pub reply_to: Option<String>,
    /// Raw JSON (latest).
    pub raw: String,
}

/// A running job.
pub struct RunningJob {
    /// Label.
    pub label: &'static str,
    /// Progress.
    pub progress: Option<(String, u64, Option<u64>)>,
    /// Client status, once a client exists.
    pub client: Option<Arc<Mutex<ClientStatus>>>,
    /// Cancel flag.
    pub cancel: Option<Arc<AtomicBool>>,
}

/// The whole UI state.
pub struct App {
    /// Workspace.
    pub ws: Workspace,
    /// Network settings.
    pub net: NetSettings,
    /// Account.
    pub me: Option<Snowflake>,
    /// Channels.
    pub channels: Vec<ChannelRow>,
    /// Tree rows.
    pub tree: Vec<TreeItem>,
    /// Selected tree row.
    pub tree_sel: usize,
    /// Channel being viewed.
    pub current: Option<Snowflake>,
    /// Focus.
    pub focus: Focus,
    /// Only own messages.
    pub mine_only: bool,
    /// Only with media.
    pub media_only: bool,
    /// Status filter.
    pub status: StatusFilter,
    /// Text filter.
    pub text: Option<String>,
    /// Total matching.
    pub total: u64,
    /// Loaded window.
    pub rows: Vec<MessageRow>,
    /// Window start.
    pub window_start: u64,
    /// Selected index.
    pub sel: u64,
    /// Range anchor.
    pub anchor: Option<u64>,
    /// Detail of selected.
    pub detail: Option<Detail>,
    /// Selected blob index for open/preview.
    pub blob_sel: usize,
    /// Show image preview.
    pub show_preview: bool,
    /// Dialog.
    pub dialog: Option<Dialog>,
    /// Log lines.
    pub log: VecDeque<String>,
    /// Running job.
    pub job: Option<RunningJob>,
    /// Stats.
    pub stats: Stats,
    /// Quit requested.
    pub quit: bool,
    /// Right pane tab.
    pub info: InfoTab,
    /// Everyone known, by id.
    pub persons: HashMap<Snowflake, PersonRow>,
    /// People in the open conversation.
    pub people: Vec<PersonRow>,
    /// Selected person.
    pub person_sel: usize,
    /// Human name per entry of `channels`.
    pub chan_names: Vec<String>,
    /// Lowercase search text per entry of `channels`.
    chan_hay: Vec<String>,
    /// Conversation filter.
    pub chan_filter: Option<String>,
    /// Where things were drawn last frame.
    pub hits: Hits,
    /// Last click (for click-again-to-open).
    last_click: Option<(Rect, u64)>,
    tx: Sender<JobEvent>,
    /// Job events.
    pub rx: Receiver<JobEvent>,
}

impl App {
    /// Build the app.
    pub fn new(ws: Workspace, net: NetSettings) -> anyhow::Result<Self> {
        let (tx, rx) = std::sync::mpsc::channel();
        let me = ws.me()?;
        let mut app = Self {
            ws,
            net,
            me,
            channels: vec![],
            tree: vec![],
            tree_sel: 0,
            current: None,
            focus: Focus::Channels,
            mine_only: false,
            media_only: false,
            status: StatusFilter::All,
            text: None,
            total: 0,
            rows: vec![],
            window_start: 0,
            sel: 0,
            anchor: None,
            detail: None,
            blob_sel: 0,
            show_preview: true,
            dialog: None,
            log: VecDeque::new(),
            job: None,
            stats: Stats::default(),
            quit: false,
            info: InfoTab::Message,
            persons: HashMap::new(),
            people: vec![],
            person_sel: 0,
            chan_names: vec![],
            chan_hay: vec![],
            chan_filter: None,
            hits: Hits::default(),
            last_click: None,
            tx,
            rx,
        };
        app.reload_all()?;
        if app.ws.read_only() {
            app.push_log("READ-ONLY view: another ostrakon process (e.g. a fetch) holds the archive. Browsing works; r reloads to see its progress.".into());
        }
        if app.channels.is_empty() {
            app.push_log("Empty archive. Press `d` to discover your account (needs `ostrakon login`). `?` for help.".into());
        }
        Ok(app)
    }

    /// Append to the log.
    pub fn push_log(&mut self, s: String) {
        self.log.push_back(s);
        while self.log.len() > 200 {
            self.log.pop_front();
        }
    }

    /// Reload everything from the index.
    pub fn reload_all(&mut self) -> anyhow::Result<()> {
        self.me = self.ws.me()?;
        self.stats = self.ws.index.stats()?;
        self.channels = self.ws.index.channels()?;
        self.load_people_index()?;
        self.build_tree();
        self.load_conversation_people()?;
        self.reload_messages(true)
    }

    /// Everyone's profile, conversation names and search text.
    fn load_people_index(&mut self) -> anyhow::Result<()> {
        self.persons.clear();
        self.chan_names.clear();
        self.chan_hay.clear();
        for c in &self.channels {
            let mut hay = c.display.to_lowercase();
            let mut name = c.display.clone();
            if matches!(c.kind, channel_type::DM | channel_type::GROUP_DM) {
                let ids = self.ws.index.channel_people(c.id, self.me)?;
                let mut names = Vec::new();
                for id in ids {
                    if !self.persons.contains_key(&id)
                        && let Some(p) = self.ws.index.person(id)?
                    {
                        self.persons.insert(id, p);
                    }
                    if let Some(p) = self.persons.get(&id) {
                        names.push(p.display());
                        for s in [&p.username, &p.global_name, &p.nickname, &p.legacy_username]
                            .into_iter()
                            .flatten()
                        {
                            hay.push(' ');
                            hay.push_str(&s.to_lowercase());
                        }
                    }
                }
                let channel_name = self
                    .ws
                    .index
                    .channel_view(c.id)?
                    .and_then(|v| v.name)
                    .filter(|n| !n.is_empty());
                if c.kind == channel_type::DM {
                    if let Some(n) = names.first() {
                        name = n.clone();
                    }
                } else if let Some(n) = channel_name {
                    name = n;
                } else if !names.is_empty() {
                    name = names.join(", ");
                }
                hay.push(' ');
                hay.push_str(&name.to_lowercase());
            }
            self.chan_names.push(name);
            self.chan_hay.push(hay);
        }
        Ok(())
    }

    fn load_conversation_people(&mut self) -> anyhow::Result<()> {
        self.people = match self.current {
            Some(c) => self
                .ws
                .index
                .channel_people(c, self.me)?
                .into_iter()
                .filter_map(|id| self.persons.get(&id).cloned())
                .collect(),
            None => Vec::new(),
        };
        self.person_sel = self.person_sel.min(self.people.len().saturating_sub(1));
        Ok(())
    }

    fn channel_matches(&self, i: usize) -> bool {
        match &self.chan_filter {
            None => true,
            Some(q) => {
                let hay = self.chan_hay.get(i).map_or("", String::as_str);
                q.to_lowercase()
                    .trim_start_matches('@')
                    .split_whitespace()
                    .all(|w| hay.contains(w))
            },
        }
    }

    fn build_tree(&mut self) {
        let mut tree = Vec::new();
        let dms: Vec<usize> = self
            .channels
            .iter()
            .enumerate()
            .filter(|(i, c)| {
                matches!(c.kind, channel_type::DM | channel_type::GROUP_DM)
                    && self.channel_matches(*i)
            })
            .map(|(i, _)| i)
            .collect();
        tree.push(TreeItem::Header(format!("Direct messages ({})", dms.len())));
        tree.extend(dms.into_iter().map(|i| TreeItem::Channel(i, 0)));
        let mut guild: Option<Snowflake> = None;
        for (i, c) in self.channels.iter().enumerate() {
            let Some(g) = c.guild_id else { continue };
            // Servers are out of scope: only show channels that hold messages.
            if channel_type::is_thread(c.kind) || c.messages == 0 || !self.channel_matches(i) {
                continue;
            }
            if guild != Some(g) {
                guild = Some(g);
                tree.push(TreeItem::Header(
                    c.guild_name
                        .clone()
                        .unwrap_or_else(|| format!("server {g}")),
                ));
            }
            tree.push(TreeItem::Channel(i, 0));
            for (j, t) in self.channels.iter().enumerate() {
                if channel_type::is_thread(t.kind) && t.parent_id == Some(c.id) {
                    tree.push(TreeItem::Channel(j, 1));
                }
            }
        }
        self.tree = tree;
        self.tree_sel = self.tree_sel.min(self.tree.len().saturating_sub(1));
    }

    /// The current filter.
    pub fn filter(&self) -> MessageFilter {
        MessageFilter {
            author: if self.mine_only { self.me } else { None },
            has_media: self.media_only,
            text: self.text.clone(),
            marked_archive: self.status == StatusFilter::MarkedArchive,
            marked_delete: self.status == StatusFilter::MarkedDelete,
            pending: self.status == StatusFilter::Pending,
            sealed: self.status == StatusFilter::Archived,
        }
    }

    /// Reload the message list (optionally resetting the cursor).
    pub fn reload_messages(&mut self, reset: bool) -> anyhow::Result<()> {
        let Some(ch) = self.current else {
            self.total = 0;
            self.rows.clear();
            self.detail = None;
            return Ok(());
        };
        let f = self.filter();
        self.total = self.ws.index.count_messages(Some(ch), &f)?;
        if reset {
            self.sel = 0;
            self.anchor = None;
        }
        self.sel = self.sel.min(self.total.saturating_sub(1));
        self.window_start = self.sel.saturating_sub(WINDOW / 2);
        self.rows = self
            .ws
            .index
            .messages(Some(ch), &f, self.window_start, WINDOW)?;
        self.load_detail()
    }

    fn ensure_window(&mut self) -> anyhow::Result<()> {
        if self.sel < self.window_start || self.sel >= self.window_start + self.rows.len() as u64 {
            self.reload_messages(false)?;
        }
        Ok(())
    }

    /// Selected row.
    pub fn selected(&self) -> Option<&MessageRow> {
        self.sel
            .checked_sub(self.window_start)
            .and_then(|i| self.rows.get(usize::try_from(i).ok()?))
    }

    fn load_detail(&mut self) -> anyhow::Result<()> {
        self.blob_sel = 0;
        let Some(m) = self.selected().cloned() else {
            self.detail = None;
            return Ok(());
        };
        let revs = self.ws.index.message_revisions(m.channel_id, m.id)?;
        let mut revisions = Vec::new();
        let mut raw = String::new();
        let mut reactions = Vec::new();
        let mut embeds = Vec::new();
        let mut reply_to = None;
        for (env, sealed) in &revs {
            let v: serde_json::Value = serde_json::from_str(env.data.get()).unwrap_or_default();
            revisions.push((
                v["content"].as_str().unwrap_or_default().to_owned(),
                v["edited_timestamp"].as_str().map(str::to_owned),
                *sealed,
            ));
            raw = serde_json::to_string_pretty(&v).unwrap_or_default();
            reactions = v["reactions"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .map(|r| {
                            format!(
                                "{} ×{}",
                                r["emoji"]["name"].as_str().unwrap_or("?"),
                                r["count"].as_u64().unwrap_or(0)
                            )
                        })
                        .collect()
                })
                .unwrap_or_default();
            embeds = v["embeds"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .map(|e| {
                            format!(
                                "[{}] {} {}",
                                e["type"].as_str().unwrap_or("embed"),
                                e["title"].as_str().unwrap_or(""),
                                e["url"].as_str().unwrap_or("")
                            )
                        })
                        .collect()
                })
                .unwrap_or_default();
            reply_to = v["referenced_message"]["content"].as_str().map(|c| {
                format!(
                    "{}: {}",
                    v["referenced_message"]["author"]["username"]
                        .as_str()
                        .unwrap_or("?"),
                    c
                )
            });
        }
        let blobs = self
            .ws
            .index
            .message_blobs(m.id)?
            .into_iter()
            .filter(|b| b.role != "avatar")
            .collect();
        self.detail = Some(Detail {
            revisions,
            blobs,
            reactions,
            embeds,
            reply_to,
            raw,
        });
        Ok(())
    }

    fn start(&mut self, kind: JobKind) {
        if self.job.is_some() {
            self.push_log("a job is already running (Esc cancels it)".into());
            return;
        }
        let label = kind.label();
        match jobs::spawn(&self.ws, self.net.clone(), kind, self.tx.clone()) {
            Ok(()) => {
                self.job = Some(RunningJob {
                    label,
                    progress: None,
                    client: None,
                    cancel: None,
                });
                self.push_log(format!("▶ {label}"));
            },
            Err(e) => self.push_log(format!("could not start {label}: {e}")),
        }
    }

    /// Drain job events. Returns true if anything changed.
    pub fn poll_jobs(&mut self) -> bool {
        let mut changed = false;
        while let Ok(ev) = self.rx.try_recv() {
            changed = true;
            match ev {
                JobEvent::Log(s) => self.push_log(s),
                JobEvent::Progress(l, d, t) => {
                    if let Some(j) = self.job.as_mut() {
                        j.progress = Some((l, d, t));
                    }
                },
                JobEvent::Client(s, c) => {
                    if let Some(j) = self.job.as_mut() {
                        j.client = Some(s);
                        j.cancel = Some(c);
                    }
                },
                JobEvent::Plan(lines, count) => {
                    let ids = self.ws.index.marked(Mark::Delete).unwrap_or_default();
                    let allow_mod = matches!(
                        self.dialog,
                        Some(Dialog::ConfirmDelete {
                            allow_mod: true,
                            ..
                        })
                    );
                    self.dialog = Some(Dialog::ConfirmDelete {
                        lines,
                        count,
                        input: String::new(),
                        allow_mod,
                        ids,
                    });
                },
                JobEvent::Done(r) => {
                    let label = self.job.take().map_or("job", |j| j.label);
                    match r {
                        Ok(s) => self.push_log(format!("✔ {label}: {s}")),
                        Err(e) => self.push_log(format!("✘ {label}: {e}")),
                    }
                    if let Err(e) = self.reload_all() {
                        self.push_log(format!("reload failed: {e}"));
                    }
                },
            }
        }
        changed
    }

    fn tree_channel(&self) -> Option<&ChannelRow> {
        match self.tree.get(self.tree_sel)? {
            TreeItem::Channel(i, _) => self.channels.get(*i),
            TreeItem::Header(_) => None,
        }
    }

    fn move_sel(&mut self, delta: i64) -> anyhow::Result<()> {
        match self.focus {
            Focus::Channels => {
                let n = self.tree.len() as i64;
                if n > 0 {
                    self.tree_sel = (self.tree_sel as i64 + delta).clamp(0, n - 1) as usize;
                }
            },
            Focus::Messages => {
                if self.total > 0 {
                    let n = self.total as i64;
                    self.sel = (self.sel as i64 + delta).clamp(0, n - 1) as u64;
                    self.ensure_window()?;
                    self.load_detail()?;
                }
            },
        }
        Ok(())
    }

    fn toggle_mark(&mut self, mark: Mark) -> anyhow::Result<()> {
        let ids: Vec<Snowflake> = match self.anchor.take() {
            Some(a) => {
                let (lo, hi) = (a.min(self.sel), a.max(self.sel));
                let rows = self
                    .ws
                    .index
                    .messages(self.current, &self.filter(), lo, hi - lo + 1)?;
                rows.into_iter().map(|r| r.id).collect()
            },
            None => self.selected().map(|r| r.id).into_iter().collect(),
        };
        let Some(first) = ids
            .first()
            .and_then(|id| self.ws.index.message(*id).ok().flatten())
        else {
            return Ok(());
        };
        let on = match mark {
            Mark::Archive => !first.mark_archive,
            Mark::Delete => !first.mark_delete,
        };
        let n = ids.len();
        self.ws.index.tx(|ix| ix.set_mark(&ids, mark, on))?;
        if n > 1 {
            self.push_log(format!(
                "{} {n} messages for {}",
                if on { "marked" } else { "unmarked" },
                mark_name(mark)
            ));
        }
        self.refresh_after_mark()
    }

    fn mark_all(&mut self, mark: Mark, on: bool) -> anyhow::Result<()> {
        let ids = self.ws.index.message_ids(self.current, &self.filter())?;
        let n = ids.len();
        self.ws.index.tx(|ix| ix.set_mark(&ids, mark, on))?;
        self.push_log(format!(
            "{} {n} matching messages for {}",
            if on { "marked" } else { "unmarked" },
            mark_name(mark)
        ));
        self.refresh_after_mark()
    }

    fn refresh_after_mark(&mut self) -> anyhow::Result<()> {
        let sel = self.sel;
        self.channels = self.ws.index.channels()?;
        self.reload_messages(false)?;
        self.sel = sel.min(self.total.saturating_sub(1));
        self.ensure_window()?;
        self.load_detail()
    }

    /// The media blob selected in the detail pane.
    pub fn selected_blob(&self) -> Option<&MessageBlob> {
        self.detail
            .as_ref()
            .and_then(|d| d.blobs.get(self.blob_sel))
    }

    fn open_blob(&mut self) {
        let Some(b) = self.selected_blob().cloned() else {
            self.push_log("no media on this message".into());
            return;
        };
        let Some(sha) = &b.sha256 else {
            self.push_log("media not fetched yet (press f to fetch this channel)".into());
            return;
        };
        // Blobs have no extension; open a named temporary copy so viewers pick the right app.
        let ext = b
            .filename
            .as_deref()
            .and_then(|f| f.rsplit_once('.').map(|(_, e)| e.to_owned()))
            .or_else(|| {
                b.content_type
                    .as_deref()
                    .and_then(|c| c.split('/').nth(1))
                    .map(|s| s.split(';').next().unwrap_or(s).to_owned())
            })
            .unwrap_or_else(|| "bin".into());
        let dir = std::env::temp_dir().join("ostrakon-open");
        let dest = dir.join(format!("{}.{ext}", &sha[..16]));
        let res = std::fs::create_dir_all(&dir)
            .and_then(|()| {
                if dest.exists() {
                    Ok(0)
                } else {
                    std::fs::copy(self.ws.repo.blobs().path(sha), &dest)
                }
            })
            .map_err(anyhow::Error::from)
            .and_then(|_| open::that_detached(&dest).map_err(anyhow::Error::from));
        match res {
            Ok(()) => self.push_log(format!("opened {}", dest.display())),
            Err(e) => self.push_log(format!("open failed: {e}")),
        }
    }

    /// Handle a key.
    pub fn on_key(&mut self, k: KeyEvent) -> anyhow::Result<()> {
        if let Some(d) = self.dialog.take() {
            return self.on_dialog_key(d, k);
        }
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        if self.ws.read_only() && writes(k.code) {
            self.push_log(
                "read-only: another ostrakon process is writing the archive; quit it (or wait) to change anything".into(),
            );
            return Ok(());
        }
        match k.code {
            KeyCode::Char('q') => self.quit = true,
            KeyCode::Char('c') if ctrl => self.quit = true,
            KeyCode::Esc => {
                if let Some(c) = self.job.as_ref().and_then(|j| j.cancel.clone()) {
                    c.store(true, Ordering::Relaxed);
                    self.push_log("cancelling…".into());
                } else {
                    self.anchor = None;
                }
            },
            KeyCode::Char('?') => self.dialog = Some(Dialog::Help),
            KeyCode::Tab | KeyCode::BackTab => {
                self.focus = if self.focus == Focus::Channels {
                    Focus::Messages
                } else {
                    Focus::Channels
                };
            },
            KeyCode::Left | KeyCode::Char('h') => self.focus = Focus::Channels,
            KeyCode::Right | KeyCode::Char('l') => self.focus = Focus::Messages,
            KeyCode::Down | KeyCode::Char('j') => self.move_sel(1)?,
            KeyCode::Up | KeyCode::Char('k') => self.move_sel(-1)?,
            KeyCode::PageDown => self.move_sel(20)?,
            KeyCode::PageUp => self.move_sel(-20)?,
            KeyCode::Char('g') | KeyCode::Home => self.move_sel(i64::MIN / 2)?,
            KeyCode::Char('G') | KeyCode::End => self.move_sel(i64::MAX / 2)?,
            KeyCode::Enter if self.focus == Focus::Channels => self.open_tree_selection()?,
            KeyCode::Enter => {
                if let Some(d) = &self.detail {
                    self.dialog = Some(Dialog::Raw(d.raw.clone(), 0));
                }
            },
            KeyCode::Char('d') => self.start(JobKind::Discover),
            KeyCode::Char('f') => {
                let target = match self.focus {
                    Focus::Channels => self.tree_channel().map(|c| c.id),
                    Focus::Messages => self.current,
                };
                if let Some(id) = target {
                    self.start(JobKind::Fetch(vec![id], FetchOptions::default()));
                }
            },
            KeyCode::Char('F') => {
                let ids: Vec<Snowflake> = self
                    .channels
                    .iter()
                    .filter(|c| matches!(c.kind, channel_type::DM | channel_type::GROUP_DM))
                    .map(|c| c.id)
                    .collect();
                self.start(JobKind::Fetch(ids, FetchOptions::default()));
            },
            KeyCode::Char('R') => {
                if let Some(id) = self.current {
                    self.start(JobKind::Fetch(
                        vec![id],
                        FetchOptions {
                            refresh: true,
                            ..Default::default()
                        },
                    ));
                }
            },
            KeyCode::Char('P') => self.start(JobKind::People),
            KeyCode::Char('V') => self.start(JobKind::Verify),
            KeyCode::Char(' ') => self.toggle_mark(Mark::Archive)?,
            KeyCode::Char('x') => self.toggle_mark(Mark::Delete)?,
            KeyCode::Char('v') => {
                self.anchor = if self.anchor.is_some() {
                    None
                } else {
                    Some(self.sel)
                };
            },
            KeyCode::Char('a') => self.mark_all(Mark::Archive, true)?,
            KeyCode::Char('A') => self.mark_all(Mark::Archive, false)?,
            KeyCode::Char('X') => self.mark_all(Mark::Delete, true)?,
            KeyCode::Char('U') => self.mark_all(Mark::Delete, false)?,
            KeyCode::Char('m') => {
                self.mine_only = !self.mine_only;
                self.reload_messages(true)?;
            },
            KeyCode::Char('M') => {
                self.media_only = !self.media_only;
                self.reload_messages(true)?;
            },
            KeyCode::Char('s') => {
                self.status = self.status.next();
                self.reload_messages(true)?;
            },
            KeyCode::Char('/') if self.focus == Focus::Channels || self.current.is_none() => {
                self.focus = Focus::Channels;
                self.dialog = Some(Dialog::FindChannel(
                    self.chan_filter.clone().unwrap_or_default(),
                ));
            },
            KeyCode::Char('/') => {
                self.dialog = Some(Dialog::Search(self.text.clone().unwrap_or_default()))
            },
            KeyCode::Char('i') => {
                self.info = match self.info {
                    InfoTab::Message => InfoTab::People,
                    InfoTab::People => InfoTab::Message,
                };
            },
            KeyCode::Char('c') => {
                let n = self.ws.index.marked(Mark::Archive)?.len() as u64;
                self.dialog = Some(Dialog::ConfirmCommit(n));
            },
            KeyCode::Char('L') => {
                let mut ids = self.ws.index.marked(Mark::Delete)?;
                if ids.is_empty() {
                    ids = self.selected().map(|r| r.id).into_iter().collect();
                }
                self.start(JobKind::CheckLive(ids));
            },
            KeyCode::Char('D') => {
                let ids = self.ws.index.marked(Mark::Delete)?;
                if ids.is_empty() {
                    self.push_log(
                        "nothing marked for deletion (x marks, X marks all matching)".into(),
                    );
                } else {
                    self.start(JobKind::PlanDelete(ids, false));
                }
            },
            KeyCode::Char('o') => self.open_blob(),
            KeyCode::Char(']') => self.cycle_item(1),
            KeyCode::Char('[') => self.cycle_item(-1),
            KeyCode::Char('p') => self.show_preview = !self.show_preview,
            KeyCode::Char('r') => self.reload_all()?,
            _ => {},
        }
        Ok(())
    }

    fn on_dialog_key(&mut self, d: Dialog, k: KeyEvent) -> anyhow::Result<()> {
        match d {
            Dialog::Help => {},
            Dialog::FindChannel(mut s) => {
                match k.code {
                    KeyCode::Enter => {},
                    KeyCode::Esc => s.clear(),
                    KeyCode::Backspace => {
                        s.pop();
                        self.dialog = Some(Dialog::FindChannel(s.clone()));
                    },
                    KeyCode::Char(c) => {
                        s.push(c);
                        self.dialog = Some(Dialog::FindChannel(s.clone()));
                    },
                    _ => self.dialog = Some(Dialog::FindChannel(s.clone())),
                }
                self.chan_filter = if s.trim().is_empty() { None } else { Some(s) };
                self.build_tree();
                // Select the first match.
                if let Some(i) = self
                    .tree
                    .iter()
                    .position(|t| matches!(t, TreeItem::Channel(..)))
                {
                    self.tree_sel = i;
                }
            },
            Dialog::Raw(s, scroll) => match k.code {
                KeyCode::Esc | KeyCode::Char('q') | KeyCode::Enter => {},
                KeyCode::Down | KeyCode::Char('j') => {
                    self.dialog = Some(Dialog::Raw(s, scroll.saturating_add(1)))
                },
                KeyCode::Up | KeyCode::Char('k') => {
                    self.dialog = Some(Dialog::Raw(s, scroll.saturating_sub(1)))
                },
                KeyCode::PageDown => self.dialog = Some(Dialog::Raw(s, scroll.saturating_add(20))),
                KeyCode::PageUp => self.dialog = Some(Dialog::Raw(s, scroll.saturating_sub(20))),
                _ => {},
            },
            Dialog::ConfirmCommit(_) => {
                if matches!(k.code, KeyCode::Char('y') | KeyCode::Enter) {
                    self.start(JobKind::Commit);
                }
            },
            Dialog::Search(mut s) => match k.code {
                KeyCode::Enter => {
                    self.text = if s.trim().is_empty() { None } else { Some(s) };
                    self.reload_messages(true)?;
                },
                KeyCode::Esc => {},
                KeyCode::Backspace => {
                    s.pop();
                    self.dialog = Some(Dialog::Search(s));
                },
                KeyCode::Char(c) => {
                    s.push(c);
                    self.dialog = Some(Dialog::Search(s));
                },
                _ => self.dialog = Some(Dialog::Search(s)),
            },
            Dialog::ConfirmDelete {
                lines,
                count,
                mut input,
                allow_mod,
                ids,
            } => match k.code {
                KeyCode::Esc => self.push_log("deletion cancelled".into()),
                KeyCode::Enter => {
                    if count > 0 && input.trim() == count.to_string() {
                        self.start(JobKind::Delete(ids, allow_mod));
                    } else {
                        self.push_log("confirmation did not match; nothing deleted".into());
                    }
                },
                KeyCode::Tab => {
                    // Toggle moderation deletes and re-plan.
                    self.dialog = Some(Dialog::ConfirmDelete {
                        lines,
                        count,
                        input,
                        allow_mod: !allow_mod,
                        ids: ids.clone(),
                    });
                    self.start(JobKind::PlanDelete(ids, !allow_mod));
                },
                KeyCode::Backspace => {
                    input.pop();
                    self.dialog = Some(Dialog::ConfirmDelete {
                        lines,
                        count,
                        input,
                        allow_mod,
                        ids,
                    });
                },
                KeyCode::Char(c) if c.is_ascii_digit() => {
                    input.push(c);
                    self.dialog = Some(Dialog::ConfirmDelete {
                        lines,
                        count,
                        input,
                        allow_mod,
                        ids,
                    });
                },
                _ => {
                    self.dialog = Some(Dialog::ConfirmDelete {
                        lines,
                        count,
                        input,
                        allow_mod,
                        ids,
                    })
                },
            },
        }
        Ok(())
    }
}

impl App {
    fn open_tree_selection(&mut self) -> anyhow::Result<()> {
        if let Some(c) = self.tree_channel() {
            self.current = Some(c.id);
            self.focus = Focus::Messages;
            self.person_sel = 0;
            self.load_conversation_people()?;
            self.reload_messages(true)?;
        }
        Ok(())
    }

    fn cycle_item(&mut self, delta: i64) {
        let (n, sel) = match self.info {
            InfoTab::Message => (
                self.detail.as_ref().map_or(0, |d| d.blobs.len()),
                &mut self.blob_sel,
            ),
            InfoTab::People => (self.people.len(), &mut self.person_sel),
        };
        if n > 0 {
            *sel = (*sel as i64 + delta).rem_euclid(n as i64) as usize;
        }
    }

    /// Blob to preview: the selected person's avatar (People tab) or the
    /// selected image attachment (Message tab).
    pub fn preview_sha(&self) -> Option<String> {
        match self.info {
            InfoTab::People => self.people.get(self.person_sel)?.avatar_sha.clone(),
            InfoTab::Message => self
                .selected_blob()
                .filter(|b| {
                    b.content_type
                        .as_deref()
                        .is_some_and(|c| c.starts_with("image/"))
                })
                .and_then(|b| b.sha256.clone()),
        }
    }

    /// Handle a mouse event against what was drawn last.
    pub fn on_mouse(&mut self, m: MouseEvent) -> anyhow::Result<()> {
        let at = |r: &Rect| r.contains(ratatui::layout::Position::new(m.column, m.row));
        if let Some(d) = self.dialog.take() {
            match (m.kind, &d) {
                (MouseEventKind::ScrollDown, Dialog::Raw(s, sc)) => {
                    self.dialog = Some(Dialog::Raw(s.clone(), sc.saturating_add(3)));
                },
                (MouseEventKind::ScrollUp, Dialog::Raw(s, sc)) => {
                    self.dialog = Some(Dialog::Raw(s.clone(), sc.saturating_sub(3)));
                },
                // A click outside closes read-only dialogs; inputs stay open.
                (MouseEventKind::Down(MouseButton::Left), Dialog::Help | Dialog::Raw(..))
                    if self.hits.dialog.is_some_and(|r| !at(&r)) || matches!(d, Dialog::Help) => {},
                _ => self.dialog = Some(d),
            }
            return Ok(());
        }
        let hits = self.hits.clone();
        match m.kind {
            MouseEventKind::ScrollDown | MouseEventKind::ScrollUp => {
                let delta = if m.kind == MouseEventKind::ScrollDown {
                    3
                } else {
                    -3
                };
                if at(&hits.channels) {
                    self.focus = Focus::Channels;
                    self.move_sel(delta)?;
                } else if at(&hits.messages) {
                    self.focus = Focus::Messages;
                    self.move_sel(delta)?;
                } else if at(&hits.detail) {
                    self.cycle_item(delta.signum());
                }
            },
            MouseEventKind::Down(MouseButton::Left) => {
                if let Some((_, key)) = hits.buttons.iter().find(|(r, _)| at(r)) {
                    return self.on_key(KeyEvent::new(*key, KeyModifiers::NONE));
                }
                if let Some((_, tab)) = hits.tabs.iter().find(|(r, _)| at(r)) {
                    self.info = *tab;
                    return Ok(());
                }
                if let Some((r, i)) = hits.people.iter().find(|(r, _)| at(r)) {
                    self.person_sel = *i;
                    self.last_click = Some((*r, *i as u64));
                    return Ok(());
                }
                if let Some((r, i)) = hits.blobs.iter().find(|(r, _)| at(r)) {
                    let again = self.last_click == Some((*r, *i as u64)) && self.blob_sel == *i;
                    self.blob_sel = *i;
                    self.last_click = Some((*r, *i as u64));
                    if again {
                        self.open_blob();
                    }
                    return Ok(());
                }
                if at(&hits.channels) {
                    let row = hits.channels_offset + usize::from(m.row - hits.channels.y);
                    if row < self.tree.len() {
                        self.focus = Focus::Channels;
                        self.tree_sel = row;
                        self.open_tree_selection()?;
                    }
                } else if at(&hits.messages) {
                    let idx = hits.messages_first + u64::from(m.row - hits.messages.y);
                    if idx < self.total {
                        self.focus = Focus::Messages;
                        self.sel = idx;
                        self.ensure_window()?;
                        self.load_detail()?;
                        self.info = InfoTab::Message;
                    }
                }
            },
            _ => {},
        }
        Ok(())
    }
}

/// Keys whose action writes the archive or index, or calls Discord.
fn writes(k: KeyCode) -> bool {
    matches!(
        k,
        KeyCode::Char(
            'd' | 'f'
                | 'F'
                | 'R'
                | 'P'
                | 'V'
                | ' '
                | 'x'
                | 'v'
                | 'a'
                | 'A'
                | 'X'
                | 'U'
                | 'c'
                | 'L'
                | 'D'
        )
    )
}

fn mark_name(m: Mark) -> &'static str {
    match m {
        Mark::Archive => "archive",
        Mark::Delete => "deletion",
    }
}

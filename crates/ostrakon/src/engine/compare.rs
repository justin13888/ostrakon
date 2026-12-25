//! Offline, read-only comparison of an archive with another archive or with
//! an extracted Discord data package.
//!
//! Every difference becomes one [`Difference`]; none is merged or left out.
//! Each carries an explanation only when the compared data itself proves one;
//! otherwise it is [`Why::Unexplained`] and must be looked at by a person.
//!
//! Both sides are read from `bundles/` and `staging/`, never from the index:
//! the index is a derived cache, and a bug in it must not hide a difference.
//! Nothing is written, locked or created on either side.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::collections::HashMap;
use std::path::Path;

use jiff::Timestamp;
use ostrakon_discord::Snowflake;
use ostrakon_discord::capture::BlobFetched;
use ostrakon_discord::capture::DOWNLOAD_FAILED;
use ostrakon_discord::capture::DOWNLOAD_REFUSED;
use ostrakon_discord::capture::media_refs;
use ostrakon_discord::model::view::ChannelView;
use ostrakon_discord::model::view::MessageView;
use ostrakon_discord::model::view::UserView;
use ostrakon_discord::model::view::channel_type;
use ostrakon_discord::profile::url_key;
use ostrakon_format::envelope::Envelope;
use ostrakon_format::repo::Repo;
use ostrakon_format::repo::journal_records;
use ostrakon_format::repo::list_journals;
use serde_json::Value;

use super::maintenance::package_channels;
use super::maintenance::package_dir;
use super::maintenance::package_kind_in_scope;

/// What kind of thing differs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum What {
    /// The input itself: a bundle or record that could not be read.
    Input,
    /// A conversation.
    Channel,
    /// A message.
    Message,
    /// A message's text.
    Content,
    /// A message's attachments.
    Attachment,
    /// A message's reactions, or who reacted or voted.
    Reaction,
    /// A person: profile, relationship, note.
    Person,
    /// Downloaded media.
    Blob,
}

impl What {
    /// Name in the output.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Input => "input",
            Self::Channel => "channel",
            Self::Message => "message",
            Self::Content => "content",
            Self::Attachment => "attachment",
            Self::Reaction => "reaction",
            Self::Person => "person",
            Self::Blob => "blob",
        }
    }
}

/// Why two sides differ, as far as the data proves it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Why {
    /// Nothing in the data explains it: a bug until shown otherwise.
    Unexplained,
    /// Belongs to a server channel (out of scope).
    ServerChannel,
    /// Discord no longer returned it when this archive read the place where
    /// it was, or this archive recorded it as gone.
    DeletedSince,
    /// The source refused or failed to deliver it (recorded).
    GoneAtSource,
    /// It changed on Discord between the two observations.
    ChangedSince,
    /// Only this archive has it; nothing is missing here.
    OnlyHere,
}

impl Why {
    /// Name in the output.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unexplained => "UNEXPLAINED",
            Self::ServerChannel => "server-channel",
            Self::DeletedSince => "deleted-since",
            Self::GoneAtSource => "gone-at-source",
            Self::ChangedSince => "changed-since",
            Self::OnlyHere => "only-here",
        }
    }
}

/// One difference.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Difference {
    /// Explanation.
    pub why: Why,
    /// Kind of thing.
    pub what: What,
    /// What exactly: ids.
    pub id: String,
    /// The two values, and the evidence for the explanation.
    pub detail: String,
}

impl std::fmt::Display for Difference {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}\t{}\t{}\t{}",
            self.why.as_str(),
            self.what.as_str(),
            self.id,
            self.detail
        )
    }
}

/// The result of a comparison.
#[derive(Debug, Default)]
pub struct Comparison {
    /// How much of each kind was compared: (what, here, there).
    pub compared: Vec<(&'static str, usize, usize)>,
    /// Every difference, unexplained ones first.
    pub differences: Vec<Difference>,
}

impl Comparison {
    /// Differences nothing in the data explains.
    pub fn unexplained(&self) -> usize {
        self.differences
            .iter()
            .filter(|d| d.why == Why::Unexplained)
            .count()
    }

    fn add(&mut self, why: Why, what: What, id: impl Into<String>, detail: impl Into<String>) {
        self.differences.push(Difference {
            why,
            what,
            id: id.into(),
            detail: detail.into(),
        });
    }

    fn finish(mut self) -> Self {
        self.differences.sort();
        self
    }
}

/// A message as compared: its current view.
struct Msg {
    channel: Snowflake,
    author: Snowflake,
    kind: u8,
    edited: Option<String>,
    content: String,
    /// Attachment identity (`<channel>/<attachment>/<filename>` of its URL),
    /// including attachments of forwarded messages → media key.
    attachments: BTreeMap<String, String>,
    /// Emoji → (count, normal, burst).
    reactions: BTreeMap<String, (u64, Option<u64>, Option<u64>)>,
    observed: Timestamp,
    /// The view is from a full object, not a reduced or search form.
    full: bool,
    /// Every place it had in a message listing.
    places: Vec<Place>,
    /// Texts of earlier revisions.
    history: Vec<String>,
}

/// Where Discord put a message in a listing (newest first).
#[derive(Clone)]
struct Place {
    path: String,
    index: u64,
    count: u64,
    at: Timestamp,
}

impl Place {
    /// The page was asked for with this cursor, e.g. `before=123`.
    fn cursor(&self, name: &str, id: Snowflake) -> bool {
        let want = format!("{name}={id}");
        self.path.split('&').any(|q| q == want)
    }
    fn last(&self) -> bool {
        self.index + 1 == self.count
    }
}

struct Chan {
    kind: u8,
    recipients: BTreeSet<Snowflake>,
    observed: Timestamp,
}

struct Blob {
    sha256: String,
    size: u64,
    role: &'static str,
    observed: Timestamp,
}

struct Latest<T> {
    at: Timestamp,
    value: T,
}

/// Everything compared, read from an archive's records.
#[derive(Default)]
struct Snapshot {
    account: Option<String>,
    problems: Vec<String>,
    channels: BTreeMap<Snowflake, Chan>,
    messages: BTreeMap<Snowflake, Msg>,
    /// Message ids per channel, ascending.
    by_channel: HashMap<Snowflake, BTreeSet<Snowflake>>,
    /// Reactor and voter lists: record key → (complete, user ids).
    voters: BTreeMap<String, Latest<(bool, BTreeSet<Snowflake>)>>,
    profiles: BTreeMap<Snowflake, Timestamp>,
    relationships: BTreeMap<Snowflake, Latest<(u64, Option<String>)>>,
    notes: Option<Latest<BTreeMap<Snowflake, String>>>,
    users: BTreeMap<Snowflake, Timestamp>,
    blobs: BTreeMap<String, Blob>,
    /// Absence key → every (when, reason, HTTP status).
    absent: HashMap<String, Vec<(Timestamp, String, u64)>>,
    /// Media key → messages that reference it.
    media: HashMap<String, Vec<Snowflake>>,
    /// Message listings that came back empty: path → when.
    ends: HashMap<String, Timestamp>,
    first: Option<Timestamp>,
    last: Option<Timestamp>,
}

fn newer<T>(slot: &mut Option<Latest<T>>, at: Timestamp, value: T) {
    if slot.as_ref().is_none_or(|o| at >= o.at) {
        *slot = Some(Latest { at, value });
    }
}

fn user_ids(v: &Value) -> BTreeSet<Snowflake> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|u| u["id"].as_str()?.parse().ok())
        .collect()
}

/// `<channel>/<attachment>/<filename>` of an attachment URL: the part that
/// is the same however the link was signed.
fn attachment_id(url: &str) -> String {
    let base = url.split(['?', '#']).next().unwrap_or(url);
    match base.split_once("/attachments/") {
        Some((_, rest)) => rest.to_owned(),
        None => base.to_owned(),
    }
}

/// A text as one line: JSON-quoted.
fn quote(s: &str) -> String {
    Value::from(s).to_string()
}

impl Snapshot {
    fn read(root: &Path) -> anyhow::Result<Self> {
        let repo = Repo::open_read_only(root)
            .map_err(|e| anyhow::anyhow!("opening archive at {}: {e}", root.display()))?;
        let mut s = Self::default();
        let (bundles, skipped) = repo.bundle_scan()?;
        s.problems.extend(skipped);
        for b in &bundles {
            for r in b.records() {
                match r {
                    Ok(env) => s.record(&env)?,
                    Err(e) => s.problems.push(format!("{}: {e}", b.manifest.bundle_id)),
                }
            }
        }
        if repo.staging_dir().is_dir() {
            for j in list_journals(&repo.staging_dir())? {
                for r in journal_records(&j)? {
                    match r {
                        Ok(env) => s.record(&env)?,
                        Err(e) => s.problems.push(format!("staging: {e}")),
                    }
                }
            }
        }
        for (key, b) in &s.blobs {
            let p = repo.blobs().path(&b.sha256);
            match std::fs::metadata(&p) {
                Ok(m) if m.len() == b.size => {},
                Ok(m) => s.problems.push(format!(
                    "blob {} ({key}): file has {} bytes, record says {}",
                    b.sha256,
                    m.len(),
                    b.size
                )),
                Err(_) => s
                    .problems
                    .push(format!("blob {} ({key}): file missing", b.sha256)),
            }
        }
        for (id, m) in &s.messages {
            s.by_channel.entry(m.channel).or_default().insert(*id);
        }
        Ok(s)
    }

    fn user(&mut self, u: &UserView, at: Timestamp) {
        let t = self.users.entry(u.id).or_insert(at);
        *t = (*t).max(at);
    }

    fn record(&mut self, env: &Envelope) -> anyhow::Result<()> {
        let at = env.observed_at;
        self.first = Some(self.first.map_or(at, |f| f.min(at)));
        self.last = Some(self.last.map_or(at, |l| l.max(at)));
        if let Some(a) = env.source.get("account").and_then(Value::as_str) {
            self.account = Some(a.to_owned());
        }
        let data = env.data.get();
        let json = || serde_json::from_str::<Value>(data);
        match env.record_type.as_str() {
            "discord.channel" => match serde_json::from_str::<ChannelView>(data) {
                Ok(c) => {
                    for u in &c.recipients {
                        self.user(u, at);
                    }
                    if self.channels.get(&c.id).is_none_or(|o| at >= o.observed) {
                        self.channels.insert(
                            c.id,
                            Chan {
                                kind: c.kind,
                                recipients: c.recipients.iter().map(|u| u.id).collect(),
                                observed: at,
                            },
                        );
                    }
                },
                Err(e) => self.problems.push(format!("{}: {e}", env.key)),
            },
            "discord.message" => match serde_json::from_str::<MessageView>(data) {
                Ok(m) => self.message(env, &m),
                Err(e) => self.problems.push(format!("{}: {e}", env.key)),
            },
            "discord.reaction_users" | "discord.poll_voters" => {
                let v = json()?;
                let value = (
                    v["complete"].as_bool() != Some(false),
                    user_ids(&v["users"]),
                );
                let mut slot = self.voters.remove(&env.key);
                newer(&mut slot, at, value);
                if let Some(l) = slot {
                    self.voters.insert(env.key.clone(), l);
                }
            },
            "discord.response" if data == "[]" => {
                if let Some(p) = env.source.get("path").and_then(Value::as_str) {
                    self.ends.insert(p.to_owned(), at);
                }
            },
            "discord.user" => {
                if let Ok(u) = serde_json::from_str::<UserView>(data) {
                    self.user(&u, at);
                }
            },
            "discord.user_profile" => {
                let id = env.key.rsplit(':').next().and_then(|s| s.parse().ok());
                match id {
                    Some(id) => {
                        if let Ok(u) = serde_json::from_value::<UserView>(json()?["user"].clone()) {
                            self.user(&u, at);
                        }
                        let t = self.profiles.entry(id).or_insert(at);
                        *t = (*t).max(at);
                    },
                    None => self.problems.push(format!("{}: bad key", env.key)),
                }
            },
            "discord.relationship" => {
                let v = json()?;
                if let Ok(u) = serde_json::from_value::<UserView>(v["user"].clone()) {
                    self.user(&u, at);
                }
                match v["id"].as_str().and_then(|s| s.parse().ok()) {
                    Some(id) => {
                        let value = (
                            v["type"].as_u64().unwrap_or(0),
                            v["nickname"].as_str().map(str::to_owned),
                        );
                        let mut slot = self.relationships.remove(&id);
                        newer(&mut slot, at, value);
                        if let Some(l) = slot {
                            self.relationships.insert(id, l);
                        }
                    },
                    None => self.problems.push(format!("{}: no user id", env.key)),
                }
            },
            "discord.notes" => {
                let v = json()?;
                let map = v
                    .as_object()
                    .into_iter()
                    .flatten()
                    .filter_map(|(k, n)| Some((k.parse().ok()?, n.as_str()?.to_owned())))
                    .collect();
                newer(&mut self.notes, at, map);
            },
            "blob.fetched" => {
                let b: BlobFetched = env.data_as()?;
                if self.blobs.get(&b.url_key).is_none_or(|o| at >= o.observed) {
                    self.blobs.insert(
                        b.url_key,
                        Blob {
                            sha256: b.sha256,
                            size: b.size,
                            role: b.role.as_str(),
                            observed: at,
                        },
                    );
                }
            },
            "observation.absent" => {
                let v = json()?;
                self.absent.entry(env.key.clone()).or_default().push((
                    at,
                    v["reason"].as_str().unwrap_or("").to_owned(),
                    v["http_status"].as_u64().unwrap_or(0),
                ));
            },
            "action.delete" => {
                let v = json()?;
                if v["phase"] == "result" && v["ok"] == true {
                    self.absent.entry(env.key.clone()).or_default().push((
                        at,
                        "deleted by this tool".into(),
                        0,
                    ));
                }
            },
            _ => {},
        }
        Ok(())
    }

    fn message(&mut self, env: &Envelope, m: &MessageView) {
        let at = env.observed_at;
        self.user(&m.author, at);
        for r in media_refs(m) {
            self.media.entry(url_key(&r.url)).or_default().push(m.id);
        }
        let full = env
            .source
            .get("representation")
            .and_then(Value::as_str)
            .unwrap_or("full")
            == "full";
        let item = &env.source["item"];
        let places = match (
            env.source.get("path").and_then(Value::as_str),
            item["index"].as_u64(),
            item["count"].as_u64(),
        ) {
            (Some(path), Some(index), Some(count)) => vec![Place {
                path: path.to_owned(),
                index,
                count,
                at,
            }],
            _ => Vec::new(),
        };
        let attachments = m
            .attachments
            .iter()
            .chain(
                m.message_snapshots
                    .iter()
                    .flatten()
                    .flat_map(|s| &s.message.attachments),
            )
            .map(|a| (attachment_id(&a.url), url_key(&a.url)))
            .collect();
        let reactions = m
            .reactions
            .iter()
            .map(|r| {
                let ident = match r.emoji.id {
                    Some(id) => id.to_string(),
                    None => r.emoji.name.clone().unwrap_or_default(),
                };
                let n = |k: &str| r.count_details.as_ref().and_then(|c| c[k].as_u64());
                (ident, (u64::from(r.count), n("normal"), n("burst")))
            })
            .collect();
        let new = Msg {
            channel: m.channel_id,
            author: m.author.id,
            kind: m.kind,
            edited: m.edited_timestamp.clone(),
            content: m.content.clone(),
            attachments,
            reactions,
            observed: at,
            full,
            places,
            history: Vec::new(),
        };
        match self.messages.get_mut(&m.id) {
            None => {
                self.messages.insert(m.id, new);
            },
            // The current view is the last full observation (FORMAT.md §8).
            Some(old) if (new.full, new.observed) >= (old.full, old.observed) => {
                let mut history = std::mem::take(&mut old.history);
                history.push(std::mem::take(&mut old.content));
                let mut places = std::mem::take(&mut old.places);
                places.extend(new.places.iter().cloned());
                *old = Msg {
                    history,
                    places,
                    ..new
                };
            },
            Some(old) => {
                old.places.extend(new.places);
                old.history.push(new.content);
            },
        }
    }

    fn in_scope(&self, channel: Snowflake) -> Option<bool> {
        self.channels
            .get(&channel)
            .map(|c| matches!(c.kind, channel_type::DM | channel_type::GROUP_DM))
    }

    /// The last recorded absence of `key`, in words.
    fn absence(&self, key: &str) -> Option<String> {
        let (at, reason, status) = self.absent.get(key)?.iter().max()?;
        Some(format!("{reason} (HTTP {status}) at {at}"))
    }

    /// Why media is unavailable, by the audit's rule: refused, or failed in
    /// attempts spread over time.
    fn blob_gone(&self, key: &str) -> Option<String> {
        let seen = self.absent.get(&format!("blob:{key}"))?;
        if let Some((at, _, status)) = seen
            .iter()
            .filter(|(_, r, s)| r == DOWNLOAD_REFUSED && !matches!(s, 408 | 425 | 429))
            .max()
        {
            return Some(format!("download refused (HTTP {status}) at {at}"));
        }
        let failed: Vec<_> = seen
            .iter()
            .filter(|(_, r, _)| r == DOWNLOAD_FAILED)
            .collect();
        let (first, last) = (failed.iter().min()?, failed.iter().max()?);
        (last.0.as_second() - first.0.as_second() >= ostrakon_index::SOURCE_FAILURE_SPREAD_SECS)
            .then(|| {
                format!(
                    "server failed (HTTP {}) in {} attempts from {} to {}",
                    last.2,
                    failed.len(),
                    first.0,
                    last.0
                )
            })
    }

    /// Evidence that message `id` was no longer in `channel` when this
    /// archive listed it: Discord returned its neighbours in adjacent places,
    /// or said there was nothing beyond the last one. A message this tool
    /// lost would leave a gap between the places instead.
    fn paged_past(&self, channel: Snowflake, id: Snowflake) -> Option<String> {
        let none = BTreeSet::new();
        let ids = self.by_channel.get(&channel).unwrap_or(&none);
        let older = ids.range(..id).next_back();
        let newer = ids.range(Snowflake(id.0.saturating_add(1))..).next();
        let places = |m: Option<&Snowflake>| -> &[Place] {
            m.and_then(|m| self.messages.get(m))
                .map_or(&[], |m| m.places.as_slice())
        };
        let (op, np) = (places(older), places(newer));
        let end = |cursor: String| {
            let path = format!("/channels/{channel}/messages?limit=100{cursor}");
            let at = *self.ends.get(&path)?;
            (id.timestamp() < at).then(|| format!("Discord returned nothing for {path} at {at}"))
        };
        let (older, newer) = match (older, newer) {
            (Some(o), Some(n)) => (*o, *n),
            // Older than the oldest: that one ended its page, and the next was empty.
            (None, Some(n)) => {
                return np
                    .iter()
                    .any(Place::last)
                    .then(|| end(format!("&before={n}")))
                    .flatten();
            },
            (Some(o), None) => {
                return op
                    .iter()
                    .any(|p| p.index == 0)
                    .then(|| end(format!("&after={o}")))
                    .flatten();
            },
            (None, None) => return end(String::new()),
        };
        let at = op.iter().find_map(|o| {
            np.iter().find_map(|n| {
                let same_page = o.path == n.path && o.count == n.count && o.index == n.index + 1;
                let next_older = o.index == 0 && o.cursor("before", newer) && n.last();
                let next_newer = n.last() && n.cursor("after", older) && o.index == 0;
                (same_page || next_older || next_newer).then(|| o.at.min(n.at))
            })
        })?;
        (id.timestamp() < at)
            .then(|| format!("Discord returned {older} and {newer} in adjacent places at {at}"))
    }
}

fn window(s: &Snapshot) -> String {
    match (s.first, s.last) {
        (Some(a), Some(b)) => format!("{a} to {b}"),
        _ => "no records".into(),
    }
}

fn only_here(s: &Snapshot, there_last: Option<Timestamp>, made: Option<Timestamp>) -> String {
    match (there_last, made) {
        (Some(l), Some(m)) if m > l => format!("created {m}, after the other side ended ({l})"),
        _ => format!("not in the other side; captured here ({})", window(s)),
    }
}

/// Why `channel`'s absence here is explained, given its kind on the other side.
fn missing_channel(here: &Snapshot, channel: Snowflake, in_scope: bool) -> (Why, String) {
    if !in_scope {
        return (Why::ServerChannel, "not a DM or group DM".into());
    }
    match here.absence(&format!("discord:channel:{channel}")) {
        Some(e) => (Why::GoneAtSource, e),
        None => (
            Why::Unexplained,
            "never captured, and no refusal recorded".into(),
        ),
    }
}

/// Why message `id`'s absence here is explained.
fn missing_message(
    here: &Snapshot,
    channel: Snowflake,
    id: Snowflake,
    in_scope: bool,
) -> (Why, String) {
    if !in_scope {
        return (Why::ServerChannel, "not a DM or group DM".into());
    }
    if !here.channels.contains_key(&channel) {
        return missing_channel(here, channel, in_scope);
    }
    if let Some(e) = here.absence(&format!("discord:message:{channel}:{id}")) {
        return (Why::DeletedSince, e);
    }
    match here.paged_past(channel, id) {
        Some(e) => (Why::DeletedSince, e),
        None => (
            Why::Unexplained,
            "not captured, and nothing shows it was gone".into(),
        ),
    }
}

/// Compare the archive at `here` with a reference archive at `there`.
pub fn compare_archives(here: &Path, there: &Path) -> anyhow::Result<Comparison> {
    let a = Snapshot::read(here)?;
    let b = Snapshot::read(there)?;
    let mut out = Comparison::default();
    if let (Some(x), Some(y)) = (&a.account, &b.account)
        && x != y
    {
        anyhow::bail!("the archives belong to different accounts ({x} and {y})");
    }
    for (side, s) in [("here", &a), ("there", &b)] {
        for p in &s.problems {
            out.add(Why::Unexplained, What::Input, side, p.clone());
        }
    }
    out.compared = vec![
        ("channels", a.channels.len(), b.channels.len()),
        ("messages", a.messages.len(), b.messages.len()),
        ("reactor and voter lists", a.voters.len(), b.voters.len()),
        ("people", a.users.len(), b.users.len()),
        ("profiles", a.profiles.len(), b.profiles.len()),
        (
            "relationships",
            a.relationships.len(),
            b.relationships.len(),
        ),
        ("media files", a.blobs.len(), b.blobs.len()),
    ];

    for (id, c) in &b.channels {
        let in_scope = b.in_scope(*id).unwrap_or(true);
        match a.channels.get(id) {
            None => {
                let (why, e) = missing_channel(&a, *id, in_scope);
                out.add(
                    why,
                    What::Channel,
                    id.to_string(),
                    format!("missing here: {e}"),
                );
            },
            Some(h) => {
                if h.kind != c.kind {
                    out.add(
                        Why::Unexplained,
                        What::Channel,
                        id.to_string(),
                        format!("type {} here, {} there", h.kind, c.kind),
                    );
                }
                for u in h.recipients.symmetric_difference(&c.recipients) {
                    let now = h.recipients.contains(u);
                    out.add(
                        if h.observed > c.observed {
                            Why::ChangedSince
                        } else {
                            Why::Unexplained
                        },
                        What::Channel,
                        id.to_string(),
                        format!(
                            "recipient {u} only {} (seen {} here, {} there)",
                            if now { "here" } else { "there" },
                            h.observed,
                            c.observed
                        ),
                    );
                }
            },
        }
    }
    for id in a.channels.keys().filter(|id| !b.channels.contains_key(id)) {
        let e = only_here(&a, b.last, None);
        out.add(Why::OnlyHere, What::Channel, id.to_string(), e);
    }

    for (id, m) in &b.messages {
        let name = format!("{}/{id}", m.channel);
        let Some(h) = a.messages.get(id) else {
            let in_scope = b
                .in_scope(m.channel)
                .or_else(|| a.in_scope(m.channel))
                .unwrap_or(true);
            let (why, e) = missing_message(&a, m.channel, *id, in_scope);
            out.add(
                why,
                What::Message,
                name,
                format!("missing here (author {}): {e}", m.author),
            );
            continue;
        };
        compare_message(&mut out, &a, *id, h, m);
    }
    for (id, m) in a
        .messages
        .iter()
        .filter(|(id, _)| !b.messages.contains_key(id))
    {
        let e = only_here(&a, b.last, Some(id.timestamp()));
        out.add(
            Why::OnlyHere,
            What::Message,
            format!("{}/{id}", m.channel),
            e,
        );
    }

    compare_voters(&mut out, &a, &b);
    compare_people(&mut out, &a, &b);
    compare_blobs(&mut out, &a, &b);
    Ok(out.finish())
}

fn compare_message(out: &mut Comparison, a: &Snapshot, id: Snowflake, h: &Msg, m: &Msg) {
    let name = format!("{}/{id}", m.channel);
    if (h.channel, h.author, h.kind) != (m.channel, m.author, m.kind) {
        out.add(
            Why::Unexplained,
            What::Message,
            name.clone(),
            format!(
                "channel/author/type {}/{}/{} here, {}/{}/{} there",
                h.channel, h.author, h.kind, m.channel, m.author, m.kind
            ),
        );
    }
    // Discord stamps edits; a later stamp here proves the change.
    let edited = h.observed > m.observed && h.edited.is_some() && h.edited != m.edited;
    if h.content != m.content {
        out.add(
            if edited || h.history.contains(&m.content) {
                Why::ChangedSince
            } else {
                Why::Unexplained
            },
            What::Content,
            name.clone(),
            format!(
                "here {} (edited {}), there {} (edited {})",
                quote(&h.content),
                h.edited.as_deref().unwrap_or("never"),
                quote(&m.content),
                m.edited.as_deref().unwrap_or("never")
            ),
        );
    }
    let here: BTreeSet<&String> = h.attachments.keys().collect();
    let there: BTreeSet<&String> = m.attachments.keys().collect();
    for x in here.symmetric_difference(&there) {
        let here = here.contains(x);
        out.add(
            if edited {
                Why::ChangedSince
            } else {
                Why::Unexplained
            },
            What::Attachment,
            name.clone(),
            format!("{x} only {}", if here { "here" } else { "there" }),
        );
    }
    let emoji: BTreeSet<&String> = h.reactions.keys().chain(m.reactions.keys()).collect();
    for e in emoji {
        let (x, y) = (h.reactions.get(e), m.reactions.get(e));
        if x == y {
            continue;
        }
        // Reactions carry no timestamp. They changed on Discord if this side
        // is the later look and is complete in itself: every reaction it
        // shows has a reactor list of that length.
        let consistent = h.observed > m.observed
            && h.reactions.iter().all(|(e, (_, n, s))| {
                [(n, ""), (s, ":burst")].into_iter().all(|(n, suffix)| {
                    n.is_some_and(|n| {
                        let key = format!("discord:reaction_users:{}:{id}:{e}{suffix}", h.channel);
                        n == 0
                            || a.voters
                                .get(&key)
                                .is_some_and(|l| l.value.0 && l.value.1.len() as u64 == n)
                    })
                })
            });
        let show = |r: Option<&(u64, Option<u64>, Option<u64>)>| {
            r.map_or("none".to_owned(), |(n, _, _)| n.to_string())
        };
        out.add(
            if consistent {
                Why::ChangedSince
            } else {
                Why::Unexplained
            },
            What::Reaction,
            format!("{name}/{e}"),
            format!(
                "{} here (seen {}), {} there (seen {})",
                show(x),
                h.observed,
                show(y),
                m.observed
            ),
        );
    }
}

fn compare_voters(out: &mut Comparison, a: &Snapshot, b: &Snapshot) {
    for (key, l) in &b.voters {
        // discord:<type>:<channel>:<message>:<what>[:burst]
        let mut parts = key.splitn(5, ':').skip(2);
        let ids = (
            parts.next().and_then(|s| s.parse::<Snowflake>().ok()),
            parts.next().and_then(|s| s.parse::<Snowflake>().ok()),
        );
        let (Some(channel), Some(message)) = ids else {
            out.add(
                Why::Unexplained,
                What::Input,
                "there",
                format!("bad key {key}"),
            );
            continue;
        };
        let what = parts.next().unwrap_or("");
        let (emoji, burst) = match what.strip_suffix(":burst") {
            Some(e) => (e, true),
            None => (what, false),
        };
        let is_poll = key.starts_with("discord:poll_voters:");
        let Some(h) = a.voters.get(key) else {
            let (why, e) = match a.messages.get(&message) {
                None => {
                    let scope = b.in_scope(channel).unwrap_or(true);
                    missing_message(a, channel, message, scope)
                },
                // Nobody is left: the later look at the message says so.
                Some(m)
                    if !is_poll
                        && m.observed > l.at
                        && m.reactions
                            .get(emoji)
                            .is_none_or(|(_, n, s)| (if burst { s } else { n }) == &Some(0)) =>
                {
                    (
                        Why::ChangedSince,
                        format!("the message no longer has this reaction at {}", m.observed),
                    )
                },
                Some(_) => (Why::Unexplained, "list never captured".into()),
            };
            for u in &l.value.1 {
                out.add(
                    why,
                    What::Reaction,
                    key.clone(),
                    format!("user {u} missing here: {e}"),
                );
            }
            if l.value.1.is_empty() {
                out.add(
                    why,
                    What::Reaction,
                    key.clone(),
                    format!("list missing here: {e}"),
                );
            }
            continue;
        };
        for u in h.value.1.symmetric_difference(&l.value.1) {
            let here = h.value.1.contains(u);
            out.add(
                if h.value.0 && h.at > l.at {
                    Why::ChangedSince
                } else {
                    Why::Unexplained
                },
                What::Reaction,
                key.clone(),
                format!(
                    "user {u} only {} (complete list read {} here, {} there)",
                    if here { "here" } else { "there" },
                    h.at,
                    l.at
                ),
            );
        }
    }
    for key in a.voters.keys().filter(|k| !b.voters.contains_key(*k)) {
        let e = only_here(a, b.last, None);
        out.add(Why::OnlyHere, What::Reaction, key.clone(), e);
    }
}

fn compare_people(out: &mut Comparison, a: &Snapshot, b: &Snapshot) {
    // Who a side knows through a DM or group DM, not only through a server.
    for u in b.users.keys().filter(|u| !a.users.contains_key(u)) {
        out.add(
            person_why(a, b, *u),
            What::Person,
            u.to_string(),
            "never seen here (author, recipient or profile)",
        );
    }
    for u in a.users.keys().filter(|u| !b.users.contains_key(u)) {
        let e = only_here(a, b.last, None);
        out.add(Why::OnlyHere, What::Person, u.to_string(), e);
    }
    for u in b.profiles.keys().filter(|u| !a.profiles.contains_key(u)) {
        let key = |account: &str| format!("discord:user_profile:{account}:{u}");
        let gone = a.account.as_deref().and_then(|x| a.absence(&key(x)));
        let (why, e) = match gone {
            Some(e) => (Why::GoneAtSource, e),
            None => (person_why(a, b, *u), "no refusal recorded".into()),
        };
        out.add(
            why,
            What::Person,
            u.to_string(),
            format!("profile missing here: {e}"),
        );
    }
    for u in a.profiles.keys().filter(|u| !b.profiles.contains_key(u)) {
        out.add(
            Why::OnlyHere,
            What::Person,
            u.to_string(),
            "profile only here",
        );
    }
    let ids: BTreeSet<_> = a
        .relationships
        .keys()
        .chain(b.relationships.keys())
        .collect();
    for u in ids {
        let (x, y) = (a.relationships.get(u), b.relationships.get(u));
        if x.map(|l| &l.value) == y.map(|l| &l.value) {
            continue;
        }
        let show = |r: Option<&Latest<(u64, Option<String>)>>| {
            r.map_or("none".to_owned(), |l| {
                format!(
                    "type {} nickname {}",
                    l.value.0,
                    l.value.1.as_deref().map_or("none".into(), quote)
                )
            })
        };
        // The relationship list is always read whole: a later list without
        // someone means the relationship ended.
        let later = a.relationships.values().map(|l| l.at).max()
            > b.relationships.values().map(|l| l.at).max();
        out.add(
            if later {
                Why::ChangedSince
            } else {
                Why::Unexplained
            },
            What::Person,
            u.to_string(),
            format!("relationship {} here, {} there", show(x), show(y)),
        );
    }
    let empty = BTreeMap::new();
    let (x, y) = (
        a.notes.as_ref().map_or(&empty, |l| &l.value),
        b.notes.as_ref().map_or(&empty, |l| &l.value),
    );
    let later = match (&a.notes, &b.notes) {
        (Some(x), Some(y)) => x.at > y.at,
        (Some(_), None) => true,
        _ => false,
    };
    note_differences(out, x, y, later);
}

fn note_differences(
    out: &mut Comparison,
    here: &BTreeMap<Snowflake, String>,
    there: &BTreeMap<Snowflake, String>,
    later: bool,
) {
    let ids: BTreeSet<_> = here.keys().chain(there.keys()).collect();
    for u in ids {
        let (x, y) = (here.get(u), there.get(u));
        if x != y {
            let show = |n: Option<&String>| n.map_or("none".into(), |n| quote(n));
            out.add(
                if later {
                    Why::ChangedSince
                } else {
                    Why::Unexplained
                },
                What::Person,
                u.to_string(),
                format!("note {} here, {} there", show(x), show(y)),
            );
        }
    }
}

/// Why a person known there is unknown here: every conversation that names
/// them there is itself explained, or they are only known from a server.
fn person_why(a: &Snapshot, b: &Snapshot, user: Snowflake) -> Why {
    let mut worst = Why::ServerChannel;
    let mut named = false;
    for (id, m) in b.messages.iter().filter(|(_, m)| m.author == user) {
        named = true;
        if b.in_scope(m.channel) == Some(false) {
            continue;
        }
        if a.messages.contains_key(id) {
            return Why::Unexplained;
        }
        match missing_message(a, m.channel, *id, true).0 {
            Why::Unexplained => return Why::Unexplained,
            w => worst = w,
        }
    }
    for (id, _) in b
        .channels
        .iter()
        .filter(|(_, c)| c.recipients.contains(&user))
    {
        named = true;
        if a.channels.contains_key(id) {
            worst = Why::ChangedSince;
            continue;
        }
        match missing_channel(a, *id, b.in_scope(*id).unwrap_or(true)).0 {
            Why::Unexplained => return Why::Unexplained,
            w => worst = w,
        }
    }
    if named { worst } else { Why::Unexplained }
}

fn compare_blobs(out: &mut Comparison, a: &Snapshot, b: &Snapshot) {
    for (key, y) in &b.blobs {
        let Some(x) = a.blobs.get(key) else {
            let (why, e) = missing_blob(a, b, key, y);
            out.add(
                why,
                What::Blob,
                key.clone(),
                format!(
                    "missing here ({}, {} bytes, sha256 {}): {e}",
                    y.role, y.size, y.sha256
                ),
            );
            continue;
        };
        if x.sha256 != y.sha256 {
            // Discord re-encodes proxied previews on demand; an attachment
            // or a hashed picture must never change under the same URL.
            out.add(
                if y.role == "embed_media" && x.observed > y.observed {
                    Why::ChangedSince
                } else {
                    Why::Unexplained
                },
                What::Blob,
                key.clone(),
                format!(
                    "{} bytes sha256 {} here, {} bytes sha256 {} there ({})",
                    x.size, x.sha256, y.size, y.sha256, y.role
                ),
            );
        }
    }
    for key in a.blobs.keys().filter(|k| !b.blobs.contains_key(*k)) {
        let e = only_here(a, b.last, None);
        out.add(Why::OnlyHere, What::Blob, key.clone(), e);
    }
}

fn missing_blob(a: &Snapshot, b: &Snapshot, key: &str, blob: &Blob) -> (Why, String) {
    if let Some(e) = a.blob_gone(key) {
        return (Why::GoneAtSource, e);
    }
    if a.media.contains_key(key) {
        return (
            Why::Unexplained,
            "a message captured here needs it, and no refusal is recorded".into(),
        );
    }
    if matches!(blob.role, "avatar" | "banner" | "icon") {
        // `.../avatars/<user>/<hash>.<ext>`: replaced if a later capture of
        // that user here shows another picture.
        let owner = key
            .rsplit('/')
            .nth(1)
            .and_then(|s| s.parse::<Snowflake>().ok());
        let seen = owner.and_then(|o| {
            let user = a.users.get(&o).max(a.profiles.get(&o));
            user.copied().or(a.channels.get(&o).map(|c| c.observed))
        });
        return match seen {
            Some(at) if at > blob.observed => (
                Why::ChangedSince,
                format!("no record here uses this picture; its owner was last seen at {at}"),
            ),
            _ => (
                match owner {
                    Some(o) if !a.users.contains_key(&o) => person_why(a, b, o),
                    _ => Why::Unexplained,
                },
                "its owner was not captured here".into(),
            ),
        };
    }
    let Some(users) = b.media.get(key) else {
        return (
            Why::Unexplained,
            "no message on either side references it".into(),
        );
    };
    let mut result = (Why::ServerChannel, String::new());
    for id in users {
        let Some(m) = b.messages.get(id) else {
            continue;
        };
        let (why, e) = match a.messages.get(id) {
            Some(h) if h.observed > m.observed => (
                Why::ChangedSince,
                format!("message {id} no longer uses it at {}", h.observed),
            ),
            Some(_) => (
                Why::Unexplained,
                format!("message {id} does not use it here"),
            ),
            None => {
                let scope = b.in_scope(m.channel).unwrap_or(true);
                let (w, e) = missing_message(a, m.channel, *id, scope);
                (w, format!("message {id}: {e}"))
            },
        };
        if why == Why::Unexplained {
            return (why, e);
        }
        result = (why, e);
    }
    result
}

/// A message in a data package.
#[derive(serde::Deserialize)]
#[serde(rename_all = "PascalCase")]
struct PackageMessage {
    #[serde(rename = "ID")]
    id: Value,
    timestamp: String,
    contents: String,
    #[serde(default)]
    attachments: Option<String>,
}

fn id_of(v: &Value) -> Option<Snowflake> {
    match v {
        Value::Number(n) => n.as_u64().map(Snowflake),
        Value::String(s) => s.parse().ok(),
        _ => None,
    }
}

/// Compare the archive at `here` with the Discord data package extracted at
/// `dir`. The package holds only your own messages (no media files, no
/// reactions, no embeds), so that is what is compared: channels, your
/// messages with text and attachments, relationships and notes.
pub fn compare_package(here: &Path, dir: &Path) -> anyhow::Result<Comparison> {
    let a = Snapshot::read(here)?;
    let mut out = Comparison::default();
    for p in &a.problems {
        out.add(Why::Unexplained, What::Input, "here", p.clone());
    }
    let user: Value = serde_json::from_str(&std::fs::read_to_string(
        package_dir(dir, "account")?.join("user.json"),
    )?)?;
    let me = id_of(&user["id"]).ok_or_else(|| anyhow::anyhow!("the package names no account"))?;
    if a.account.as_ref().is_some_and(|x| *x != me.to_string()) {
        anyhow::bail!("the package is for account {me}, the archive is not");
    }
    let messages = package_dir(dir, "messages")?;
    let channels = package_channels(dir)?;
    let mut seen = BTreeSet::new();
    let mut last: Option<Snowflake> = None;
    for (id, kind) in &channels {
        let in_scope = package_kind_in_scope(kind.as_deref());
        if !a.channels.contains_key(id) {
            let (why, e) = missing_channel(&a, *id, in_scope);
            out.add(
                why,
                What::Channel,
                id.to_string(),
                format!(
                    "missing here ({}): {e}",
                    kind.as_deref().unwrap_or("unknown type")
                ),
            );
        }
        // Older packages name the directory without the `c`.
        let file = [format!("c{id}"), id.to_string()]
            .iter()
            .map(|n| messages.join(n).join("messages.json"))
            .find(|p| p.is_file());
        let Some(file) = file else {
            out.add(
                Why::Unexplained,
                What::Input,
                "there",
                format!("channel {id} has no messages.json"),
            );
            continue;
        };
        let list: Vec<PackageMessage> = serde_json::from_str(&std::fs::read_to_string(&file)?)
            .map_err(|e| anyhow::anyhow!("{}: {e}", file.display()))?;
        for m in list {
            let Some(mid) = id_of(&m.id) else {
                out.add(
                    Why::Unexplained,
                    What::Input,
                    "there",
                    format!("channel {id}: bad message id {}", m.id),
                );
                continue;
            };
            seen.insert(mid);
            last = last.max(Some(mid));
            let name = format!("{id}/{mid}");
            let there: BTreeSet<String> = m
                .attachments
                .iter()
                .flat_map(|s| s.split_whitespace())
                .map(attachment_id)
                .collect();
            let Some(h) = a.messages.get(&mid) else {
                let (why, e) = missing_message(&a, *id, mid, in_scope);
                out.add(
                    why,
                    What::Message,
                    name,
                    format!(
                        "missing here (sent {}, {} attachments): {e}",
                        m.timestamp,
                        there.len()
                    ),
                );
                continue;
            };
            if h.channel != *id || h.author != me {
                out.add(
                    Why::Unexplained,
                    What::Message,
                    name.clone(),
                    format!("in channel {} by {} here", h.channel, h.author),
                );
            }
            if h.content != m.contents {
                // The package keeps one text and no edit time: only an edit
                // after the package's newest message proves a later change.
                let why = if h.history.contains(&m.contents) {
                    Why::ChangedSince
                } else {
                    Why::Unexplained
                };
                out.add(
                    why,
                    What::Content,
                    name.clone(),
                    format!(
                        "here {} (edited {}), there {}",
                        quote(&h.content),
                        h.edited.as_deref().unwrap_or("never"),
                        quote(&m.contents)
                    ),
                );
            }
            let have: BTreeSet<String> = h.attachments.keys().cloned().collect();
            for x in have.symmetric_difference(&there) {
                let here = have.contains(x);
                out.add(
                    Why::Unexplained,
                    What::Attachment,
                    name.clone(),
                    format!("{x} only {}", if here { "here" } else { "there" }),
                );
            }
            for key in there.iter().filter_map(|x| h.attachments.get(x)) {
                if !a.blobs.contains_key(key) {
                    let (why, e) = match a.blob_gone(key) {
                        Some(e) => (Why::GoneAtSource, e),
                        None => (Why::Unexplained, "no refusal recorded".into()),
                    };
                    out.add(
                        why,
                        What::Blob,
                        key.clone(),
                        format!("file missing here: {e}"),
                    );
                }
            }
        }
    }
    let end = last.map(|l| l.timestamp());
    let mine = a.messages.iter().filter(|(_, m)| m.author == me);
    let mut n = 0;
    for (id, m) in mine {
        n += 1;
        if !seen.contains(id) {
            out.add(
                Why::OnlyHere,
                What::Message,
                format!("{}/{id}", m.channel),
                format!(
                    "type {}: {}",
                    m.kind,
                    only_here(&a, end, Some(id.timestamp()))
                ),
            );
        }
    }
    for (id, _) in a
        .channels
        .iter()
        .filter(|(id, _)| !channels.contains_key(id))
    {
        out.add(
            Why::OnlyHere,
            What::Channel,
            id.to_string(),
            only_here(&a, end, None),
        );
    }

    let mut there_rel = BTreeMap::new();
    for r in user["relationships"].as_array().into_iter().flatten() {
        match id_of(&r["id"]) {
            Some(id) => {
                let kind = match &r["type"] {
                    Value::Number(n) => n.to_string(),
                    v => v.as_str().unwrap_or("?").to_owned(),
                };
                there_rel.insert(id, (kind, r["nickname"].as_str().map(str::to_owned)));
            },
            None => out.add(
                Why::Unexplained,
                What::Input,
                "there",
                "a relationship without a user id",
            ),
        }
    }
    let kind_name = |k: u64| match k {
        1 => "FRIEND",
        2 => "BLOCKED",
        3 => "PENDING_INCOMING",
        4 => "PENDING_OUTGOING",
        5 => "IMPLICIT",
        6 => "SUGGESTION",
        _ => "?",
    };
    // The live list was read whole and after the package was made, if the
    // capture is newer than the package's newest message.
    let rel_later = a.relationships.values().map(|l| l.at).max() > end && end.is_some();
    let ids: BTreeSet<Snowflake> = a
        .relationships
        .keys()
        .chain(there_rel.keys())
        .copied()
        .collect();
    for u in ids {
        let x = a
            .relationships
            .get(&u)
            .map(|l| (l.value.0, l.value.1.clone()));
        let y = there_rel.get(&u);
        let same = match (&x, y) {
            (Some((k, nick)), Some((name, nick2))) => {
                (kind_name(*k) == name || k.to_string() == *name) && nick == nick2
            },
            _ => false,
        };
        if !same {
            out.add(
                if rel_later {
                    Why::ChangedSince
                } else {
                    Why::Unexplained
                },
                What::Person,
                u.to_string(),
                format!(
                    "relationship {} here, {} there",
                    x.map_or("none".into(), |(k, n)| format!(
                        "{} nickname {}",
                        kind_name(k),
                        n.as_deref().map_or("none".into(), quote)
                    )),
                    y.map_or("none".into(), |(k, n)| format!(
                        "{k} nickname {}",
                        n.as_deref().map_or("none".into(), quote)
                    ))
                ),
            );
        }
    }
    let there_notes: BTreeMap<Snowflake, String> = user["notes"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(k, v)| Some((k.parse().ok()?, v.as_str()?.to_owned())))
        .collect();
    let empty = BTreeMap::new();
    note_differences(
        &mut out,
        a.notes.as_ref().map_or(&empty, |l| &l.value),
        &there_notes,
        a.notes.as_ref().map(|l| l.at) > end && end.is_some(),
    );
    out.compared = vec![
        ("channels", a.channels.len(), channels.len()),
        ("your messages", n, seen.len()),
        ("relationships", a.relationships.len(), there_rel.len()),
        (
            "notes",
            a.notes.as_ref().map_or(0, |l| l.value.len()),
            there_notes.len(),
        ),
    ];
    Ok(out.finish())
}

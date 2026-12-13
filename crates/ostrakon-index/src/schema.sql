-- Derived tables are rebuilt by `reindex`; state tables survive it.
PRAGMA journal_mode = WAL;
PRAGMA synchronous = NORMAL;
PRAGMA foreign_keys = OFF;

CREATE TABLE IF NOT EXISTS meta (k TEXT PRIMARY KEY, v TEXT NOT NULL);

-- ===== derived =====
CREATE TABLE IF NOT EXISTS records (
  id          INTEGER PRIMARY KEY,
  type        TEXT NOT NULL,
  key         TEXT NOT NULL,
  fingerprint TEXT NOT NULL,
  observed_at TEXT NOT NULL,                -- fixed-width RFC 3339 (sorts as text)
  rep         TEXT NOT NULL DEFAULT 'full', -- source.representation
  account     TEXT NOT NULL DEFAULT '',     -- source.account ('' = unknown)
  sealed      INTEGER NOT NULL DEFAULT 0,   -- 1 = in a sealed bundle
  bundle_id   TEXT,
  line        TEXT NOT NULL                 -- full envelope JSON
);
CREATE INDEX IF NOT EXISTS records_key ON records (key, observed_at);
CREATE INDEX IF NOT EXISTS records_tkr ON records (type, key, rep, account, observed_at);
CREATE INDEX IF NOT EXISTS records_fp ON records (type, key, fingerprint);
CREATE INDEX IF NOT EXISTS records_unsealed ON records (sealed) WHERE sealed = 0;

CREATE TABLE IF NOT EXISTS users (
  id INTEGER PRIMARY KEY, username TEXT, global_name TEXT, avatar TEXT, record_id INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS guilds (
  id INTEGER PRIMARY KEY, name TEXT, owner_id INTEGER, record_id INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS channels (
  id INTEGER PRIMARY KEY, kind INTEGER NOT NULL, guild_id INTEGER, parent_id INTEGER, name TEXT,
  position INTEGER, last_message_id INTEGER, record_id INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS messages (
  id INTEGER PRIMARY KEY, channel_id INTEGER NOT NULL, author_id INTEGER NOT NULL, kind INTEGER NOT NULL,
  ts TEXT NOT NULL, content TEXT NOT NULL, edited INTEGER NOT NULL, n_attach INTEGER NOT NULL,
  n_media INTEGER NOT NULL, revisions INTEGER NOT NULL DEFAULT 1,
  record_id INTEGER NOT NULL,            -- latest revision
  sealed_any INTEGER NOT NULL DEFAULT 0, -- some revision is sealed
  pending INTEGER NOT NULL DEFAULT 1,    -- latest revision is not sealed
  ref_id INTEGER                         -- message replied to / forwarded
);
CREATE INDEX IF NOT EXISTS messages_ref ON messages (ref_id) WHERE ref_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS messages_channel ON messages (channel_id, id);
CREATE INDEX IF NOT EXISTS messages_author ON messages (author_id);
CREATE VIRTUAL TABLE IF NOT EXISTS messages_fts USING fts5 (content, content = 'messages', content_rowid = 'id');
CREATE TABLE IF NOT EXISTS message_blobs (message_id INTEGER NOT NULL, url_key TEXT NOT NULL, role TEXT NOT NULL, filename TEXT,
  PRIMARY KEY (message_id, url_key));
CREATE TABLE IF NOT EXISTS blobs (
  url_key TEXT PRIMARY KEY, sha256 TEXT NOT NULL, size INTEGER NOT NULL, content_type TEXT, filename TEXT, role TEXT,
  record_id INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS blobs_sha ON blobs (sha256);
CREATE TABLE IF NOT EXISTS members (guild_id INTEGER, user_id INTEGER, roles TEXT NOT NULL, PRIMARY KEY (guild_id, user_id));
CREATE TABLE IF NOT EXISTS relationships (user_id INTEGER PRIMARY KEY, kind INTEGER NOT NULL, nickname TEXT, since TEXT);
CREATE TABLE IF NOT EXISTS profiles (
  user_id INTEGER PRIMARY KEY, bio TEXT, pronouns TEXT, legacy_username TEXT, banner TEXT,
  connections TEXT NOT NULL DEFAULT '[]',  -- JSON [{type, name, verified}]
  mutual_friends INTEGER, mutual_guilds INTEGER, record_id INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS notes (user_id INTEGER PRIMARY KEY, note TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS absences (key TEXT PRIMARY KEY, observed_at TEXT NOT NULL, reason TEXT);
CREATE TABLE IF NOT EXISTS gaps (record_id INTEGER PRIMARY KEY, type TEXT NOT NULL, path TEXT NOT NULL, message TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS deletions (
  message_id INTEGER PRIMARY KEY, state TEXT NOT NULL, at TEXT NOT NULL, detail TEXT
);

-- ===== state (survives reindex) =====
CREATE TABLE IF NOT EXISTS channel_state (
  channel_id INTEGER PRIMARY KEY, newest INTEGER, oldest INTEGER, backfill_done INTEGER NOT NULL DEFAULT 0,
  last_fetch TEXT, error TEXT
);
CREATE TABLE IF NOT EXISTS marks (
  message_id INTEGER PRIMARY KEY, archive INTEGER NOT NULL DEFAULT 0, del INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS liveness (message_id INTEGER PRIMARY KEY, live INTEGER NOT NULL, checked_at TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS budget (day TEXT PRIMARY KEY, requests INTEGER NOT NULL);
-- Progress of interruptible jobs (fetch --refresh, people, closed-DM search, ...):
-- a job resumes from here instead of redoing finished work.
CREATE TABLE IF NOT EXISTS jobs (job TEXT PRIMARY KEY, started_at TEXT NOT NULL, state TEXT NOT NULL DEFAULT '{}');
CREATE TABLE IF NOT EXISTS job_items (job TEXT NOT NULL, item TEXT NOT NULL, PRIMARY KEY (job, item)) WITHOUT ROWID;

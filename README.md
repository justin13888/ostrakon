# ostrakon

[![HAI Scale: A1 — Mostly automated](https://haiscale.amolven.com/badge/A1.svg)](https://haiscale.amolven.com/A1/)

Archive your Discord account so it can still be read a century from now, then
delete what you choose. ostrakon keeps incremental, idempotent archives of your
DMs and group DMs, with their attachments, reactions, edits and the people you
talk to. Servers are out of scope. It reads them through Discord's **live API** with a deliberately
slow, single-request-at-a-time client. Once your messages are safely archived,
you can see which are still on Discord and delete them selectively.

> An *ostrakon* is a pottery shard the ancients wrote on. They have survived
> for millennia.

## ⚠ Read first

Discord offers no sanctioned way to read your DMs or delete your messages with
a script. Every such tool (this one, DiscordChatExporter, Undiscord) uses your
**user token**, which is against Discord's Terms of Service. ostrakon keeps the
risk low but cannot make it zero; see
[ADR 0005](docs/decisions/0005-rate-limit-posture.md):

- one request at a time, with fixed minimum delays and jitter;
- strict handling of Discord's rate-limit headers;
- a hard stop on any captcha, auth failure, or Cloudflare signal;
- a daily request budget.

Your token is kept in your OS keyring and never written to logs or the archive.

## Install

```sh
cargo install --path crates/ostrakon --locked
```

## Quick start

```sh
ostrakon login                 # hidden prompt → OS keyring (or set DISCORD_TOKEN)
ostrakon probe                 # read-only, ~10 requests: is every endpoint reachable?
ostrakon discover              # you, your DMs and group DMs, friends
ostrakon                       # the TUI (same as `ostrakon tui`)
```

In the TUI:

| Step | Keys |
|---|---|
| Fetch a DM | Select it, then press `f` (incremental, with media and threads). |
| Browse | `Enter` opens a channel. `[` and `]` pick an attachment, `o` opens it, and images also show inline. |
| Select what to keep | `space`, or `v` for a range, or `a` for everything matching the current filter (`m` mine, `M` media, `/` text, `s` status). |
| Archive | `c` seals the selection into a new immutable bundle. |
| Select what to delete | `x`, or `X` for everything matching. |
| Check what's still on Discord | `L` |
| Delete | `D` shows a plan (which messages can be deleted and why not). Type the count to confirm. |

The same operations are available as commands:

```sh
ostrakon fetch --all-dms                      # or channel ids
ostrakon fetch --refresh 123456789            # re-page to capture edits and deletions
ostrakon people                               # friends' profiles, avatars, banners
ostrakon select archive --channel 123 [--mine] [--media] [--text "…"]
ostrakon commit --note "DMs with Alex"
ostrakon select delete --mine --archived
ostrakon check-live
ostrakon delete                               # dry-run plan
ostrakon delete --execute                     # asks you to type the count
ostrakon verify --rehash-blobs
ostrakon audit                                # is everything captured and sealed?
ostrakon compare --with ../other-archive      # every difference, offline
ostrakon compare --package ./discord-package  # against Discord's own data export
ostrakon export parquet messages.parquet      # derived, for analysis
ostrakon pack archive.tar.zst                 # cold-storage copy of the archival parts
```

Run `ostrakon --help` for everything, including `find-closed-dms`,
`gaps`, `stats`, `reindex`, `gc` and `import-package`.

**Everything resumes.** Stop any command at any time (Ctrl-C, network loss,
crash). Running the same command again continues where it stopped and repeats
no finished work. `ostrakon jobs` lists interrupted work; `ostrakon jobs
--discard` starts it over.

## What is archived

| | |
|---|---|
| Messages | All revisions you have observed (edits become new revisions), with Discord's original JSON byte for byte. |
| Media | Attachments, Discord-hosted embed images, video and icons, stickers, custom emoji, avatars, banners and group icons, stored by SHA-256. |
| Context | Conversations, relationships, user profiles, and, with `--reactions`, who reacted with what and who voted in polls. |
| Audit | Every deletion (intent and result) and every "no longer on Discord" observation. |

`ostrakon audit` lists everything in scope that is missing, and what cannot be
captured any more and why. `ostrakon compare` checks an archive against an
independent copy. What counts as proof is in
[ADR 0007](docs/decisions/0007-provable-completeness.md).

## Deletion safety

Only your own messages of a deletable type, in DMs and group DMs, can be
deleted. Other people's messages can never be deleted.

Reading and deleting can't happen atomically, so `delete --execute` works
through one conversation at a time, at most 100 messages per cycle. Each
cycle:

1. fetches new messages and re-reads the ones to delete;
2. archives anything deleting would lose: newer edits, media, and **every reply
   to a message being deleted** (a reply embeds the message it answers);
3. deletes each message only if, at that moment, its latest revision, its
   re-hashed media and all of its replies are in a sealed bundle;
4. fetches again and archives replies that arrived during the deletes.

The plan (`ostrakon delete`) lists this extra archiving before you confirm. See
[ADR 0006](docs/decisions/0006-deletion-invariants.md).

## The archive format

An archive is a directory that describes itself:

```
REPO.json  FORMAT-v1.md
bundles/<time>_<id>/{manifest.json, FORMAT.md, records-00000.jsonl.zst, SHA256SUMS}
blobs/sha256/ab/cd/<sha256>
staging/  index.sqlite           # working data; index can be rebuilt anytime
```

- `sha256sum -c` verifies a bundle with no special tooling.
- `zstd -dc … | jq` reads it.
- DuckDB queries it directly:
  `select count(*) from read_json('bundles/*/records-*.jsonl.zst')`.

The normative spec is [docs/FORMAT.md](docs/FORMAT.md). The reasoning behind
JSON Lines over CBOR, Parquet, SQLite and WARC is in
[docs/decisions](docs/decisions/).

## Workspace

| Crate | Role |
|---|---|
| `ostrakon-format` | The archive format: envelopes, segments, bundles, blobs, verification. Knows nothing about Discord. |
| `ostrakon-discord` | Strict and lenient models, gap detection, permissions and deletability, the paced client, and capture. |
| `ostrakon-index` | The derived SQLite index (FTS5) plus working state. Can be rebuilt from bundles. |
| `ostrakon` | The engine, CLI and TUI (ratatui; images through `karet-fileview`). |

## Development

```sh
mise run test     # every test, under a memory cap
mise run lint
```

Tests run against a stateful fake Discord (wiremock), including a full cycle
with the real binary. `tests/scale.rs` (run manually) stages, seals, reindexes
and exports 200k messages under a 1.5 GB cap; it peaked at about 90 MB RSS.

## License

MIT OR Apache-2.0.

# The ostrakon archive format — version 1

Status: **normative**. Revision: 2026-12-25 (additions only).

This document is copied into every ostrakon repository (`FORMAT-v1.md`) and
into every bundle (`FORMAT.md`), so an archive explains itself without this
software. A bundle's own copy, identified by `spec_sha256` in its manifest, is
authoritative for that bundle. Any reader written from this document alone
must be able to recover every captured fact. Keywords MUST / SHOULD / MAY are
used as in RFC 2119.

## 1. Design goals

1. **Century durability.** Only open, widely implemented, standardised
   building blocks: UTF-8 text, JSON (RFC 8259), JSON Lines, Zstandard
   (RFC 8878), SHA-256 (FIPS 180-4), RFC 3339 timestamps, POSIX directories.
2. **Losslessness.** The platform's own response bytes are stored verbatim.
   Nothing is transcoded, renamed, or dropped. Interpretation happens at read
   time and can be redone forever.
3. **Append-only and idempotent.** Sealed bundles are never modified. Re-running
   a capture that saw nothing new produces nothing new.
4. **Mixable.** Bundles from different runs, tool versions, and repositories can
   be combined by copying directories.
5. **Facts, not opinions.** Bundles hold observations and actions. Parse
   status, UI state, and indexes are *derived* and live outside bundles.

## 2. Repository layout

```
<repo>/
  REPO.json                         repository descriptor (§3)
  FORMAT-v<N>.md                    this document, one write-once copy per version
  bundles/<bundle-dir>/             sealed bundles (§4), immutable
  blobs/sha256/<aa>/<bb>/<hex64>    content-addressed binary objects (§6)
  staging/                          captured records not yet sealed (§2.1)
  index.sqlite                      derived cache; MAY be deleted and rebuilt
```

Only `REPO.json`, `bundles/` and `blobs/` are archival; every bundle also
carries its own copy of this document. `staging/` is not archival but is
**not disposable** either (§2.1). Writers MUST NOT overwrite an existing
`FORMAT-v<N>.md`. A reader MUST ignore
unknown files and directories. `<bundle-dir>` is
`<sealed-at, compact RFC 3339 UTC, e.g. 20261206T120000Z>_<bundle-id>`; the name
is informational, the manifest is authoritative. Directories whose name starts
with `.` are incomplete writes and MUST be ignored.

### 2.1 Staging

`staging/` holds journals (`*.jsonl`, plain JSON Lines in the record format of
§5) of records that were captured but not yet sealed, including `action.delete`
intents. A crash can cut the last line of a journal short; readers ignore an
unparsable final line. Staging MUST NOT be deleted or rewritten unless every
record in it is also in a sealed bundle, and a writer MUST NOT rewrite a
journal containing any record it cannot reproduce byte for byte (§5).

## 3. `REPO.json`

```json
{"format":"ostrakon-repo","format_version":1,"repo_id":"<ULID>","created_at":"2026-12-06T12:00:00.000000Z"}
```

Timestamps in `REPO.json` and manifests use the same fixed form as
`observed_at` (§5). Archives written before 2026-12-12 may carry other RFC 3339
precisions there; parse them as RFC 3339 rather than comparing strings.

## 4. Bundles

A bundle directory contains:

| File | Purpose |
|---|---|
| `manifest.json` | bundle metadata (§4.1) |
| `FORMAT.md` | the version of this document the writer implemented |
| `records-NNNNN.jsonl.zst` | one or more record segments (§5), numbered from `00000` |
| `SHA256SUMS` | `sha256sum`-compatible checksums (`<hex>  <name>` per line, sorted by name) of exactly: `manifest.json`, `FORMAT.md` (when `spec_sha256` is present), and every segment |

A bundle is sealed when `SHA256SUMS` exists and the directory has its final
(non-dot) name. Writers fsync every file and the directory before renaming it
into place. Sealed bundles MUST NOT be modified; corrections are new bundles.
The segments are exactly those listed in `manifest.segments`, in that order.
`.jsonl.zst` is a Zstandard stream; a future version may add other
extensions, which readers that do not know them skip and report.

### 4.1 `manifest.json`

```json
{
  "format": "ostrakon-bundle",
  "format_version": 1,
  "bundle_id": "01JX…",                     // ULID
  "repo_id": "01JA…",                       // REPO.json repo_id where it was sealed
  "spec_sha256": "…",                       // SHA-256 of this bundle's FORMAT.md
  "created_at": "2026-12-06T12:00:00Z",
  "sealed_at": "2026-12-06T12:00:05Z",
  "tool": {"name": "ostrakon", "version": "0.1.0", "commit": "<git sha>[-dirty]" },
  "platform": "discord",
  "profile": "discord-v1",                   // §7: platform profile in force
  "account_id": "123456789012345678",        // account the tool was logged in as when sealing
  "note": "free text",
  "parents": ["01JW…"],                      // the most recently sealed bundle at seal time
  "segments": [{"path": "records-00000.jsonl.zst", "sha256": "…", "records": 1234, "bytes": 567890}],
  "record_count": 1234,
  "blob_refs": ["<sha256 hex>", …]           // sorted; exactly the data.sha256 of this bundle's blob.fetched records
}
```

`segments[].sha256` and `bytes` describe the compressed file; `records` counts
its lines. `record_count` is the sum of `segments[].records`. `repo_id`,
`spec_sha256`, `tool.commit`, `account_id` and `note` are optional. `tool`
names the build that *sealed* the bundle; `-dirty` means it had uncommitted
changes. The build and account that *captured* each record are in that
record's `source` (§5). Readers MUST ignore unknown manifest fields.

## 5. Records

A segment is a single Zstandard frame (with content checksum) whose
decompressed content is JSON Lines: UTF-8, one JSON object per line, lines
terminated by `\n`. Readers skip empty lines. Each line is a **record
envelope**:

```json
{"v":1,"type":"discord.message","key":"discord:message:<channel>:<id>",
 "observed_at":"2026-12-06T12:00:00.123000Z",
 "source":{"method":"GET","route":"/channels/{channel_id}/messages","api":10,
           "representation":"full","path":"/channels/1/messages?limit=100",
           "http_status":200,"date":"Sun, 06 Dec 2026 12:00:00 GMT","account":"123…"},
 "raw_sha256":"<hex>","fingerprint":"<hex>","fp_alg":"jcs-sha256/discord-v1",
 "data":<verbatim JSON value>}
```

Members appear in exactly this order: `v`, `type`, `key`, `observed_at`,
`source`, `raw_sha256`, `fingerprint`, `fp_alg`, optionally `ws_normalized`,
then `data`. `data` is always the **last** member and only `ws_normalized` may
come between `fp_alg` and `data`, so the exact `data` bytes are the text
after the first `"data":` following the `fp_alg` value, up to the final `}`.
They can be cut out with generic tools and checked against `raw_sha256`
without re-serialising.

| Field | Meaning |
|---|---|
| `v` | envelope version. This document defines `1`. |
| `type` | record type (§5.1). Namespaced, `<namespace>.<name>`. |
| `key` | stable identity of the observed *thing* (not the observation). |
| `observed_at` | when the observation was made: exactly `YYYY-MM-DDTHH:MM:SS.ffffffZ` (UTC, six fractional digits), so the strings sort chronologically. Records written before 2026-12-12 may carry another RFC 3339 UTC precision (e.g. nine fractional digits); readers MUST accept those, compare them as instants rather than strings, and keep the text unchanged. |
| `source` | provenance (object; readers ignore unknown members). All members describe **the one request whose response contains `data`**. `method`: HTTP method, or `-` for records the tool authored. `route`: the platform route template with ids replaced by `{name}`, or `cdn` for a media download. `api`: platform API version. `path`: the exact request path and query (for `cdn`: the `url_key`, §7). `body`: the JSON request body, for requests that send one (e.g. a `POST` search; absent before 2026-12-12). `pages`: for a record the tool assembled from several requests, every request's path in order (`path`/`http_status`/`date` then describe the first path and the last response). `http_status`, `date` (the server's `Date` header verbatim). `item` (message listings since 2026-12-25): `{"index": i, "count": n}`, the element's place in the response array of `path`, so a reader can prove that two messages were adjacent in Discord's own answer. `account`: id of the account that made the request. `tool`: the capturing build, `<name> <version>[+<git sha>[-dirty]]`. Records captured before 2026-12-12 may lack `tool`, `path`, `pages`, `http_status`, `date` and `account`. `representation` (default `full`): `full` = the object from its own endpoint or a full listing; `partial` = a reduced listing form; `embedded` = a sub-object copied byte-for-byte out of another record, named by `embedded_in` (key) and `pointer` (RFC 6901); `search_hit` = an element of a search result. |
| `raw_sha256` | SHA-256 of the exact bytes of `data` as they appear in the line. |
| `fingerprint` | SHA-256 of the canonical form of `data` (§5.2). |
| `fp_alg` | name of the fingerprint algorithm; `raw-sha256` when `data` cannot be canonicalised (then `fingerprint` = `raw_sha256`). |
| `data` | the payload. For platform objects this is **the platform's JSON, byte for byte** as received: one array element of a list response is one record, and wrapper responses (search pages, thread lists) are additionally kept whole as `discord.response`. |

Writers MUST NOT alter `data` bytes, with one exception: a line must not contain
a line break, so if the source bytes contain insignificant whitespace with line
breaks, the writer removes all whitespace outside string literals and sets
`"ws_normalized": true`.

The envelope members are exactly those above. Adding one requires a new `v`.
A reader that finds a line it cannot write back byte for byte (an unknown
member, or any other difference beyond the older `observed_at` precisions
above, which it keeps verbatim) MUST treat it as an unknown version: skip it,
report it, and never re-seal or rewrite it. Re-sealing a record from staging
therefore always copies its bytes unchanged.

### 5.1 Record types (version 1)

| type | key | data |
|---|---|---|
| `discord.user` | `discord:user:<id>` | Discord user object |
| `discord.user_profile` | `discord:user_profile:<account>:<id>` (before 2026-12-12 also `discord:user_profile:<id>`, account unrecorded) | `GET /users/{id}/profile` response (viewer-relative: mutuals) |
| `discord.relationship` | `discord:relationship:<account>:<user id>` | relationship object |
| `discord.notes` | `discord:notes:<account>` | `GET /users/@me/notes` response, verbatim: an object mapping user id → the account's private note on that user (absent before 2026-12-12). Each record is the whole map at `observed_at`; a user missing from a later map had their note removed. |
| `discord.guild` | `discord:guild:<id>` | guild object |
| `discord.member` | `discord:member:<guild>:<user>` | guild member object |
| `discord.channel` | `discord:channel:<id>` | channel object (incl. DMs, group DMs, threads; a thread may be `embedded` from a message's `/thread`) |
| `discord.message` | `discord:message:<channel>:<id>` | message object |
| `discord.reaction_users` | `discord:reaction_users:<channel>:<message>:<custom emoji id, or the unicode emoji>[:burst]` | `{"emoji": <the message's reactions[].emoji object, verbatim>, "burst": bool, "complete": bool, "users": [<user>…]}` assembled by the tool from paginated responses (each user element verbatim). `complete: false` = a later page failed. |
| `discord.poll_voters` | `discord:poll_voters:<channel>:<message>:<answer id>` | `{"answer_id": n, "complete": bool, "users": [<user>…]}`: who voted for one poll answer, assembled like `discord.reaction_users` (since 2026-12-25). |
| `discord.response` | `discord:response:<path>` | a whole wrapper response body, verbatim (keeps totals, members and cursors around the extracted objects). Since 2026-12-25 also the empty page `[]` that ends a message listing: with `&before=<id>` it proves nothing older existed then, with `&after=<id>` nothing newer. |
| `blob.fetched` | `blob:<url-key>` | `{"url": <url as fetched>, "url_key": <normalized>, "sha256", "size", "content_type", "filename", "role", "http"}`; `role` ∈ `attachment`, `embed_media`, `sticker`, `emoji`, `avatar`, `banner`, `icon`. `http` (absent before 2026-12-12): the CDN response's `status`, and `content_type`, `date`, `content_length`, `content_disposition`, `last_modified`, `etag` (header values verbatim, `null` if not sent). |
| `observation.absent` | key of the absent thing | `{"event_id": <ULID>, "reason": "...", "http_status": n, "code": n}` — the thing was looked for and not found. Since 2026-12-12 also written for a media download the server refused (key `blob:<url-key>`, reason `download refused`) and for a profile Discord refused (the `discord.user_profile` key, reason `profile unavailable`). Since 2026-12-25 also for: a media download the server failed to deliver (5xx on every retry; same key, reason `download failed`; one such record is a failed attempt, not proof that the file is gone); the lookup of a DM with a user (key `discord:dm:<account>:<user>`, reason `no DM channel` or `DM lookup refused`); and a conversation that a data package lists but Discord refuses (the `discord.channel` key). |
| `action.delete` | key of the target | `{"event_id": <ULID>, "phase": "intent"\|"result", "ok": bool}`, and on results `intent_id` (the intent's `event_id`) plus, when known, `http_status`, `code`, `already_gone: true` (404 / code 10008) and `detail`. An `intent` is written (and made durable) before the request; a `result` after. An intent with no result means the outcome is unknown (crash mid-request). |
| `note.erratum` | `erratum:<bundle id>:<slug>` | `{"event_id": <ULID>, "bundle_id", "record_type", "representation", "fields": [<envelope paths>], "description", "fixed_in": <tool build>}` — a known defect in records already sealed in `bundle_id` (sealed bundles are never edited; corrections are new records). |
| `selection.archive` | key of a committed record | `{"selection": "<free text>"}` — why it was archived (reserved; not written by ostrakon) |

New types MAY be added in later minor releases; readers MUST skip unknown
types rather than fail.

### 5.2 Fingerprints and identity

Records about the same thing share `(type, key)`. A writer SHOULD NOT write a
record whose fingerprint equals that of the **immediately preceding**
observation of the same `(type, key, source.representation, source.account)`:
that account sees no change. Any other record is a new observation, so a value that changes
and later changes back is recorded each time. `action.*` and `observation.*`
and `note.*` records are **events**: each is kept (they carry a unique
`event_id`). Two records with equal `type`, `key`, `observed_at`,
`source.account` and `raw_sha256` are the same observation (e.g. one bundle
copied in from another machine); readers count it once.

`jcs-sha256/<profile>`: parse `data` (for duplicate object keys the last
occurrence wins), remove volatile values as defined by the platform profile
(§7), and serialise per RFC 8785 (JSON Canonicalization Scheme), except for
one rule: a number token that matches `-?(0|[1-9][0-9]*)` is written as its
literal digits (`-0` as `0`), so integers beyond ±2^53 are exact. All other
numbers follow RFC 8785 (`1.0` → `1`, `1e2` → `100`). Then SHA-256 the UTF-8
bytes and hex-encode in lowercase. If `data` cannot be canonicalised (e.g. a
string with a lone UTF-16 surrogate escape), the writer uses `fp_alg`
`raw-sha256`.

The fingerprint is a deduplication aid. Since `data` is verbatim, any reader MAY
recompute fingerprints with a newer algorithm; `raw_sha256` is the integrity
anchor.

## 6. Blobs

Binary payloads (attachments, images, avatars, …) are stored once, uncompressed,
at `blobs/sha256/<first 2 hex>/<next 2 hex>/<full 64 hex>`. The file content's
SHA-256 equals its name. Metadata lives in `blob.fetched` records. A blob is
archival once a sealed bundle lists it in `blob_refs`. The link from a record
to its blobs is the URL: compute the record's referenced URLs (§7), map each to
its `url_key`, and look up the `blob.fetched` record with that key.

## 7. Platform profile `discord-v1`

* Ids are Discord snowflakes as decimal strings.
* API version 10, `https://discord.com/api/v10`.
* **Volatile values** removed before fingerprinting: signed expiry tokens on
  Discord CDN URLs, which change on every fetch. Every JSON string value (not
  object keys) is rewritten by this exact byte algorithm; nothing is
  URL-decoded or re-encoded:
  0. The string contains no byte in `0x00`–`0x20` or `0x7F` (no whitespace
     or control character). Text that merely starts with a URL is unchanged.
  1. The string starts with exactly `https://` or `http://` (case-sensitive).
  2. The authority is the text after that up to the first `/`, `?` or `#`.
     ASCII-lowercased, it must equal `cdn.discordapp.com` or
     `media.discordapp.net`, or start with `images-ext-` and end with
     `.discordapp.net`. (A port or user-info therefore never matches.)
  3. The query is the text after the first `?` (which must come after the
     authority) up to the first following `#`, or the end.
  4. Split the query on `&`. Drop every item whose name (the text before its
     first `=`, or the whole item if it has none) is exactly `ex`, `is` or `hm`.
  5. If no item was dropped, the string is unchanged. Otherwise join the
     remaining items with `&`, keep their order, omit the `?` if none remain,
     and keep everything before the `?` and from the `#` on byte-identical.
* `url_key` (blobs) is the URL as referenced in the record that led to the
  fetch, rewritten by the same algorithm. If the CDN link had expired, the
  tool re-signs it and `blob.fetched.url` is the URL actually fetched, while
  `url_key` stays that of the original reference.
* Where Discord gives a hash rather than a URL, the tool builds the URL; the
  `url_key` is then:
  * avatar: `https://cdn.discordapp.com/avatars/<user>/<hash>.<gif if hash starts with a_, else png>?size=4096`
  * banner: `https://cdn.discordapp.com/banners/<user>/<hash>.<same rule>?size=4096`
  * sticker: `https://media.discordapp.net/stickers/<id>.<json for format 3, gif for 4, else png>`
  * custom emoji: `https://cdn.discordapp.com/emojis/<id>.<gif if animated, else png>`
  * group DM icon: `https://cdn.discordapp.com/channel-icons/<channel>/<hash>.<same rule>?size=4096` (since 2026-12-25)
  * embed media: the embed's `proxy_url` (else `url`) when it is a Discord CDN host. Since 2026-12-25 also the author's and footer's `proxy_icon_url` (else `icon_url`), and every `proxy_url` inside `components`, on the same condition.
* Custom emoji are those of reactions and, since 2026-12-25, those written in
  the text as `<:name:id>` (or `<a:name:id>`, animated) and on components.
* A message's media includes that of every forwarded message in its
  `message_snapshots[].message` (attachments, embeds, stickers, components, emoji in the text).

## 8. Aggregation

The archive is the union of all sealed bundles. Views are per account: some
data is viewer-relative (relationships, profiles, DM channel recipients,
`reactions[].me`), so group records by `(source.account, type, key)`; merging
across accounts is a reader's choice. Within a group, order by `observed_at`
(ties: bundle `sealed_at` compared as a time, then segment order, then line
order). The current
view is the last `full` observation if one exists, otherwise the last of any
representation; all other observations are history and context. `observation.absent` after the last positive
observation means the thing was gone at that time. `action.delete` records
form an audit trail.

## 9. Verification

`sha256sum -c SHA256SUMS` inside a bundle verifies its files with no other
tooling. A full verifier also checks that `SHA256SUMS` lists exactly the files
named in §4, that each segment's hash and size equal
`manifest.segments[].sha256` and `bytes`, that line counts equal `records` and
`record_count`, that each record's `data` hashes to `raw_sha256`, that
`blob_refs` equals the set of `blob.fetched` hashes in the bundle, and that
every `blob_refs` entry exists and hashes to its name. `zstd -dc records-00000.jsonl.zst | jq .` reads a segment.

## 10. Compatibility promise

* Readers MUST support every `format_version` and envelope `v` ever published.
* A reader that meets a bundle `format_version` or envelope `v` it does not
  know MUST skip that bundle or record and report it, and keep reading the rest.
* A change that would make version-1 readers misinterpret data MUST bump the
  version, and so must any new envelope member (§5). New record types and new
  optional members inside `source` or authored `data` are additive.
* Damaged bundles or records are skipped and reported like unknown versions;
  one bad bundle never makes the rest of the archive unreadable.

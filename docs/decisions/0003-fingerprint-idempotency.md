# 0003 — Idempotency by "unchanged since last observation"; fingerprints ignore signed CDN params

Status: accepted (2026-12), revised before the first archive was sealed

Re-running a capture must not create new data unless something changed.
Discord signs CDN URLs (`?ex=…&is=…&hm=…`) with expiring tokens, so the same
message has different bytes on every fetch. A raw-bytes hash would make every
refetch a "revision".

* `raw_sha256` — hash of the verbatim bytes: the integrity anchor.
* `fingerprint` — SHA-256 of the RFC 8785 canonical form after the platform
  profile removes volatile values. `discord-v1` defines that removal as a
  byte-exact string algorithm (no URL parsing or re-encoding), so independent
  implementations agree. Integer tokens are kept exact rather than rounded to
  doubles.
* A record is skipped only if its fingerprint equals the **immediately
  preceding** observation of the same `(type, key, representation)`.
  * An earlier draft skipped any fingerprint seen before. That loses facts:
    a value that changes and changes back (a pin toggled, a reaction count
    1→2→1, an edit reverted) would have its latest state dropped, and the
    current view would be stale.
  * Grouping by representation keeps alternating partial and full forms (a
    guild from the listing vs `GET /guilds/{id}`) from looking like
    revisions.
* `action.*` and `observation.*` are events and are never collapsed (each
  carries an `event_id`). Otherwise a retried delete's intent would vanish,
  and the intent-before-request guarantee of ADR 0006 with it.
* Since `data` is verbatim, future readers may recompute fingerprints with an
  improved profile (`fp_alg` records which one was used).

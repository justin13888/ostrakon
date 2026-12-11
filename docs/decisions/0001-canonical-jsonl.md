# 0001 — Canonical archive records are JSON Lines holding the platform's verbatim bytes

Status: accepted (2026-12)

## Context

The archive must remain machine-processable for ~100 years, survive API
changes we cannot predict, and be lossless. Candidates: JSON Lines, CBOR
(RFC 8949), Apache Parquet, SQLite, WARC (ISO 28500).

## Decision

Records are JSON Lines. Each line is an envelope (type, key, observation time,
provenance, hashes) whose `data` is **the exact bytes Discord sent** for one
object (`serde_json::value::RawValue`; a list response is split per element
without re-serialising).

## Why not the others

* **CBOR** — an IETF standard and compact, but Discord speaks JSON. Converting
  JSON→CBOR is a transcoding step that loses byte fidelity (number
  representation, key order, duplicate keys); embedding JSON as a CBOR byte
  string gains nothing over JSON. Size is solved by zstd (ADR 0002).
* **Parquet** — needs a fixed schema; Discord objects are deeply nested,
  polymorphic and keep changing. The spec and its encodings are large and
  versioned; a 2126 reader is less certain than a JSON reader. Kept as a
  **derived export** (`ostrakon export parquet`).
* **SQLite** — Library of Congress recommended, excellent for queries, used here
  as the **derived index**. As the master it is one large mutable file, which
  conflicts with immutable, mixable bundles and append-only provenance.
* **WARC** — the web-archiving standard for HTTP captures; but records are
  whole page responses, which makes per-object identity, deduplication and
  revisions awkward, and buries data in transport headers. The provenance we
  need is kept in the envelope's `source`.

Where Discord wraps objects (search pages, thread listings), the whole
response is also kept verbatim as a `discord.response` record, so totals,
member lists and cursors around the extracted objects are not lost. Each
record's `source` keeps the exact request path, HTTP status, the server's
`Date` header and the capturing account.

## Consequences

* Any JSON parser can read the archive; `zstd -dc | jq` works.
* Unknown fields Discord adds tomorrow are preserved automatically.
* Interpretation (models, indexes) can be redone forever from the facts.

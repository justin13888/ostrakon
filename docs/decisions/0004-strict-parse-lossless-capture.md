# 0004 — Strict models validate; lenient views operate; capture never depends on either

Status: accepted (2026-12)

We want every Discord field handled explicitly (Rust's exhaustive matching
makes omissions visible) — but a strict parser that rejects new fields would
stop archiving the day Discord ships one.

* `model::strict` — `deny_unknown_fields` on every struct, exhaustive enums,
  bit-masked flags. Used only to **validate**. Failures become **gaps** (JSON
  path + message) in the index: `ostrakon gaps`, and a badge in the TUI.
* `model::view` — lenient projections with the few fields the tool needs to
  operate (ids, author, content, attachments, permissions).
* Capture stores raw bytes before any parsing, so a gap never loses data; the
  fix is to extend the strict model, and reindexing re-validates everything.

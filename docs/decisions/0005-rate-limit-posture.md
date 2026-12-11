# 0005 — Conservative, single-flight client with circuit breakers

Status: accepted (2026-12)

Automating a user account is against Discord's Terms of Service; the risk
cannot be zero. The client is designed to behave like a slow, polite person
and to stop at the first sign of trouble. It does not forge client
fingerprints (no `X-Super-Properties`).

* One request in flight, process-wide (API and CDN).
* Spacing floors (cannot be lowered from the CLI): reads 1.0 s, deletes 1.5 s,
  search 5 s, CDN 0.25 s, plus up to 0.5 s jitter. `--slower N` multiplies.
* `X-RateLimit-Bucket/Remaining/Reset-After` respected per route + major
  parameter; 429 honours `retry_after` (and `global`); search 202 waits.
* Breakers (stop the run, keep all state): any 401; captcha or code 40002;
  more than 8 consecutive 403s; more than 50 invalid responses per 10 minutes
  (Cloudflare bans at 10,000); any 429/403 HTML page (Cloudflare);
  persistent 429 after retries.
* Per-route spacing is **learned** from a 429's `retry_after` and kept across
  runs, so one hidden limit costs at most one 429 rather than one per call
  (e.g. `GET /users/@me/guilds/{id}/member` turned out to allow roughly one
  request per minute; own roles are therefore fetched lazily, per server, when
  that server is first fetched).
* Bot-only endpoints are never called (`/guilds/{id}/threads/active` answers
  403/20002 to users). Active threads come from their starter messages'
  embedded `thread` objects and, for forums, the user-client thread search.
* Daily request budget across runs (default 20,000).
* Deletion is a separate, explicit, confirmed step — never a side effect.
* Guild channels the account cannot read (computed permissions) are skipped
  rather than probed, avoiding 403s.

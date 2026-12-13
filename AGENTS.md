# Agent guide

- **Run every build and test under the memory cap**: `scripts/capped.sh cargo …`
  (or `mise run test`). A runaway test once used 45 GB and swapped the host.
- **Iterators over fallible I/O must stop at the first error.** `BufRead::lines()`
  repeats an error forever.
- **Never point anything at real Discord from tests.** The fake server lives in
  `crates/ostrakon/tests/common`. `OSTRAKON_UNPACED_TESTS` only works against loopback.
- **The archive format is a promise.**
  - Changes to `docs/FORMAT.md` must be additive, or bump the version and keep the old readers.
  - Never alter `data` bytes.
  - `ostrakon-format` must stay platform-agnostic.
- **Strict models** (`ostrakon-discord/src/model/strict.rs`) grow from observed gaps.
  - Add fields and variants explicitly. Never add `#[serde(other)]` or remove `deny_unknown_fields`.
  - Operational code uses `model::view` only.
- **Every long operation must resume after an interruption** (Ctrl-C, network loss,
  crash, budget) without redoing finished work.
  - Save progress with `engine::job::Job` (or a saved per-channel position), and only
    after `sink.checkpoint()` has made the records it covers durable.
  - Add a test to `tests/resume.rs` that interrupts the operation (`max_requests`) and
    shows the rerun repeats no finished request.
- **Deletion must keep the invariants in ADR 0006.**
  - Add tests in `tests/e2e.rs` for any change there.
- **Lints:**
  - No `unwrap`, `expect` or `panic` (tests included).
  - Every public item has docs.
  - `unsafe` is forbidden.
- **Gap loop (live data, no network):** `scripts/gapcheck.sh <archive>` copies an
  archive, reindexes it with the current strict models, and lists gaps. Model what
  it reports explicitly. Fields only ever seen as `null` or `[]` use `Unobserved`, so
  the first real value becomes a gap instead of a guess.

# 0007 — Completeness is proven, not assumed

Status: accepted (2026-12)

An archive that will outlive the account must not say "complete" when it is
not, and must be checkable against independent copies.

* **A list ends at an empty page**, never at a short one: Discord does not
  promise full pages. The empty page is recorded.
* **Every message records its place in Discord's response** (`source.item`).
  Two neighbours in adjacent places prove Discord sent nothing between them. A
  message this tool lost would leave a hole instead.
* **An interrupted fetch stays marked** until it reaches the newest message.
* **"Gone at the source" needs evidence.** A 4xx is a refusal. A 5xx is only a
  failed attempt: two of them at least an hour apart count. A 429 or a timeout
  never counts, and neither does a failure to re-sign the link.
* **Lookups leave a record** even when they find nothing (closed DMs, package
  conversations), so an audit can tell "none" from "never asked".
* **The DM-wide search cross-checks paging**: a hit that paging did not
  capture is reported.
* **`compare` explains only what the data proves.** It reads bundles, not the
  index, and lists each difference on its own line. Anything else is
  `UNEXPLAINED` and makes the command fail.

Known limits: files on third-party sites that Discord does not proxy are not
downloaded, and when a message was pinned is known only from the "pinned a
message" system message.

# 0006 — Archive-before-delete, intact reply chains, per-conversation cycles

Status: accepted (2026-12), revised for reply chains and sharding

Scope: DMs and group DMs. Server channels are out of scope and never deleted.

## Invariants

A message may be deleted only if **all** of these hold immediately before its
`DELETE` request:

1. Its latest captured revision is in a sealed bundle.
2. Every message-scoped media item (attachments, Discord-hosted embed media,
   stickers, custom emoji) is fetched, sealed, and re-hashes to its name. The
   one exception is media the archive proves is gone at the source, by the same
   evidence `audit` accepts (ADR 0007): a recorded refusal, or server errors at
   least an hour apart. Keeping the message would not bring the file back.
   Media that was never tried, or failed only once, still blocks. (Revised
   2027-01-01.)
3. Every known reply to it (any message whose `message_reference` points at
   it) that is still on Discord is archived. Discord embeds the replied-to
   message in each reply (`referenced_message`). Deleting the original
   before its replies are archived would leave those replies pointing at
   nothing, with no copy of what they answered.
4. Who reacted is archived: for every reaction on its latest revision, each
   reactor list (normal and super) whose `count_details` count is not zero
   has a sealed `discord.reaction_users` record with `complete: true` and as
   many users as that count. Deleting a message deletes its reactions, so
   reactor lists that were never read are lost. The deletion cycle does not
   fetch them; `fetch --refresh --reactions` does, and the plan blocks the
   message until they are sealed. (Revised 2026-12-12: capture everything.)
   The same holds for who voted in a poll: each answer with votes needs its
   `discord.poll_voters` record. (Revised 2026-12-25.)
5. Discord allows it (`Deletability`): the type is deletable per Discord's
   message-type table, and the account authored it. Others' messages in DMs
   and group DMs are never deletable; group-DM owners cannot delete them
   either.

## Reading and deleting are not atomic

Between archiving and deleting, the conversation keeps changing: new replies,
edits, deletions by the other side. A plan built from the archive is
therefore only a starting point. Execution is sharded by conversation, at
most 100 messages per cycle, and each cycle:

1. **Catches up and re-reads.** It fetches new messages, re-reads the
   targets (edits become new revisions; messages already gone are recorded),
   and fetches any missing media.
2. **Archives what deleting would lose, then seals.** That means newer
   revisions of the targets, their media, and every unarchived reply. Keeping
   more is always safe, so this is automatic; the plan lists it up front.
3. **Deletes each target only if the invariants hold at that moment.** An
   `action.delete` intent is made durable before the request and a result is
   written after it; `404/10008` counts as already gone.
4. **Catches up again.** A reply that raced with the deletes is archived. It
   still references the deleted message by id, and that message is in the
   archive. The audit records are sealed.

Bulk-reading everything and then bulk-deleting everything would widen the
stale window to hours. Per-conversation cycles keep it to minutes. The
last-moment invariant check is a second, independent guard: if automatic
archiving ever failed to cover a reply, the check alone would block the
delete.

Limits: a forward of a message into a conversation that was never fetched
cannot be seen. Forwards carry a full snapshot of the forwarded content, so
they do not depend on the original.

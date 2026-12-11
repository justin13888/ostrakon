# 0006 — Archive-before-delete, deletability, and an auditable journal

Status: accepted (2026-12)

A message may be deleted only if **all** hold, checked when planning and
again immediately before each request:

1. Its latest captured revision is in a sealed bundle (an edit captured after
   archiving must be committed first).
2. Every message-scoped media item (attachments, Discord-hosted embed media,
   stickers, custom emoji) is fetched, sealed, and re-hashes to its name.
3. Discord allows it (`Deletability`): the message type is deletable per
   Discord's message-type table, and either the account authored it, or — only
   with `--allow-moderation-deletes` — it is in a server channel where the
   account's computed permissions (roles + overwrites; threads use the
   parent) include MANAGE_MESSAGES. Others' messages in DMs and group DMs are
   never deletable (group-DM owners cannot delete others' messages).

Each delete writes an `action.delete` *intent* record (fsynced) before the
request and a *result* after; `404/10008` counts as "already gone". After a
run the audit records are sealed into a bundle. The archive therefore
contains a permanent, verifiable record of what was deleted and when.

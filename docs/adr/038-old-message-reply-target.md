# 038: Reply to a found old message in the same chat

Date: 2026-12-27
Status: Accepted

## Context

Issue #263 was reopened after the owner clarified the accepted scope: the bot
answers with a native Telegram reply to an old participant message in the same
chat, without forwarding, copying or moving content between chats. The earlier
proposal to select arbitrary targets or resend archived media is out of scope,
as is a confirmation protocol.

Forum topics need a durable link between a `chat_search` row and the current
message: a reply must not jump to another topic, and a topic message whose
thread id is missing must not silently degrade to General or a non-forum chat.

## Decision

- Add `select_reply_target` (`ToolVisibility::All`), available only in
  interactive chat and hidden in research mode and scheduled runs. It accepts
  one positive SQLite row id shown by this turn's `chat_search` (`results`,
  `recent`, `rows`, `context_rows`); `media_results` and `for_message_id` are
  not proofs. The tool sends no message.
- Revalidate the selected row under the current `chat_id` before delivery:
  participant `user` role with positive `author_id`, `flags = 0`, non-empty
  text other than the attachment-only `[вложение]` placeholder, no known
  `chat_media` row for `(chat_id, message_id)`, non-null Telegram message id,
  not the triggering message, and the same forum topic scope. A topic message
  without a thread id is `Unverifiable` and fails closed.
- Add nullable `chat_messages.thread_id` with its schema migration, populated
  for stored `user` rows (the rows reply-target validation reads): non-forum
  rows store `NULL`, forum General stores `0`, forum topics store their thread
  id, and an unverifiable topic message stores the internal `-1` marker.
  Assistant and generated rows keep `NULL`; consumers that read `thread_id`
  across roles must filter `role = 'user'` first.
- Deliver the selected target as a strict Telegram reply (`allow_sending_without_reply`
  unset) in normal, rich, chunked and stub paths; a stub is discarded instead
  of edited. Selected-target replies and their unavailable-target fallback stay
  in chat and never publish to `telegra.ph`; ordinary replies keep the existing
  delivery and Telegraph behavior. An unavailable original answers the current
  message with the deterministic notice; an ambiguous send is not duplicated.

## Consequences

- Telegram replies quote the old message natively when it is available, and no
  row id can be mistaken for a Telegram id or cross chats/topics.
- Archived media, attachment-only placeholders and unverifiable forum topics
  never become text reply anchors.
- Out of scope stays out: no `forwardMessage`, `copyMessage`, cross-chat send,
  arbitrary Telegram ids, media reply targets or new permissions.

## Approval

Accepted in #263 by explicit owner go-ahead; implementation is PR #288.

# Changelog

## [Unreleased]

### Added

- The bot now reads attached `.xlsx`, `.docx`, and `.pptx` files: worksheet rows arrive as tab-separated cells (shared and inline strings included, first 200 rows × 64 columns, `усечено` marker) and document/slide text as plain paragraphs, up to 10 MiB per file and 12,000 characters of extracted text
- Added owner-only `/settings` Telegram Mini App for editing code facts in bot memory and whitelisted `config.toml` settings ([#117](https://github.com/labi-le/maksut/pull/117) by [@int8-ptr](https://github.com/int8-ptr))
- Research replies can now attach files: for media questions the bot searches rutracker and The Pirate Bay, shows release name, size and swarm in the dossier, and sends the found `.torrent` files plus direct file links after the answer ([#121](https://github.com/labi-le/maksut/issues/121))
- Added per-chat router settings: the bot owner can set `router_mode` (`off`/`jev`) and `router_min_confidence` for one chat through the `chat_settings` tool or the Mini App's «Чаты» tab, with the global `[router]` section as the fallback ([#123](https://github.com/labi-le/maksut/issues/123))
- Chat media is archived to Garage by sha256 content address (`chat_media` and `chat_media_blobs`), images are described once per blob with a vision model (`garage.describe_model`) and indexed in Qdrant (`kind = "media"`), `chat_search` searches both messages and media descriptions, and `send_chat_media` re-sends archived chat media via cached `file_id` or Garage fallback ([#113](https://github.com/labi-le/maksut/issues/113))
- Voice and audio messages are transcribed by the bot's own local Speaches (faster-whisper on CPU) service instead of a cloud model: speech recognition no longer needs an LLM provider key or quota, audio is only sent to `voice.base_url`, and a failed local service substitutes the usual `[не удалось распознать голосовое]` marker without a cloud fallback
- Images fetched by `read_url` are now described by the vision model and the description reaches the model with the tool result, so the bot answers what is on the image instead of «не вижу»
- The Mini App can now create, edit (topic, fact and `source_url`), rename and delete any `bot_self_memory` row, owner directives included; the global memory listing is bounded at 1000 rows instead of `code.memory_max_rows`, so lowering eviction no longer hides stored rows ([#153](https://github.com/labi-le/maksut/issues/153))
- The Mini App settings tab now edits every leaf of `config.toml` — all 23 sections, bools, floats, arrays, optional strings/integers and enum names — with types, defaults, the value in the file versus the running value, search, a changed-only filter and reset to default; credentials are masked, keys shadowed by environment variables stay read-only, and JSON `null` never unsets a key ([#153](https://github.com/labi-le/maksut/issues/153))
- The Mini App chat tab now lists every known chat with its title and memory counters, and the selected chat shows its summary and newest messages with a replace-summary action, soft-delete «забыть» (a separate forgotten flag keeps the row out of `load_memory` and `chat_search`; a message already folded into the summary asks to edit the summary instead), the group toggle and `router_mode`/`router_min_confidence` ([#153](https://github.com/labi-le/maksut/issues/153))

### Changed

- The bot now silently skips videos longer than `media.max_video_duration_secs`, live streams, files over `media.max_bytes` and posts with more than `media.max_files` items, logging the reason and recording it in the failure journal instead of posting an error message; `media.max_bytes` defaults to 200 MiB and `-1` or `0` in either limit removes the ceiling ([#130](https://github.com/labi-le/maksut/issues/130))
- `research.attachment_max_bytes` defaults to 45 MiB instead of 20 MiB, so wallpapers and large scans no longer fail as «изображение слишком большое» while still staying under Telegram's 50 MB upload cap

### Fixed

- The Mini App settings view now shows the value written in `config.toml` instead of the environment-overridden running value, and reports an unreadable or invalid file instead of silently showing the installed configuration ([#153](https://github.com/labi-le/maksut/issues/153))
- Creating a Mini App memory row for an existing topic now returns `409` instead of overwriting the stored fact; the edit action remains the way to change it ([#153](https://github.com/labi-le/maksut/issues/153))
- Clearing an optional string in the Mini App now saves an explicit empty value, so `llm.reasoning_effort` can be turned off instead of being reset to its non-empty default ([#153](https://github.com/labi-le/maksut/issues/153))
- A separate or stretched bot name in a group now wakes the router and answers the last question: the Jev classifier receives a bounded recent-chat packet instead of only the bare name ([#146](https://github.com/labi-le/maksut/issues/146))
- A participant whose display name is `бот` no longer counts as the bot's own turn in the router history: display names are flattened and assistant lines are marked explicitly, so a standalone name after their remark is not forced into a reply ([#146](https://github.com/labi-le/maksut/issues/146))
- A chat turn whose final synthesis round came back as provider tool-call markup alone no longer dies with «ллмка временно отвалилась»: the bot restores the tools for one round, lets the model make the call it printed, and delivers the re-synthesized answer ([#143](https://github.com/labi-le/maksut/issues/143))
- A reply image whose source answers `429` is now left alone for the interval it asks for: the attachment fetch honours `Retry-After`, retries after that wait instead of the fixed backoff, and skips the host until the window expires instead of dialling it again ([#145](https://github.com/labi-le/maksut/issues/145))
- An attached file the bot cannot read is no longer invisible to the model: every document on the message or its replied-to message now contributes an `[файл <name>, <mime>, <size>, содержимое не извлечено: <reason>]` line, so the bot says it sees the file and cannot read the format instead of «файла в этом сообщении нет» ([#144](https://github.com/labi-le/maksut/issues/144))
- A download that cannot clear the previous attempt's files now reports «Ошибка очистки загрузки» instead of appending the operating system's error text, `errno` included, to the message sent to chat; the cause goes to the log
- A cookie preparation failure now reports «Не удалось подготовить cookies» instead of appending the operating system's error text, which named the jar path and `errno`, to the message sent to chat; the cause goes to the log
- `read_url` no longer passes a page's social preview off as the requested file: an image pulled from `og:image` is reported as a page preview and uploaded as `preview-*` instead of borrowing the file's name
- Images over the Bot API's 10 MB photo limit are now sent as documents so the original bytes arrive instead of a failed photo upload
- YouTube Shorts and other vertical videos download again: the bot no longer forces yt-dlp's `web_embedded` player client, whose SABR-only formats failed with `Requested format is not available`
- YouTube videos whose whole download used to end in a stall, a needless cookie refresh and «Сайт не выдал подходящий видеопоток» now arrive: the bundled yt-dlp is 2026.11.23, whose JavaScript challenge solver matches the current player script
- A feature request whose GitHub issue could not be opened now names the reason («gh не авторизован: нет GH_TOKEN», the `gh` exit code) instead of the bare «не удалось создать issue на GitHub»
- A YouTube download that stalls on a slow stream no longer reports «Сессия авторизации истекла» and no longer requests a cookie refresh: a concrete timeout or network error now wins over yt-dlp's generic cookie hint
- A YouTube download that stalls on one connection is now retried ten times instead of two before the bot reports a timeout, which alone recovered a Short whose next connection finished in six seconds
- A TikTok short link no longer fails when DNS lists an unreachable Akamai address first: the retry rotates the pinned address order instead of redialing the address that just exhausted its connect budget
- An interrupted video download resumes from its `.part` instead of starting over: the interrupted attempt keeps the partial file and retries through the shared `retry.download` driver (2 attempts; the 45 s window bounds the selected-format attempt, while the generic chain uses the whole media deadline), while an auth failure stops immediately and goes to the cookie refresh
- Videos whose best stream overflows the Bot API size cap are now delivered at a smaller resolution instead of the bot reporting that the post has no media
- Preserved the active speaker's group follow-up window across other participants' replies to each other, recognized short conjunction follow-up questions (`а мышление`, `и память`), stopped matching `а ты не пиздишь` as a stop command, and lowered `llm.request_timeout_secs` to 25 s so wedged upstream sessions fail over faster
- `read_url` no longer claims an image was attached before the file exists: the bot fetches the bytes first, accepts only a real JPEG, PNG or WebP, resolves an HTML file page through its `og:image`/`twitter:image`/`image_src` metadata, retries a transient fetch failure once, and tells the model to pick another search result in the same turn when a URL fails
- Chat replies no longer show the model's raw provider tool-call tokens (`<｜｜DSML｜｜ …>`): such blocks are stripped before delivery instead of being sent as message text
- Failed video uploads are retried once on a non-timeout network failure while the media deadline can still fit another attempt, and are then delivered as a document instead of being lost, so TikTok links that reach the download step no longer end with only a network error
- TikTok short links no longer hang for minutes when the redirect host resolves to an unreachable Akamai address: DNS and the redirect request are bounded, and a failed hop is retried once
- Updated yt-dlp to 2026.10.26, restoring YouTube audio and small video downloads that the previous build rejected with HTTP 403
- Long voice notes now finish local transcription instead of hitting the old timeout: `voice.timeout_secs` defaults to 90 s (CPU faster-whisper runs about 3x faster than real time) and the STT client refuses HTTP redirects
- Preserved substantive text replies on directly addressed turns when `jev` classifies the turn as `sticker_mode` without a sticker tool call
- Kept the speaker's group follow-up window active on second-person sentences that mention another participant without a vocative comma
- Handled `PASS` on closing replies to the bot without an empty-reply error while keeping the speaker's follow-up window open
- Suppressed owner keyword sticker triggers in groups during active follow-up windows, replies, or bot-addressed messages
- Kept follow-up mode silent on punctuation-only replies and short closing thanks/farewells while preserving the active speaker's window across cross-participant reactions
- Enabled referencing recent uncaptioned media in private chat (including follow-up translation requests)
- Summarized multi-line feature goals to a compact first line in `issue_created` notifications and expanded `explicit_feature_request` triggers
- Enabled `read_url` to queue direct image and file URLs (plus `<img src>` links discovered on HTML pages) for Telegram attachment upload, expanded tracker release search triggers to game/repack requests, and kept follow-up windows open on standalone `"да"` / `"нет"` choice replies

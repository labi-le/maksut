# 2026-12-17 — голосовая транскрипция через GigaAM на сервере

## Status

Accepted

## Context

The bot used a local Speaches container with faster-whisper for Telegram voice
notes, audio attachments and addressed video speech. The host already runs
GigaAM v4 behind LiteLLM as model `stt`. Keeping another speech model in the bot
compose stack duplicates model provisioning and inference resources.

The transcription request is multipart audio sent to
`{voice.base_url}/audio/transcriptions`. The public LiteLLM vhost permits
request bodies up to 10 GiB (`client_max_body_size 10G`). It requires the
LiteLLM gateway key; `NABERIUS_API_KEY` is only for LiteLLM's upstream
connection to the host's GigaAM service. Configuration validation permits
`voice.max_bytes` from 64 KiB to 60 MiB.

## Decision

- Use `https://llm.labile.cc/v1` with model `stt` as the default voice
  transcription endpoint. The existing `LLM_API_KEY` is sent only when the STT
  URL and chat URL have the same HTTPS origin.
- Leave `NABERIUS_API_KEY` on the host. Do not pass it to the bot.
- Remove the Speaches service and model provisioning from the bot's compose and
  deployment startup. Do not automatically delete the old `maksut_speaches`
  volume.
- Set the default voice byte cap to 20 MiB, shared by attachment download,
  converted WAV output, and transcription upload. It covers the 300 s default
  duration and WAV retries up to about 655 s; the setting's range is
  64 KiB to 60 MiB.
- Keep `voice.base_url` configurable. Without chat configuration or when the
  endpoint has a different origin, still send the configured STT request but
  omit the chat gateway credential.

## Alternatives

- Keep local Speaches: rejected because the host already serves GigaAM and the
  extra container duplicates model storage and inference.
- Call the GigaAM service directly with `NABERIUS_API_KEY`: rejected because it
  would expose the upstream server credential to the bot rather than use
  LiteLLM's gateway authorization.
- Send no credential to custom STT endpoints or send the chat key to every
  configured endpoint: rejected because arbitrary endpoints must not receive
  chat credentials. The key is restricted to the matching HTTPS origin.

## Consequences

- LiteLLM controls model access through the gateway key's model scope; the key
  must be allowed to call `stt` as well as the chat model.
- The gateway's 10 GiB body limit is far above Telegram's 20 MB `getFile` cap,
  so the default 20 MiB voice cap is not constrained by multipart framing.
  At 32 000 bytes/s, the default cap fits WAV retries up to about 655 s while
  the default duration cap remains 300 s.
- The old Speaches volume is left unused on disk and requires deliberate manual
  cleanup if an operator wants to reclaim its space.
- STT remains configurable for other endpoints, and requests to a different
  origin are sent without the chat key.

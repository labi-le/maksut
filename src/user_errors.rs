use crate::config::config;
use crate::{FailureDiagnostic, sanitize_text};
use core::fmt::Display;
use teloxide::{ApiError, RequestError};

/// Logs an internal failure and returns the static text a participant may see.
pub(crate) fn internal_reason(
    error: impl Display,
    context: &'static str,
    reason: &'static str,
) -> String {
    tracing::warn!(%error, "{}", context);
    reason.to_owned()
}

/// Describes an HTTP status for user-facing diagnostics.
pub(crate) const fn http_detail(status: u16) -> &'static str {
    match status {
        401 => "Authentication required",
        403 => "HTTP 403",
        404 => "HTTP 404",
        408 => "Timeout",
        429 => "HTTP 429",
        500 => "HTTP 500",
        502 => "HTTP 502",
        503 => "HTTP 503",
        504 => "HTTP 504",
        501 | 505..=599 => "HTTP 5xx",
        _ => "HTTP error",
    }
}

/// Formats a byte count as whole or tenths of a mebibyte.
pub(crate) fn format_mib(bytes: u64) -> String {
    const MIB: u64 = 1024 * 1024;
    let whole = bytes.checked_div(MIB).unwrap_or(0);
    let remainder = bytes.checked_rem(MIB).unwrap_or(0);
    let margin = MIB.checked_div(20).unwrap_or(0);
    // Within a twentieth of a mebibyte of a round number keeps the integer form.
    if remainder <= margin || remainder >= MIB.saturating_sub(margin) {
        let rounded = if remainder >= MIB.saturating_sub(margin) {
            whole.saturating_add(1)
        } else {
            whole
        };
        return format!("{rounded} МБ");
    }
    let mib = u128::from(MIB);
    let tenths = u128::from(bytes)
        .saturating_mul(10)
        .saturating_add(mib.checked_div(2).unwrap_or(0))
        .checked_div(mib)
        .unwrap_or(0);
    format!(
        "{}.{} МБ",
        tenths.checked_div(10).unwrap_or(0),
        tenths.checked_rem(10).unwrap_or(0)
    )
}

/// Builds the user-facing message for a download or delivery failure.
pub(crate) fn diagnostic_message(diagnostic: FailureDiagnostic, max_bytes: u64) -> String {
    tracing::trace!(
        stage = diagnostic.stage,
        detail = diagnostic.detail,
        "diagnostic category selected"
    );
    if diagnostic.stage == "delivery" {
        return delivery_message(&diagnostic, max_bytes);
    }
    stage_message(&diagnostic, max_bytes)
}

/// Builds the message for a failed Telegram delivery.
fn delivery_message(diagnostic: &FailureDiagnostic, max_bytes: u64) -> String {
    match diagnostic.detail {
        "Rate limit" | "HTTP 429" => {
            "Telegram временно ограничил отправку медиа (429). Попробуйте позже."
        }
        "File too large" | "Size limit" => {
            return format!(
                "Telegram отклонил медиа: размер файла превышает лимит Bot API ({}, {max_bytes} байт).",
                format_mib(max_bytes)
            );
        }
        "Insufficient rights" => "У бота недостаточно прав для отправки медиа в этот чат.",
        "Bot blocked" => "Бот заблокирован пользователем и не может отправить медиа.",
        "Bot kicked" => "Бот удалён из чата и не может отправить медиа.",
        "Invalid file ID" => "Telegram отклонил идентификатор сохранённого файла (file_id).",
        "Media format rejected" => {
            "Telegram не смог обработать формат или параметры медиафайла (IMAGE_PROCESS_FAILED / повреждённый контейнер)."
        }
        "Caption formatting error" => {
            "Telegram отклонил разметку подписи к медиа (ошибка HTML-тегов или длины подписи)."
        }
        "Reply message not found" => {
            "Telegram отклонил отправку медиа: исходное сообщение или ветка были удалены."
        }
        "Voice messages forbidden" => {
            "Telegram отклонил отправку аудио/голоса: у получателя запрещены голосовые сообщения."
        }
        "Timeout" => "Истекло время ожидания ответа Telegram; доставка медиа не подтверждена.",
        "Network error" => "Сетевая ошибка при связи с Telegram; доставка медиа не подтверждена.",
        "Invalid response" => "Telegram вернул некорректный ответ; доставка медиа не подтверждена.",
        "File I/O error" => "Не удалось прочитать файл для отправки в Telegram.",
        "Chat migrated" => "Чат перенесён в супергруппу; отправка в прежний чат невозможна.",
        "Chat unavailable" => "Чат недоступен для отправки медиа.",
        "Bot authorization failed" => "Telegram отклонил авторизацию бота.",
        _ => "Telegram отклонил отправку медиа (неизвестный код ответа Bot API; подробности в логе).",
    }
    .to_owned()
}

/// Builds the message for a failed download stage.
fn stage_message(diagnostic: &FailureDiagnostic, max_bytes: u64) -> String {
    let stage = diagnostic.stage;
    let message = match diagnostic.detail {
        "HTTP 403" => {
            "Сайт отказал в доступе к публикации или медиа (HTTP 403: антибот-защита или закрытый доступ)."
        }
        "HTTP 404" => {
            "Публикация или медиа не найдены на сайте (HTTP 404: пост удалён или ссылка неверна)."
        }
        "HTTP 429" => {
            "Сайт временно ограничил частоту запросов (HTTP 429: rate limit). Попробуйте позже."
        }
        "HTTP 500" => "На стороне сайта произошла ошибка сервера (HTTP 500). Попробуйте позже.",
        "HTTP 502" => "Сайт временно недоступен из-за ошибки шлюза (HTTP 502). Попробуйте позже.",
        "HTTP 503" => "Сайт временно недоступен (HTTP 503). Попробуйте позже.",
        "HTTP 504" => "Сервер сайта не дождался ответа (HTTP 504). Попробуйте позже.",
        "HTTP 5xx" => {
            "На стороне сайта произошла временная ошибка сервера (HTTP 5xx). Попробуйте позже."
        }
        "HTTP error" => "Сайт вернул ошибку HTTP; точная причина неизвестна.",
        "Private video" => "Публикация закрытая или приватная; сайт не предоставил доступ к медиа.",
        "Video unavailable" => {
            "Публикация или её медиа недоступны на сайте (удалено автором или скрыто)."
        }
        "Region blocked" => "Публикация недоступна в регионе сервера бота (геоблок).",
        "Members only" => "Публикация доступна только платным подписчикам канала (Members only).",
        "Video filtered" => return video_filtered_message(),
        "Format unavailable" => {
            "Сайт не выдал подходящий видеопоток со звуком (Requested format is not available); попробуйте ещё раз."
        }
        "Download interrupted" => {
            "Соединение с сайтом прервалось во время скачивания потока; попробуйте ещё раз."
        }
        "Processing failed" => "Не удалось перекодировать или собрать медиафайл через ffmpeg.",
        "Site access restricted" => {
            "Сайт ограничил доступ с IP сервера к этой публикации и не отдал медиа."
        }
        "Audience restricted" => {
            "Сайт ограничил аудиторию этой публикации (18+ / ограничение аккаунта) и не отдал медиа."
        }
        "Authentication required" => {
            "Сайт требует авторизацию (вход в аккаунт / капчу) для доступа к публикации."
        }
        "Age verification required" => {
            "Сайт требует подтверждения возраста (18+) в аккаунте для доступа к медиа."
        }
        "Cookies expired" => "Сессия авторизации на сайте истекла: требуется обновить cookies.",
        "Cookies unavailable" => "Не удалось подготовить cookies для авторизации на сайте.",
        "Timeout" => {
            return format!("Превышено время ожидания загрузки медиа с сайта (этап: {stage}).");
        }
        "Network error" => {
            return format!("Сетевая ошибка при загрузке медиа с сайта (этап: {stage}).");
        }
        "File I/O error" => {
            "Не удалось прочитать или сохранить файлы загрузки во временном хранилище."
        }
        "Empty photo" => "CDN сайта вернул пустой файл фото (0 байт).",
        "Temporary storage limit" => {
            "Превышен лимит временного хранилища для одной загрузки медиа."
        }
        "Size limit" | "File too large" => return size_limit_message(max_bytes),
        "Unsupported URL" => "Этот формат ссылки или раздел сайта не поддерживается загрузчиком.",
        "Unsupported format" => "Формат медиафайла в публикации не поддерживается для отправки.",
        "Extractor failed" => {
            "Загрузчик (yt-dlp) не смог разобрать страницу публикации (изменилась вёрстка или API сайта); точная причина неизвестна."
        }
        "Webpage unavailable" => {
            "Загрузчик не смог загрузить HTML-страницу публикации; точная причина неизвестна."
        }
        "API unavailable" => {
            "Загрузчик не смог получить ответ от внутреннего API сайта; точная причина неизвестна."
        }
        "No sendable media" | "Media not found" => {
            "В публикации не найдено медиа для отправки (пост содержит только текст или неподдерживаемые вложения)."
        }
        "Metadata failed" => {
            "Не удалось получить JSON-метаданные публикации через yt-dlp; точная причина неизвестна."
        }
        "Photo metadata failed" => {
            "Не удалось извлечь список фото со страницы публикации; точная причина неизвестна."
        }
        "Photo download failed" => {
            "Не удалось скачать файл фото с CDN сайта; точная причина неизвестна."
        }
        "Launch failed" => "Не удалось запустить процесс загрузчика медиа (yt-dlp).",
        "Attempt failed" => {
            "Процесс загрузчика медиа завершился с ошибкой при повторной попытке; точная причина неизвестна."
        }
        "Download failed" => return download_failed_message(diagnostic),
        "Preparation failed" => {
            "Не удалось подготовить рабочий каталог для повторной загрузки медиа."
        }
        "Resolution failed" => {
            "Не удалось раскрыть короткую ссылку (редирект не привёл на поддерживаемый пост); точная причина неизвестна."
        }
        "Media skipped" => return media_skipped_message(),
        _ => "Не удалось загрузить медиа; причина неизвестна.",
    };
    message.to_owned()
}

/// Explains a video rejected by the duration filter.
fn video_filtered_message() -> String {
    config().max_video_duration_secs().map_or_else(
        || "Это активный/предстоящий стрим; такие ролики не скачиваются.".to_owned(),
        |seconds| {
            format!(
                "Видео слишком длинное (лимит {} мин) или это активный/предстоящий стрим; такие ролики не скачиваются.",
                seconds.checked_div(60).unwrap_or(0)
            )
        },
    )
}

/// Explains a file that exceeds the Telegram size limit.
fn size_limit_message(max_bytes: u64) -> String {
    format!(
        "Размер медиа превышает допустимый лимит Telegram Bot API: {} ({max_bytes} байт).",
        format_mib(max_bytes)
    )
}

/// Explains a downloader failure with its exit code.
fn download_failed_message(diagnostic: &FailureDiagnostic) -> String {
    let code = diagnostic
        .exit_code
        .map_or_else(|| "неизвестен".to_owned(), |code| code.to_string());
    let stage = diagnostic.stage;
    format!("Загрузчик ({stage}) не смог скачать медиа (код выхода {code}); причина не распознана.")
}

/// Explains why some media files were skipped.
fn media_skipped_message() -> String {
    format!(
        "Некоторые медиафайлы в публикации пропущены (неподдерживаемый формат или превышен лимит в {} файлов).",
        config().media.max_files
    )
}

/// Categorizes a Telegram request failure for user-facing diagnostics.
pub(crate) fn request_diagnostic(error: &RequestError) -> FailureDiagnostic {
    let detail = match error {
        RequestError::Api(api) => api_detail(api),
        RequestError::RetryAfter(_) => "Rate limit",
        RequestError::Network(network) if network.is_timeout() => "Timeout",
        RequestError::Network(_) => "Network error",
        RequestError::InvalidJson { source: _, raw: _ } => "Invalid response",
        RequestError::Io(_) => "File I/O error",
        RequestError::MigrateToChatId(_) => "Chat migrated",
    };
    FailureDiagnostic::new("delivery", detail)
}

/// Builds the user-facing message for a Telegram request failure.
pub(crate) fn request_message(error: &RequestError, max_bytes: u64) -> String {
    if let RequestError::RetryAfter(seconds) = error {
        return format!(
            "Telegram временно ограничил отправку медиа (429). Повторите попытку через {} сек.",
            seconds.seconds(),
        );
    }
    diagnostic_message(request_diagnostic(error), max_bytes)
}

/// Returns whether the error names a stored file ID Telegram can no longer use.
pub(crate) const fn invalid_cached_file(error: &RequestError) -> bool {
    // Only teloxide's definitive typed ID errors permit a fresh-download restart.
    // An unrecognised API rejection may be ambiguous even if it mentions file IDs.
    matches!(
        error,
        RequestError::Api(
            ApiError::WrongFileId | ApiError::WrongFileIdOrUrl | ApiError::FileIdInvalid
        )
    )
}

/// A network failure worth repeating once: a refused or dropped connection,
/// never a timeout. A timeout may mean the server already accepted the bytes,
/// so a repeat risks a duplicate message.
pub(crate) fn upload_retry(error: &RequestError) -> bool {
    matches!(error, RequestError::Network(network) if !network.is_timeout())
}

/// Returns whether Telegram rejected the media format itself.
pub(crate) fn rejected_media_upload(error: &RequestError) -> bool {
    match error {
        RequestError::Api(ApiError::ImageProcessFailed) => true,
        RequestError::Api(ApiError::Unknown(description)) => format_rejection(description),
        RequestError::Api(_)
        | RequestError::MigrateToChatId(_)
        | RequestError::RetryAfter(_)
        | RequestError::Network(_)
        | RequestError::InvalidJson { source: _, raw: _ }
        | RequestError::Io(_) => false,
    }
}

/// Recognizes Telegram descriptions that reject a media format.
fn format_rejection(description: &str) -> bool {
    [
        "Bad Request: invalid media content type",
        "Bad Request: IMAGE_PROCESS_FAILED",
        "Bad Request: PHOTO_INVALID_DIMENSIONS",
        "Bad Request: PHOTO_SAVE_FILE_INVALID",
        "Bad Request: PHOTO_EXT_INVALID",
        "Bad Request: VIDEO_FILE_INVALID",
        "Bad Request: AUDIO_FILE_INVALID",
    ]
    .iter()
    .any(|known| description.eq_ignore_ascii_case(known))
}

/// Maps a typed Telegram API error to a diagnostic detail.
fn api_detail(error: &ApiError) -> &'static str {
    if matches!(
        error,
        ApiError::WrongFileId | ApiError::WrongFileIdOrUrl | ApiError::FileIdInvalid
    ) {
        return "Invalid file ID";
    }
    if matches!(error, ApiError::RequestEntityTooLarge) {
        return "File too large";
    }
    if matches!(error, ApiError::ImageProcessFailed) {
        return "Media format rejected";
    }
    if matches!(
        error,
        ApiError::NotEnoughRightsToPostMessages
            | ApiError::NotEnoughRightsToPinMessage
            | ApiError::NotEnoughRightsToManagePins
            | ApiError::NotEnoughRightsToChangeChatPermissions
            | ApiError::NotEnoughRightsToRestrict
    ) {
        return "Insufficient rights";
    }
    if matches!(error, ApiError::BotBlocked) {
        return "Bot blocked";
    }
    if matches!(
        error,
        ApiError::BotKicked | ApiError::BotKickedFromSupergroup | ApiError::BotKickedFromChannel
    ) {
        return "Bot kicked";
    }
    if matches!(error, ApiError::ChatNotFound) {
        return "Chat unavailable";
    }
    if matches!(error, ApiError::InvalidToken) {
        return "Bot authorization failed";
    }
    if let ApiError::Unknown(description) = error {
        return if format_rejection(description) {
            "Media format rejected"
        } else {
            unknown_api_detail(description)
        };
    }
    "Unknown Telegram rejection"
}

/// Maps an untyped Telegram API description to a diagnostic detail.
fn unknown_api_detail(description: &str) -> &'static str {
    // Never format, store, or forward the API description: it may contain URLs,
    // tokens, cookies, or raw JSON. Match only canonical leading cause phrases.
    let cause = ["Bad Request:", "Forbidden:", "Unauthorized:"]
        .iter()
        .find_map(|prefix| {
            description
                .get(..prefix.len())
                .filter(|leading| leading.eq_ignore_ascii_case(prefix))
                .map(|_| {
                    description
                        .get(prefix.len()..)
                        .unwrap_or_default()
                        .trim_start()
                })
        })
        .unwrap_or(description);

    for (phrase, detail) in [
        ("not enough rights", "Insufficient rights"),
        ("need administrator rights", "Insufficient rights"),
        ("have no rights to send a message", "Insufficient rights"),
        ("CHAT_WRITE_FORBIDDEN", "Insufficient rights"),
        ("CHAT_SEND_MEDIA_FORBIDDEN", "Insufficient rights"),
        ("CHAT_SEND_PHOTOS_FORBIDDEN", "Insufficient rights"),
        ("CHAT_SEND_VIDEOS_FORBIDDEN", "Insufficient rights"),
        ("CHAT_SEND_AUDIOS_FORBIDDEN", "Insufficient rights"),
        ("CHAT_SEND_DOCS_FORBIDDEN", "Insufficient rights"),
        ("bot was blocked by the user", "Bot blocked"),
        ("bot was kicked from a chat", "Bot kicked"),
        ("bot was kicked from the supergroup chat", "Bot kicked"),
        ("bot was kicked from the channel chat", "Bot kicked"),
        (
            "wrong file identifier/HTTP URL specified",
            "Invalid file ID",
        ),
        ("wrong file id", "Invalid file ID"),
        ("invalid file id", "Invalid file ID"),
        ("wrong remote file identifier specified", "Invalid file ID"),
        ("file is too big", "File too large"),
        ("file is too large", "File too large"),
        ("Request Entity Too Large", "File too large"),
        ("MEDIA_CAPTION_TOO_LONG", "Caption formatting error"),
        ("caption is too long", "Caption formatting error"),
        ("can't parse entities", "Caption formatting error"),
        ("message to be replied not found", "Reply message not found"),
        ("replied message not found", "Reply message not found"),
        ("TOPIC_CLOSED", "Insufficient rights"),
        ("TOPIC_DELETED", "Reply message not found"),
        ("VOICE_MESSAGES_FORBIDDEN", "Voice messages forbidden"),
        ("WEBPAGE_CURL_FAILED", "Media format rejected"),
        ("WEBPAGE_MEDIA_EMPTY", "Media format rejected"),
        ("failed to get HTTP URL content", "Media format rejected"),
    ] {
        if cause
            .get(..phrase.len())
            .is_some_and(|leading| leading.eq_ignore_ascii_case(phrase))
            && cause
                .get(phrase.len()..)
                .and_then(|tail| tail.chars().next())
                .is_none_or(|next| next.is_ascii_whitespace() || matches!(next, ':' | '.' | ';'))
        {
            return detail;
        }
    }
    tracing::warn!(
        chars = cause.chars().count(),
        "unmapped Telegram API media error"
    );
    tracing::trace!(
        detail = %sanitize_text(cause),
        "unmapped Telegram API media error"
    );
    "Unknown Telegram rejection"
}

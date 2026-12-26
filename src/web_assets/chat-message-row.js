"use strict";

import { openMediaLightbox } from "./media-lightbox.js";
import { appendInlineText } from "./message-text.js";
import { button, element, formatTime } from "./common.js";

const LIGHTBOX_KINDS = ["photo", "sticker", "animation", "video", "video_note"];

export function pauseMediaIn(root) {
  for (const media of root.querySelectorAll("video, audio")) {
    if (!media.paused) {
      media.pause();
    }
  }
}

export function hasPlayingMedia(root) {
  for (const media of root.querySelectorAll("video, audio")) {
    if (!media.paused && !media.ended) {
      return true;
    }
  }
  return false;
}

function prefersReducedMotion() {
  return (
    typeof window.matchMedia === "function" &&
    window.matchMedia("(prefers-reduced-motion: reduce)").matches
  );
}

export function setProcessing(btn, active) {
  if (active) {
    btn.dataset.processing = "true";
    btn.setAttribute("aria-disabled", "true");
  } else {
    delete btn.dataset.processing;
    btn.removeAttribute("aria-disabled");
  }
}

function mediaKindLabel(kind) {
  if (kind === "photo") return "изображение";
  if (kind === "sticker") return "стикер";
  if (kind === "animation" || kind === "video" || kind === "video_note") return "видео";
  if (kind === "voice" || kind === "audio") return "аудио";
  return "медиа";
}

function mediaOpenLabel(kind) {
  if (kind === "sticker") return "Открыть стикер";
  if (kind === "animation" || kind === "video" || kind === "video_note") return "Открыть видео";
  return "Открыть изображение";
}

function badge(label, className) {
  return element("span", "badge " + className, label);
}

function mediaDownloadLink(media, url) {
  const link = element("a", "chat-media-link", "скачать " + media.kind);
  link.href = url;
  link.target = "_blank";
  link.rel = "noopener noreferrer";
  return link;
}

export function opensLightbox(media) {
  if (!media || !media.available) {
    return false;
  }
  const mime = typeof media.mime === "string" ? media.mime : "";
  if (mime.startsWith("image/") || mime.startsWith("video/")) {
    return true;
  }
  return !mime && LIGHTBOX_KINDS.includes(media.kind);
}

export function lightboxItem(message, chatId) {
  return {
    messageId: message.id,
    url: "/api/chats/" + encodeURIComponent(chatId) + "/media/" + message.id,
    kind: message.media.kind,
    mime: typeof message.media.mime === "string" ? message.media.mime : "",
    description: message.media.description ? message.media.description : ""
  };
}

export function rebuildLightbox(state) {
  const lightbox = [];
  const indexMap = new Map();
  for (const message of state.messages) {
    if (opensLightbox(message.media)) {
      indexMap.set(message.id, lightbox.length);
      lightbox.push(lightboxItem(message, state.chatId));
    }
  }
  state.lightbox = lightbox;
  state.lightboxIndex = indexMap;
}

function openLightboxAt(state, messageId) {
  const index = state.lightboxIndex.get(messageId);
  if (index !== undefined) {
    openMediaLightbox(state.lightbox, index, state.host);
  }
}

function appendMedia(item, media, chatId, messageId, state) {
  const url = "/api/chats/" + encodeURIComponent(chatId) + "/media/" + messageId;
  const mime = typeof media.mime === "string" ? media.mime : "";
  const imageKind = media.kind === "photo" || media.kind === "sticker";
  const videoKind =
    media.kind === "animation" || media.kind === "video" || media.kind === "video_note";
  const audioKind = media.kind === "voice" || media.kind === "audio";
  const hasLightbox = state.lightboxIndex.has(messageId);
  const descId = "media-desc-" + messageId;
  if (!media.available) {
    item.append(element("p", "hint", "медиа не сохранено"));
  } else if (mime.startsWith("image/") || (!mime && imageKind)) {
    const image = document.createElement("img");
    image.className = "chat-media";
    image.loading = "lazy";
    image.alt = media.description ? media.description : mediaKindLabel(media.kind);
    image.src = url;
    image.onerror = () => {
      const target =
        image.parentElement && image.parentElement.classList.contains("chat-media-frame")
          ? image.parentElement
          : image;
      target.replaceWith(mediaDownloadLink(media, url));
    };
    if (hasLightbox) {
      const frame = document.createElement("button");
      frame.type = "button";
      frame.className = "chat-media-frame";
      frame.setAttribute("aria-label", mediaOpenLabel(media.kind));
      frame.setAttribute("aria-describedby", descId);
      frame.append(image);
      frame.addEventListener("click", () => openLightboxAt(state, messageId));
      item.append(frame);
    } else {
      item.append(image);
    }
  } else if (mime.startsWith("video/") || (!mime && videoKind)) {
    const video = document.createElement("video");
    video.className = "chat-media";
    video.controls = true;
    video.playsInline = true;
    const loop =
      !prefersReducedMotion() && (media.kind === "animation" || media.kind === "video_note");
    if (loop) {
      video.loop = true;
      video.autoplay = true;
      video.muted = true;
    }
    video.preload = "metadata";
    video.setAttribute("aria-describedby", descId);
    video.src = url;
    item.append(video);
    if (hasLightbox) {
      const expand = button(mediaOpenLabel(media.kind), "chat-media-expand", () =>
        openLightboxAt(state, messageId)
      );
      expand.setAttribute("aria-describedby", descId);
      item.append(expand);
    }
  } else if (mime.startsWith("audio/") || (!mime && audioKind)) {
    const audio = document.createElement("audio");
    audio.className = "chat-media";
    audio.controls = true;
    audio.preload = "metadata";
    audio.setAttribute("aria-describedby", descId);
    audio.src = url;
    item.append(audio);
  } else {
    item.append(mediaDownloadLink(media, url));
  }
  const description = element("p", "chat-media-desc");
  description.id = descId;
  appendInlineText(description, media.description ? media.description : "описание отсутствует");
  item.append(description);
}

export function messageRow(message, state, onForget) {
  const item = element("li", "message");
  item.dataset.messageId = String(message.id);
  const head = element("p", "meta");
  const stamp = formatTime(message.created_at);
  head.append(
    document.createTextNode(stamp ? message.author_name + " · " + stamp : message.author_name)
  );
  if (message.flags & 1) head.append(badge("инъекция", "bad"));
  if (message.flags & 2) head.append(badge("секрет", "bad"));
  if (message.flags & 4 && !message.media) head.append(badge("мусор", "warn"));
  if (message.flags & 8) head.append(badge("игнор", "warn"));
  if (message.flags & 16) head.append(badge("забыто", "bad"));
  if (message.compacted && !(message.flags & 16)) {
    head.append(badge("вне недавнего контекста", "muted"));
  }
  const header = element("div", "message-head");
  header.append(head);
  if ((message.flags & 16) === 0) {
    const forget = button("Забыть", "ghost danger", () => onForget(message, forget));
    forget.id = state.idPrefix + "forget-" + message.id;
    forget.setAttribute("aria-label", "Забыть сообщение от " + message.author_name);
    header.append(forget);
  }
  item.append(header);
  if (message.text !== "[вложение]") {
    const body = element("p", "body");
    appendInlineText(body, message.text);
    item.append(body);
  } else if (!message.media) {
    item.append(element("p", "hint", "медиа не сохранено"));
  }
  if (message.media) {
    appendMedia(item, message.media, state.chatId, message.id, state);
  }
  return item;
}

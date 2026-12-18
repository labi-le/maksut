"use strict";

import { openMediaLightbox } from "./media-lightbox.js";
import { appendInlineText } from "./message-text.js";
import {
  api,
  button,
  clearLoading,
  element,
  focusById,
  formatTime,
  pluralRu,
  reportError,
  send,
  setLoading,
  setStatus
} from "./common.js";

const CHAT_STORAGE_KEY = "maksut.chat";
const POLL_INTERVAL_MS = 5000;
const MESSAGE_FOCUS_SELECTORS = [
  "video.chat-media",
  "audio.chat-media",
  "button.chat-media-frame",
  "button.chat-media-expand",
  "a.chat-media-link",
  ".body a",
  ".chat-media-desc a",
  ".message-head button"
];
let chatCache = null;
let pollState = null;
let renderRequest = 0;

function pauseMediaIn(root) {
  for (const media of root.querySelectorAll("video, audio")) {
    if (!media.paused) {
      media.pause();
    }
  }
}

function hasPlayingMedia(root) {
  for (const media of root.querySelectorAll("video, audio")) {
    if (!media.paused && !media.ended) {
      return true;
    }
  }
  return false;
}

function messageSignature(messages) {
  return messages
    .map((message) => {
      let media = "-";
      if (message.media) {
        const description = message.media.description ? message.media.description.length : 0;
        media = [message.media.available ? 1 : 0, message.media.mime || "", description].join(":");
      }
      return [
        message.id,
        message.flags,
        message.compacted ? 1 : 0,
        media
      ].join(":");
    })
    .join("|");
}

function chatMemoryPath(chatId) {
  return "/api/chats/" + encodeURIComponent(chatId) + "/memory";
}

function setProcessing(button, active) {
  if (active) {
    button.dataset.processing = "true";
    button.setAttribute("aria-disabled", "true");
  } else {
    delete button.dataset.processing;
    button.removeAttribute("aria-disabled");
  }
}

function prefersReducedMotion() {
  return (
    typeof window.matchMedia === "function" &&
    window.matchMedia("(prefers-reduced-motion: reduce)").matches
  );
}

function mediaKindLabel(kind) {
  if (kind === "photo") {
    return "изображение";
  }
  if (kind === "sticker") {
    return "стикер";
  }
  if (kind === "animation" || kind === "video" || kind === "video_note") {
    return "видео";
  }
  if (kind === "voice" || kind === "audio") {
    return "аудио";
  }
  return "медиа";
}

function mediaOpenLabel(kind) {
  if (kind === "sticker") {
    return "Открыть стикер";
  }
  if (kind === "animation" || kind === "video" || kind === "video_note") {
    return "Открыть видео";
  }
  return "Открыть изображение";
}

export function stopChatPolling() {
  if (pollState) {
    window.clearInterval(pollState.timer);
    pollState = null;
  }
}

function startChatPolling(chatId, container, host, messages) {
  stopChatPolling();
  if (!container.isConnected || container.offsetParent === null) {
    return;
  }
  const state = {
    chatId: chatId,
    container: container,
    host: host,
    signature: messageSignature(messages),
    timer: 0
  };
  state.timer = window.setInterval(() => {
    pollChatMemory(state);
  }, POLL_INTERVAL_MS);
  pollState = state;
}

async function pollChatMemory(state) {
  if (pollState !== state) {
    return;
  }
  if (!state.container.isConnected || state.container.offsetParent === null) {
    stopChatPolling();
    return;
  }
  if (document.hidden) {
    return;
  }
  let data;
  try {
    data = await api(chatMemoryPath(state.chatId));
  } catch (error) {
    // Transient failures must not stop the timer; the next tick retries.
    return;
  }
  if (pollState !== state) {
    return;
  }
  const signature = messageSignature(data.messages);
  if (signature === state.signature || hasPlayingMedia(state.host)) {
    return;
  }
  state.signature = signature;
  const scrollTop = state.container.scrollTop;
  const pageTop = window.scrollY;
  renderMessageBlocks(
    state.host,
    state.chatId,
    data.messages,
    () => renderChatMemory(state.container, state.chatId)
  );
  state.container.scrollTop = scrollTop;
  window.scrollTo(window.scrollX, pageTop);
}

export async function loadChatList(force) {
  if (!chatCache || force) {
    chatCache = await api("/api/chats");
  }
  return chatCache;
}

export function chatLabel(row) {
  return row.title ? row.title : "чат " + row.chat_id;
}

export function selectedChatId() {
  const raw = window.localStorage.getItem(CHAT_STORAGE_KEY);
  const id = Number(raw);
  return Number.isInteger(id) && id !== 0 ? id : null;
}

export function rememberChatId(id) {
  if (Number.isInteger(id) && id !== 0) {
    window.localStorage.setItem(CHAT_STORAGE_KEY, String(id));
  }
}

export function fillChatSelect(select, rows, selected, totalChats) {
  select.replaceChildren();
  const placeholder = document.createElement("option");
  placeholder.value = "";
  placeholder.textContent = rows.length
    ? "выберите чат"
    : totalChats
      ? "ничего не найдено"
      : "чатов нет";
  select.append(placeholder);
  for (const row of rows) {
    const option = document.createElement("option");
    option.value = String(row.chat_id);
    option.textContent = chatLabel(row);
    select.append(option);
  }
  select.value = selected === null ? "" : String(selected);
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

const LIGHTBOX_KINDS = ["photo", "sticker", "animation", "video", "video_note"];

function opensLightbox(media) {
  if (!media || !media.available) {
    return false;
  }
  const mime = typeof media.mime === "string" ? media.mime : "";
  if (mime.startsWith("image/") || mime.startsWith("video/")) {
    return true;
  }
  return !mime && LIGHTBOX_KINDS.includes(media.kind);
}

function lightboxItem(message, chatId) {
  return {
    messageId: message.id,
    url: "/api/chats/" + encodeURIComponent(chatId) + "/media/" + message.id,
    kind: message.media.kind,
    mime: typeof message.media.mime === "string" ? message.media.mime : "",
    description: message.media.description ? message.media.description : ""
  };
}

function appendMedia(item, media, chatId, messageId, lightbox, focusTarget) {
  const url = "/api/chats/" + encodeURIComponent(chatId) + "/media/" + messageId;
  const mime = typeof media.mime === "string" ? media.mime : "";
  const imageKind = media.kind === "photo" || media.kind === "sticker";
  const videoKind =
    media.kind === "animation" || media.kind === "video" || media.kind === "video_note";
  const audioKind = media.kind === "voice" || media.kind === "audio";
  const index = lightbox.findIndex((entry) => entry.messageId === messageId);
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
    if (index >= 0) {
      const frame = document.createElement("button");
      frame.type = "button";
      frame.className = "chat-media-frame";
      frame.setAttribute("aria-label", mediaOpenLabel(media.kind));
      frame.setAttribute("aria-describedby", descId);
      frame.append(image);
      frame.addEventListener("click", () => openMediaLightbox(lightbox, index, focusTarget));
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
      !prefersReducedMotion() &&
      (media.kind === "animation" || media.kind === "video_note");
    if (loop) {
      video.loop = true;
      video.autoplay = true;
      video.muted = true;
    }
    video.preload = "metadata";
    video.setAttribute("aria-describedby", descId);
    video.src = url;
    item.append(video);
    if (index >= 0) {
      const expand = button(mediaOpenLabel(media.kind), "chat-media-expand", () =>
        openMediaLightbox(lightbox, index, focusTarget)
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
  appendInlineText(
    description,
    media.description ? media.description : "описание отсутствует"
  );
  item.append(description);
}

function messageRow(message, chatId, rerender, lightbox, focusTarget, idPrefix) {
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
  if (message.compacted) head.append(badge("сжато", "muted"));
  const header = element("div", "message-head");
  header.append(head);
  if (!message.compacted) {
    const forget = button("Забыть", "ghost danger", async () => {
      if (forget.dataset.processing === "true") {
        return;
      }
      if (!window.confirm("Скрыть это сообщение из памяти чата? Транскрипт останется.")) {
        return;
      }
      setProcessing(forget, true);
      try {
        await send("/api/chats/" + encodeURIComponent(chatId) + "/forget", "POST", {
          id: message.id
        });
        if (await rerender()) {
          setStatus("Сообщение скрыто из памяти", false);
        }
      } catch (error) {
        reportError(error);
      } finally {
        setProcessing(forget, false);
      }
    });
    forget.id = idPrefix + "forget-" + message.id;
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
    appendMedia(item, message.media, chatId, message.id, lightbox, focusTarget);
  }
  return item;
}

function captureMessageFocus(host) {
  const active = document.activeElement;
  if (!(active instanceof HTMLElement) || !host.contains(active)) {
    return null;
  }
  const row = active.closest("li.message");
  if (!row || !row.dataset.messageId) {
    return null;
  }
  const selector = MESSAGE_FOCUS_SELECTORS.find((candidate) => active.matches(candidate));
  if (!selector) {
    return null;
  }
  const matches = Array.from(row.querySelectorAll(selector));
  return {
    messageId: row.dataset.messageId,
    selector: selector,
    index: matches.indexOf(active)
  };
}

function restoreMessageFocus(host, snapshot) {
  if (!snapshot) {
    return;
  }
  for (const row of host.querySelectorAll("li.message")) {
    if (row.dataset.messageId !== snapshot.messageId) {
      continue;
    }
    const target = row.querySelectorAll(snapshot.selector)[snapshot.index];
    if (target instanceof HTMLElement) {
      target.focus({ preventScroll: true });
      return;
    }
  }
  focusById(host, null);
}

function renderMessageBlocks(host, chatId, messages, rerender) {
  const focus = captureMessageFocus(host);
  pauseMediaIn(host);
  host.replaceChildren();
  if (!messages.length) {
    host.append(element("p", "hint", "Сообщений нет."));
    restoreMessageFocus(host, focus);
    return;
  }
  const list = element("ul", "messages");
  const lightbox = messages
    .filter((message) => opensLightbox(message.media))
    .map((message) => lightboxItem(message, chatId));
  const containerId =
    host.parentElement && host.parentElement.id ? host.parentElement.id : "chat-memory";
  const idPrefix = containerId + "-";
  for (const message of messages) {
    list.append(messageRow(message, chatId, rerender, lightbox, host, idPrefix));
  }
  host.append(list);
  restoreMessageFocus(host, focus);
}

export async function renderChatMemory(container, chatId) {
  const reqId = ++renderRequest;
  stopChatPolling();
  const active = document.activeElement;
  const focusId =
    active instanceof HTMLElement && active.id && container.contains(active) ? active.id : null;
  const canRestore = () => {
    const current = document.activeElement;
    return !current || current === document.body || current === document.documentElement;
  };
  pauseMediaIn(container);
  container.replaceChildren();
  if (!chatId) {
    container.dataset.messageCount = "0";
    container.append(element("p", "hint", "Выберите чат."));
    if (focusId && canRestore()) {
      focusById(container, "#" + focusId);
    }
    return true;
  }
  const token = setLoading();
  let data;
  try {
    data = await api(chatMemoryPath(chatId));
  } catch (error) {
    clearLoading(token);
    if (reqId !== renderRequest) {
      return false;
    }
    reportError(error);
    if (focusId && canRestore()) {
      focusById(container, null);
    }
    return false;
  }
  clearLoading(token);
  if (reqId !== renderRequest) {
    return false;
  }
  pauseMediaIn(container);
  container.replaceChildren();
  container.dataset.messageCount = String(data.messages ? data.messages.length : 0);
  const rerender = () => renderChatMemory(container, chatId);
  const idPrefix = container.id ? container.id + "-" : "chat-memory-";

  const summaryCard = element("section", "card");
  summaryCard.append(element("h3", null, "Сводка"));
  if (data.summary) {
    summaryCard.append(
      element(
        "p",
        "meta",
        "обновлена " +
          formatTime(data.summary.updated_at) +
          " · " +
          data.summary.chars +
          " " +
          pluralRu(data.summary.chars, ["символ", "символа", "символов"])
      )
    );
  } else {
    summaryCard.append(element("p", "hint", "Сводки нет — она появится после сжатия переписки."));
  }
  const editor = document.createElement("textarea");
  editor.className = "mono";
  editor.rows = 6;
  editor.setAttribute("aria-label", "Сводка");
  editor.value = data.summary ? data.summary.text : "";
  summaryCard.append(editor);

  const actions = element("div", "actions");
  const save = button("Сохранить сводку", "primary", async () => {
    if (save.dataset.processing === "true") {
      return;
    }
    setProcessing(save, true);
    try {
      await send("/api/chats/" + encodeURIComponent(chatId) + "/memory", "PUT", {
        summary: editor.value
      });
      if (await rerender()) {
        setStatus("Сводка сохранена", false);
      }
    } catch (error) {
      reportError(error);
    } finally {
      setProcessing(save, false);
    }
  });
  save.id = idPrefix + "summary-save";
  actions.append(save);
  if (data.summary) {
    const remove = button("Удалить сводку", "danger", async () => {
      if (remove.dataset.processing === "true") {
        return;
      }
      if (!window.confirm("Удалить сводку чата? Сообщения останутся.")) {
        return;
      }
      setProcessing(remove, true);
      try {
        await api("/api/chats/" + encodeURIComponent(chatId) + "/memory", { method: "DELETE" });
        if (await rerender()) {
          setStatus("Сводка удалена", false);
        }
      } catch (error) {
        reportError(error);
      } finally {
        setProcessing(remove, false);
      }
    });
    remove.id = idPrefix + "summary-delete";
    actions.append(remove);
  }
  summaryCard.append(actions);
  container.append(summaryCard);

  container.append(element("h3", null, "Последние сообщения"));
  const messagesHost = element("div", "messages-host");
  messagesHost.tabIndex = -1;
  messagesHost.dataset.focusHost = "";
  messagesHost.setAttribute("role", "group");
  messagesHost.setAttribute("aria-label", "Сообщения чата");
  renderMessageBlocks(messagesHost, chatId, data.messages, rerender);
  container.append(messagesHost);
  startChatPolling(chatId, container, messagesHost, data.messages);
  if (focusId && canRestore()) {
    if (focusId.startsWith(idPrefix + "forget-")) {
      focusById(messagesHost, "#" + focusId);
    } else {
      focusById(container, "#" + focusId);
    }
  }
  return true;
}

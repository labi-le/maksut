"use strict";

import {
  hasPlayingMedia,
  lightboxItem,
  messageRow,
  opensLightbox,
  pauseMediaIn,
  rebuildLightbox,
  setProcessing
} from "./chat-message-row.js";
import { api, button, element, focusById, reportError, send, setStatus } from "./common.js";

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
let pollState = null;

export { pauseMediaIn };

export function chatMemoryPath(chatId, beforeId) {
  const base = "/api/chats/" + encodeURIComponent(chatId) + "/memory";
  if (beforeId === undefined || beforeId === null) {
    return base;
  }
  return base + "?before_id=" + encodeURIComponent(beforeId);
}

function singleMessageSignature(message) {
  let media = "-";
  if (message.media) {
    const description = message.media.description ? message.media.description.length : 0;
    media = [message.media.available ? 1 : 0, message.media.mime || "", description].join(":");
  }
  return [message.id, message.flags, message.compacted ? 1 : 0, media].join(":");
}

function messageSignature(messages) {
  return messages.map(singleMessageSignature).join("|");
}

function disconnectObserver(state) {
  if (state && state.observer) {
    state.observer.disconnect();
    state.observer = null;
  }
}

export function stopChatPolling() {
  if (pollState) {
    window.clearInterval(pollState.timer);
    disconnectObserver(pollState);
    pollState = null;
  }
}

function buildRow(message, state) {
  return messageRow(message, state, async (target, forgetBtn) => {
    if (forgetBtn.dataset.processing === "true") {
      return;
    }
    if (!window.confirm("Скрыть это сообщение из памяти чата? Транскрипт останется.")) {
      return;
    }
    setProcessing(forgetBtn, true);
    try {
      await send("/api/chats/" + encodeURIComponent(state.chatId) + "/forget", "POST", {
        id: target.id
      });
      markMessageForgotten(state, target.id);
      setStatus("Сообщение скрыто из памяти", false);
      focusById(state.host, null);
    } catch (error) {
      reportError(error);
      setProcessing(forgetBtn, false);
    }
  });
}

function markMessageForgotten(state, messageId) {
  const index = state.messages.findIndex((entry) => entry.id === messageId);
  if (index < 0) {
    return;
  }
  const current = state.messages[index];
  const updated = Object.assign({}, current, { flags: current.flags | 16, compacted: true });
  state.messages[index] = updated;
  const oldRow = state.rowEls.get(messageId);
  if (oldRow && oldRow.parentElement) {
    const newRow = buildRow(updated, state);
    oldRow.replaceWith(newRow);
    state.rowEls.set(messageId, newRow);
  }
  if (index < state.headCount) {
    state.headSignature = messageSignature(state.messages.slice(0, state.headCount));
  }
}

function captureMessageFocus(host) {
  const active = document.activeElement;
  if (!(active instanceof HTMLElement) || !host.contains(active)) {
    return null;
  }
  if (active.matches("button[data-load-more]")) {
    return { loadMore: true };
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
  if (snapshot.loadMore) {
    const btn = host.querySelector("button[data-load-more]");
    if (btn instanceof HTMLElement && !btn.hidden) {
      btn.focus({ preventScroll: true });
      return;
    }
    focusById(host, null);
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

function renderMoreControl(state) {
  const footer = state.moreEl;
  if (!footer) {
    return;
  }
  if (!state.hasMore) {
    footer.hidden = true;
    disconnectObserver(state);
    if (state.moreBtn) {
      setProcessing(state.moreBtn, false);
    }
    return;
  }
  footer.hidden = false;
  if (!state.moreBtn) {
    const moreButton = button("Показать ещё", "ghost", () => {
      if (moreButton.dataset.processing === "true") {
        return;
      }
      loadOlderMessages(state);
    });
    moreButton.dataset.loadMore = "true";
    state.moreBtn = moreButton;
    footer.append(moreButton);
  }
  const btn = state.moreBtn;
  if (state.loadingMore) {
    btn.textContent = "Загружаю старые сообщения...";
    btn.className = "ghost";
    setProcessing(btn, true);
    return;
  }
  setProcessing(btn, false);
  btn.textContent = state.loadError ? "Повторить загрузку" : "Показать ещё";
  btn.className = state.loadError ? "secondary" : "ghost";
}

function observeLoadMore(state) {
  disconnectObserver(state);
  if (
    pollState !== state ||
    !state.hasMore ||
    state.loadError ||
    !state.moreEl ||
    typeof window.IntersectionObserver !== "function"
  ) {
    return;
  }
  const observer = new window.IntersectionObserver(
    (entries) => {
      if (entries.some((entry) => entry.isIntersecting)) {
        loadOlderMessages(state);
      }
    },
    { rootMargin: "300px 0px" }
  );
  observer.observe(state.moreEl);
  state.observer = observer;
}

async function loadOlderMessages(state) {
  if (pollState !== state || !state.hasMore || state.loadingMore || !state.messages.length) {
    return;
  }
  const oldest = state.messages[state.messages.length - 1];
  state.loadingMore = true;
  state.loadError = false;
  renderMoreControl(state);
  let data;
  try {
    data = await api(chatMemoryPath(state.chatId, oldest.id));
  } catch (error) {
    if (pollState !== state) {
      return;
    }
    state.loadingMore = false;
    state.loadError = true;
    disconnectObserver(state);
    renderMoreControl(state);
    reportError(error);
    return;
  }
  if (pollState !== state) {
    return;
  }
  const incoming = Array.isArray(data.messages) ? data.messages : [];
  const appended = incoming.filter((message) => !state.loadedIds.has(message.id));
  for (const message of appended) {
    state.messages.push(message);
    state.loadedIds.add(message.id);
    if (opensLightbox(message.media)) {
      state.lightboxIndex.set(message.id, state.lightbox.length);
      state.lightbox.push(lightboxItem(message, state.chatId));
    }
    if (state.listEl) {
      const row = buildRow(message, state);
      state.rowEls.set(message.id, row);
      state.listEl.append(row);
    }
  }
  state.hasMore = Boolean(data.has_more) && appended.length > 0;
  state.loadingMore = false;
  state.container.dataset.messageCount = String(state.messages.length);
  renderMoreControl(state);
  if (state.hasMore) {
    observeLoadMore(state);
  }
}

function reconcilePolledHead(state, fresh, freshHasMore) {
  if (!fresh.length) {
    state.messages = [];
    state.loadedIds.clear();
    state.rowEls.clear();
    state.lightbox = [];
    state.lightboxIndex.clear();
    state.headCount = 0;
    state.hasMore = false;
    renderMessageBlocks(state);
    return;
  }
  const hasOverlap = fresh.some((message) => state.loadedIds.has(message.id));
  const prevHeadId = state.messages.length ? state.messages[0].id : null;
  const minFreshId = fresh[fresh.length - 1].id;
  if (!state.listEl || (prevHeadId !== null && !hasOverlap && minFreshId > prevHeadId)) {
    // More than one page arrived between polls (or list was empty); reset to the contiguous head.
    state.messages = fresh.slice();
    state.headCount = fresh.length;
    state.hasMore = Boolean(freshHasMore);
    renderMessageBlocks(state);
    return;
  }
  const freshIds = new Set(fresh.map((message) => message.id));
  const existingHeadMap = new Map();
  const olderTail = [];
  let headMediaChanged = false;
  let removedCount = 0;
  for (const existing of state.messages) {
    if (existing.id < minFreshId) {
      olderTail.push(existing);
    } else if (freshIds.has(existing.id)) {
      existingHeadMap.set(existing.id, existing);
    } else {
      const oldRow = state.rowEls.get(existing.id);
      if (oldRow) {
        oldRow.remove();
        state.rowEls.delete(existing.id);
      }
      state.loadedIds.delete(existing.id);
      if (state.lightboxIndex.has(existing.id)) {
        headMediaChanged = true;
      }
      removedCount += 1;
    }
  }
  state.messages = fresh.concat(olderTail);
  state.headCount = fresh.length;
  if (!olderTail.length) {
    state.hasMore = Boolean(freshHasMore);
  }
  const hasNewOrChangedMedia =
    headMediaChanged ||
    removedCount > 0 ||
    fresh.some((message) => {
      const prev = existingHeadMap.get(message.id);
      if (!prev) {
        return opensLightbox(message.media);
      }
      return (
        singleMessageSignature(prev) !== singleMessageSignature(message) &&
        (opensLightbox(prev.media) || opensLightbox(message.media))
      );
    });
  if (hasNewOrChangedMedia) {
    rebuildLightbox(state);
  }
  const focus = captureMessageFocus(state.host);
  let anchor = state.listEl.firstChild;
  for (const message of fresh) {
    const prev = existingHeadMap.get(message.id);
    if (!prev) {
      state.loadedIds.add(message.id);
      const row = buildRow(message, state);
      state.rowEls.set(message.id, row);
      state.listEl.insertBefore(row, anchor);
    } else {
      let currentRow = state.rowEls.get(message.id);
      if (singleMessageSignature(prev) !== singleMessageSignature(message)) {
        const row = buildRow(message, state);
        if (currentRow && currentRow.parentElement) {
          currentRow.replaceWith(row);
        } else {
          state.listEl.insertBefore(row, anchor);
        }
        state.rowEls.set(message.id, row);
        currentRow = row;
      }
      if (currentRow && currentRow.parentElement) {
        anchor = currentRow.nextSibling;
      }
    }
  }
  renderMoreControl(state);
  restoreMessageFocus(state.host, focus);
}

async function pollChatMemory(state) {
  if (pollState !== state) {
    return;
  }
  if (!state.container.isConnected || state.container.offsetParent === null) {
    stopChatPolling();
    return;
  }
  if (document.hidden || state.loadingMore) {
    return;
  }
  let data;
  try {
    data = await api(chatMemoryPath(state.chatId));
  } catch (error) {
    // Transient failures must not stop the timer; the next tick retries.
    return;
  }
  if (pollState !== state || state.loadingMore) {
    return;
  }
  const fresh = Array.isArray(data.messages) ? data.messages : [];
  const signature = messageSignature(fresh);
  if (signature === state.headSignature || hasPlayingMedia(state.host)) {
    return;
  }
  state.headSignature = signature;
  const scrollTop = state.container.scrollTop;
  const pageTop = window.scrollY;
  reconcilePolledHead(state, fresh, data.has_more);
  state.container.dataset.messageCount = String(state.messages.length);
  observeLoadMore(state);
  state.container.scrollTop = scrollTop;
  window.scrollTo(window.scrollX, pageTop);
}

export function renderMessageBlocks(state) {
  const host = state.host;
  const focus = captureMessageFocus(host);
  pauseMediaIn(host);
  host.replaceChildren();
  state.listEl = null;
  state.moreEl = null;
  state.moreBtn = null;
  state.rowEls = new Map();
  state.loadedIds = new Set(state.messages.map((message) => message.id));
  rebuildLightbox(state);
  if (!state.messages.length) {
    host.append(element("p", "hint", "Сообщений нет."));
    restoreMessageFocus(host, focus);
    return;
  }
  const list = element("ul", "messages");
  state.listEl = list;
  for (const message of state.messages) {
    const row = buildRow(message, state);
    state.rowEls.set(message.id, row);
    list.append(row);
  }
  const footer = element("div", "messages-more");
  state.moreEl = footer;
  renderMoreControl(state);
  host.append(list, footer);
  restoreMessageFocus(host, focus);
}

export function mountChatMessages(container, host, chatId, idPrefix, initialMessages, hasMore) {
  const state = {
    chatId: chatId,
    container: container,
    host: host,
    idPrefix: idPrefix,
    messages: initialMessages.slice(),
    loadedIds: new Set(),
    rowEls: new Map(),
    lightbox: [],
    lightboxIndex: new Map(),
    listEl: null,
    moreEl: null,
    moreBtn: null,
    hasMore: Boolean(hasMore),
    loadingMore: false,
    loadError: false,
    observer: null,
    headCount: initialMessages.length,
    headSignature: messageSignature(initialMessages),
    timer: 0
  };
  renderMessageBlocks(state);
  stopChatPolling();
  pollState = state;
  if (!state.container.isConnected || state.container.offsetParent === null) {
    return;
  }
  state.timer = window.setInterval(() => {
    pollChatMemory(state);
  }, POLL_INTERVAL_MS);
  observeLoadMore(state);
}

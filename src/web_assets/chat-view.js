"use strict";

import {
  chatMemoryPath,
  mountChatMessages,
  pauseMediaIn,
  stopChatPolling
} from "./chat-messages.js";
import {
  api,
  clearLoading,
  element,
  focusById,
  reportError,
  setLoading
} from "./common.js";

const CHAT_STORAGE_KEY = "maksut.chat";
let chatCache = null;
let renderRequest = 0;

export { stopChatPolling };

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
  const initialMessages = Array.isArray(data.messages) ? data.messages : [];
  container.dataset.messageCount = String(initialMessages.length);
  const idPrefix = container.id ? container.id + "-" : "chat-memory-";

  container.append(element("h3", null, "Сообщения"));
  const messagesHost = element("div", "messages-host");
  messagesHost.tabIndex = -1;
  messagesHost.dataset.focusHost = "";
  messagesHost.setAttribute("role", "group");
  messagesHost.setAttribute("aria-label", "Сообщения чата");
  container.append(messagesHost);
  mountChatMessages(container, messagesHost, chatId, idPrefix, initialMessages, data.has_more);
  if (focusId && canRestore()) {
    if (focusId.startsWith(idPrefix + "forget-")) {
      focusById(messagesHost, "#" + focusId);
    } else {
      focusById(container, "#" + focusId);
    }
  }
  return true;
}

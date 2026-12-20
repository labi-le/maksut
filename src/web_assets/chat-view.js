"use strict";

import {
  chatMemoryPath,
  mountChatMessages,
  pauseMediaIn,
  stopChatPolling
} from "./chat-messages.js";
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
let chatCache = null;
let renderRequest = 0;

export { stopChatPolling };

function setProcessing(btn, active) {
  if (active) {
    btn.dataset.processing = "true";
    btn.setAttribute("aria-disabled", "true");
  } else {
    delete btn.dataset.processing;
    btn.removeAttribute("aria-disabled");
  }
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

function renderSummaryCard(container, chatId, idPrefix, initialSummary) {
  const card = element("section", "card");
  const heading = element("h3", null, "Сводка");
  const metaHost = element("div", "summary-meta");
  const editor = document.createElement("textarea");
  editor.className = "mono";
  editor.rows = 6;
  editor.setAttribute("aria-label", "Сводка");
  editor.value = initialSummary ? initialSummary.text : "";
  const actions = element("div", "actions");

  const renderMeta = (summary) => {
    metaHost.replaceChildren();
    if (summary) {
      metaHost.append(
        element(
          "p",
          "meta",
          "обновлена " +
            formatTime(summary.updated_at) +
            " · " +
            summary.chars +
            " " +
            pluralRu(summary.chars, ["символ", "символа", "символов"])
        )
      );
    } else {
      metaHost.append(
        element("p", "hint", "Сводки нет — она появится после сжатия переписки.")
      );
    }
  };

  const syncDeleteButton = (hasSummary) => {
    const existing = actions.querySelector("#" + idPrefix + "summary-delete");
    if (hasSummary && !existing) {
      const remove = button("Удалить сводку", "danger", async () => {
        if (remove.dataset.processing === "true") {
          return;
        }
        if (!window.confirm("Удалить сводку чата? Сообщения останутся.")) {
          return;
        }
        setProcessing(remove, true);
        try {
          await api("/api/chats/" + encodeURIComponent(chatId) + "/memory", {
            method: "DELETE"
          });
          editor.value = "";
          renderMeta(null);
          syncDeleteButton(false);
          setStatus("Сводка удалена", false);
          save.focus({ preventScroll: true });
        } catch (error) {
          reportError(error);
          setProcessing(remove, false);
        }
      });
      remove.id = idPrefix + "summary-delete";
      actions.append(remove);
    } else if (!hasSummary && existing) {
      existing.remove();
    }
  };

  const save = button("Сохранить сводку", "primary", async () => {
    if (save.dataset.processing === "true") {
      return;
    }
    setProcessing(save, true);
    try {
      const result = await send("/api/chats/" + encodeURIComponent(chatId) + "/memory", "PUT", {
        summary: editor.value
      });
      const saved = result && typeof result.summary === "string" ? result.summary : editor.value;
      editor.value = saved;
      const now = Math.floor(Date.now() / 1000);
      renderMeta({ updated_at: now, chars: saved.length });
      syncDeleteButton(saved.length > 0);
      setStatus("Сводка сохранена", false);
    } catch (error) {
      reportError(error);
    } finally {
      setProcessing(save, false);
    }
  });
  save.id = idPrefix + "summary-save";
  actions.append(save);

  renderMeta(initialSummary);
  syncDeleteButton(Boolean(initialSummary));
  card.append(heading, metaHost, editor, actions);
  return card;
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

  container.append(renderSummaryCard(container, chatId, idPrefix, data.summary));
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

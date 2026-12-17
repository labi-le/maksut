"use strict";

import {
  api,
  clearLoading,
  reportError,
  restoreFocus,
  send,
  setLoading,
  setStatus
} from "./common.js";
import {
  chatLabel,
  fillChatSelect,
  loadChatList,
  rememberChatId,
  renderChatMemory,
  selectedChatId
} from "./chat-view.js";

const searchEl = document.getElementById("chat-search");
const selectEl = document.getElementById("chat-select");
const defaultsEl = document.getElementById("chats-defaults");
const emptyEl = document.getElementById("chats-empty");
const panel = document.getElementById("chat-panel");
const titleEl = document.getElementById("chat-title");
const metaEl = document.getElementById("chat-meta");
const groupActions = document.getElementById("chat-group-actions");
const groupFields = document.getElementById("chat-group-fields");
const enabledEl = document.getElementById("chat-enabled");
const enabledSave = document.getElementById("chat-enabled-save");
const routerMode = document.getElementById("chat-router-mode");
const routerConfidence = document.getElementById("chat-router-confidence");
const routerSave = document.getElementById("chat-router-save");
const routerReset = document.getElementById("chat-router-reset");
const memoryView = document.getElementById("chat-memory-view");

let chats = [];

function filtered() {
  const query = searchEl.value.trim().toLowerCase();
  if (!query) {
    return chats;
  }
  return chats.filter(
    (row) => chatLabel(row).toLowerCase().includes(query) || String(row.chat_id).includes(query)
  );
}

function currentRow() {
  const id = Number(selectEl.value);
  return chats.find((row) => row.chat_id === id) || null;
}

function syncEmpty(rows) {
  emptyEl.hidden = rows.length > 0;
  if (rows.length) {
    return;
  }
  const query = searchEl.value.trim();
  emptyEl.textContent = chats.length
    ? "Ничего не найдено по запросу «" + query + "»."
    : "Чатов пока нет — напишите боту, и чат появится здесь.";
}

async function renderSelected() {
  const row = currentRow();
  panel.hidden = !row;
  if (!row) {
    return true;
  }
  titleEl.textContent = chatLabel(row);
  metaEl.textContent =
    "ID " + row.chat_id +
    (row.kind ? " · " + row.kind : "") +
    " · сообщений " + row.messages_active + "/" + row.messages_total +
    " · сводка " + row.summary_chars + " символов" +
    " · задач " + (row.scheduled_tasks || 0);
  groupActions.hidden = row.enabled === null;
  groupFields.hidden = row.enabled === null;
  if (row.enabled !== null) {
    enabledEl.checked = row.enabled;
  }
  routerMode.value = row.router_mode;
  routerConfidence.value = String(row.router_min_confidence);
  return renderChatMemory(memoryView, row.chat_id);
}

function renderSelect() {
  const rows = filtered();
  syncEmpty(rows);
  const stored = selectedChatId();
  const present = rows.some((row) => row.chat_id === stored);
  const selected = present ? stored : rows.length ? rows[0].chat_id : null;
  fillChatSelect(selectEl, rows, selected, chats.length);
  if (selected !== null) {
    rememberChatId(selected);
  }
  return renderSelected();
}

async function refresh(force) {
  const token = setLoading();
  try {
    const data = await loadChatList(force);
    chats = data.chats;
    defaultsEl.textContent =
      "Глобальный [router]: " + data.defaults.router_mode +
      ", порог " + data.defaults.router_min_confidence;
    const rendered = await renderSelect();
    clearLoading(token);
    return rendered;
  } catch (error) {
    reportError(error);
    return false;
  }
}

function chatPath(id) {
  return "/api/chats/" + encodeURIComponent(id);
}

export function initChats() {
  searchEl.addEventListener("input", async () => {
    // Rebuilding the options must not refetch the selected chat's memory on
    // every keystroke, so keep the current selection when it survives. When it
    // does not, the panel must be re-rendered: otherwise Save/Reset would read
    // the new select value while the form still shows the old chat.
    const current = Number(selectEl.value);
    const rows = filtered();
    syncEmpty(rows);
    const stillListed = rows.some((row) => row.chat_id === current);
    const selected = stillListed ? current : rows.length ? rows[0].chat_id : null;
    fillChatSelect(selectEl, rows, selected, chats.length);
    if (!stillListed) {
      if (selected !== null) {
        rememberChatId(selected);
      }
      await renderSelected();
    }
  });
  selectEl.addEventListener("change", async () => {
    const id = Number(selectEl.value);
    const refocus = document.activeElement === selectEl;
    selectEl.disabled = true;
    try {
      if (Number.isInteger(id) && id !== 0) {
        rememberChatId(id);
      }
      await renderSelected();
    } finally {
      selectEl.disabled = false;
      restoreFocus(selectEl, refocus);
    }
  });
  enabledSave.addEventListener("click", async () => {
    const row = currentRow();
    if (!row) {
      return;
    }
    enabledSave.disabled = true;
    try {
      await send(chatPath(row.chat_id), "PUT", { enabled: enabledEl.checked });
      if (await refresh(true)) {
        setStatus("Группа " + (enabledEl.checked ? "включена" : "выключена"), false);
      }
    } catch (error) {
      reportError(error);
    } finally {
      enabledSave.disabled = false;
    }
  });
  routerSave.addEventListener("click", async () => {
    const row = currentRow();
    if (!row) {
      return;
    }
    routerSave.disabled = true;
    try {
      await send(chatPath(row.chat_id), "PUT", {
        router_mode: routerMode.value,
        router_min_confidence: Number(routerConfidence.value)
      });
      if (await refresh(true)) {
        setStatus("Сохранено: " + chatLabel(row), false);
      }
    } catch (error) {
      reportError(error);
    } finally {
      routerSave.disabled = false;
    }
  });
  routerReset.addEventListener("click", async () => {
    const row = currentRow();
    if (!row) {
      return;
    }
    if (!window.confirm("Вернуть чат " + row.chat_id + " к глобальному [router]?")) {
      return;
    }
    routerReset.disabled = true;
    try {
      await api(chatPath(row.chat_id), { method: "DELETE" });
      if (await refresh(true)) {
        setStatus("Сброшено: " + chatLabel(row), false);
      }
    } catch (error) {
      reportError(error);
    } finally {
      routerReset.disabled = false;
    }
  });
  return () => refresh(true);
}

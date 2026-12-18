"use strict";

import {
  announce,
  api,
  clearLoading,
  pluralRu,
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
let selectBusy = false;

function setProcessing(button, active) {
  if (active) {
    button.dataset.processing = "true";
    button.setAttribute("aria-disabled", "true");
  } else {
    delete button.dataset.processing;
    button.removeAttribute("aria-disabled");
  }
}

function chatCountLabel(count) {
  return count + " " + pluralRu(count, ["чат", "чата", "чатов"]);
}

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
  const summaryChars = Number(row.summary_chars) || 0;
  const taskCount = Number(row.scheduled_tasks) || 0;
  metaEl.textContent =
    "ID " + row.chat_id +
    (row.kind ? " · " + row.kind : "") +
    " · сообщений " + row.messages_active + "/" + row.messages_total +
    " · сводка " + summaryChars + " " + pluralRu(summaryChars, ["символ", "символа", "символов"]) +
    " · " + taskCount + " " + pluralRu(taskCount, ["задача", "задачи", "задач"]);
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
    announce(rows.length ? "Найдено " + chatCountLabel(rows.length) : "Ничего не найдено");
  });
  selectEl.addEventListener("change", async () => {
    if (selectBusy) {
      return;
    }
    selectBusy = true;
    selectEl.dataset.processing = "true";
    selectEl.setAttribute("aria-disabled", "true");
    try {
      let handled = null;
      while (handled !== selectEl.value) {
        handled = selectEl.value;
        const id = Number(handled);
        const row = chats.find((item) => item.chat_id === id);
        if (Number.isInteger(id) && id !== 0) {
          rememberChatId(id);
        }
        const rendered = await renderSelected();
        if (row && rendered) {
          announce("Открыт чат: " + chatLabel(row));
        }
      }
    } finally {
      selectBusy = false;
      delete selectEl.dataset.processing;
      selectEl.removeAttribute("aria-disabled");
    }
  });
  enabledSave.addEventListener("click", async () => {
    if (enabledSave.dataset.processing === "true") {
      return;
    }
    const row = currentRow();
    if (!row) {
      return;
    }
    const wasFocused = document.activeElement === enabledSave;
    setProcessing(enabledSave, true);
    try {
      await send(chatPath(row.chat_id), "PUT", { enabled: enabledEl.checked });
      if (await refresh(true)) {
        setStatus("Группа " + (enabledEl.checked ? "включена" : "выключена"), false);
      }
    } catch (error) {
      reportError(error);
    } finally {
      setProcessing(enabledSave, false);
      restoreFocus(enabledSave, wasFocused);
    }
  });
  routerSave.addEventListener("click", async () => {
    if (routerSave.dataset.processing === "true") {
      return;
    }
    const row = currentRow();
    if (!row) {
      return;
    }
    const wasFocused = document.activeElement === routerSave;
    setProcessing(routerSave, true);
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
      setProcessing(routerSave, false);
      restoreFocus(routerSave, wasFocused);
    }
  });
  routerReset.addEventListener("click", async () => {
    if (routerReset.dataset.processing === "true") {
      return;
    }
    const row = currentRow();
    if (!row) {
      return;
    }
    if (!window.confirm("Вернуть чат " + row.chat_id + " к глобальному [router]?")) {
      return;
    }
    const wasFocused = document.activeElement === routerReset;
    setProcessing(routerReset, true);
    try {
      await api(chatPath(row.chat_id), { method: "DELETE" });
      if (await refresh(true)) {
        setStatus("Сброшено: " + chatLabel(row), false);
      }
    } catch (error) {
      reportError(error);
    } finally {
      setProcessing(routerReset, false);
      restoreFocus(routerReset, wasFocused);
    }
  });
  return () => refresh(true);
}

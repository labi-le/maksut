"use strict";

import {
  announce,
  api,
  button,
  clearLoading,
  element,
  field,
  focusById,
  formatTime,
  pluralRu,
  reportError,
  send,
  setLoading,
  setStatus
} from "./common.js";
import {
  fillChatSelect,
  loadChatList,
  rememberChatId,
  renderChatMemory,
  selectedChatId
} from "./chat-view.js";

const topicsEl = document.getElementById("topics");
const memoryEmpty = document.getElementById("memory-empty");
const globalScope = document.getElementById("global-scope");
const chatScope = document.getElementById("chat-scope");
const scopeGlobal = document.getElementById("scope-global");
const scopeChat = document.getElementById("scope-chat");
const memoryChat = document.getElementById("memory-chat");
const memoryChatView = document.getElementById("memory-chat-view");
const newTopic = document.getElementById("memory-new-topic");
const newFact = document.getElementById("memory-new-fact");
const newSource = document.getElementById("memory-new-source");
const newSave = document.getElementById("memory-new-save");
let chatBusy = false;

function setProcessing(button, active) {
  if (active) {
    button.dataset.processing = "true";
    button.setAttribute("aria-disabled", "true");
  } else {
    delete button.dataset.processing;
    button.removeAttribute("aria-disabled");
  }
}

function announceMessageCount() {
  const count = Number(memoryChatView.dataset.messageCount) || 0;
  announce(count ? "Сообщений: " + count : "Сообщений нет");
}

function memoryRow(row, reload) {
  const item = element("li", "memory-row");
  const meta = element("p", "meta");
  if (row.source_url) {
    const link = document.createElement("a");
    link.href = row.source_url;
    link.target = "_blank";
    link.rel = "noopener noreferrer";
    link.textContent = "источник";
    meta.append(link, document.createTextNode(" · "));
  }
  meta.append(document.createTextNode(formatTime(row.updated_at)));
  if (!row.source_url) {
    meta.append(element("span", "badge owner", "владелец"));
  }
  item.append(meta);

  const topicInput = document.createElement("input");
  topicInput.type = "text";
  topicInput.value = row.topic;
  topicInput.maxLength = row.topic_max_chars;
  item.append(field("Тема", topicInput));

  const editor = document.createElement("textarea");
  editor.rows = 3;
  editor.value = row.fact;
  editor.maxLength = row.fact_max_chars;
  item.append(field("Факт", editor));

  const sourceInput = document.createElement("input");
  sourceInput.type = "text";
  sourceInput.value = row.source_url;
  sourceInput.disabled = !row.source_url;
  if (!row.source_url) {
    sourceInput.placeholder = "У директивы владельца нет ссылки-источника";
  }
  item.append(field("Источник", sourceInput));

  let syncSaveState = () => {};
  const actions = element("div", "actions");
  const save = button("Сохранить", "primary", async () => {
    if (save.dataset.processing === "true" || save.disabled) {
      return;
    }
    setProcessing(save, true);
    const payload = {
      fact: editor.value,
      source_url: row.source_url ? sourceInput.value.trim() : ""
    };
    const renamed = topicInput.value.trim();
    if (renamed && renamed !== row.topic) {
      payload.new_topic = renamed;
    }
    try {
      await send("/api/memory/" + encodeURIComponent(row.topic), "PUT", payload);
      const reloaded = await reload();
      if (reloaded) {
        setStatus("Сохранено: " + (payload.new_topic || row.topic), false);
      }
    } catch (error) {
      reportError(error);
    } finally {
      setProcessing(save, false);
      syncSaveState();
    }
  });
  save.id = "memory-save-" + encodeURIComponent(row.topic);
  save.setAttribute("aria-label", "Сохранить запись «" + row.topic + "»");
  const remove = button("Удалить", "danger", async () => {
    if (remove.dataset.processing === "true") {
      return;
    }
    if (!window.confirm("Удалить запись «" + row.topic + "»?")) {
      return;
    }
    setProcessing(remove, true);
    try {
      await api("/api/memory/" + encodeURIComponent(row.topic), { method: "DELETE" });
      const reloaded = await reload();
      if (reloaded) {
        setStatus("Удалено: " + row.topic, false);
      }
    } catch (error) {
      reportError(error);
    } finally {
      setProcessing(remove, false);
    }
  });
  remove.id = "memory-delete-" + encodeURIComponent(row.topic);
  remove.setAttribute("aria-label", "Удалить запись «" + row.topic + "»");
  actions.append(save, remove);
  item.append(actions);
  syncSaveState = () => {
    if (save.dataset.processing === "true") {
      return;
    }
    save.disabled =
      topicInput.value.trim() === row.topic &&
      editor.value === row.fact &&
      (!row.source_url || sourceInput.value.trim() === row.source_url);
  };
  topicInput.addEventListener("input", syncSaveState);
  editor.addEventListener("input", syncSaveState);
  sourceInput.addEventListener("input", syncSaveState);
  syncSaveState();
  return item;
}

async function loadGlobal() {
  const token = setLoading();
  try {
    const rows = await api("/api/memory", { method: "GET" });
    const active = document.activeElement;
    const focusId =
      active instanceof HTMLElement && active.id && topicsEl.contains(active) ? active.id : null;
    topicsEl.replaceChildren();
    for (const row of rows) {
      topicsEl.append(memoryRow(row, loadGlobal));
    }
    memoryEmpty.hidden = rows.length > 0;
    clearLoading(token);
    if (focusId) {
      focusById(topicsEl, "#" + focusId);
    }
    announce(
      rows.length
        ? rows.length + " " + pluralRu(rows.length, ["запись", "записи", "записей"])
        : "Записей нет"
    );
    return true;
  } catch (error) {
    reportError(error);
    return false;
  }
}

async function loadChatScope() {
  const token = setLoading();
  try {
    const data = await loadChatList(true);
    const stored = selectedChatId();
    const present = data.chats.some((row) => row.chat_id === stored);
    const active = present ? stored : data.chats.length ? data.chats[0].chat_id : null;
    fillChatSelect(memoryChat, data.chats, active, data.chats.length);
    if (active !== null) {
      rememberChatId(active);
    }
    const rendered = await renderChatMemory(memoryChatView, active);
    if (rendered && active !== null) {
      announceMessageCount();
    }
    return rendered;
  } catch (error) {
    reportError(error);
    return false;
  } finally {
    clearLoading(token);
  }
}

function showScope(chat) {
  scopeGlobal.setAttribute("aria-pressed", chat ? "false" : "true");
  scopeChat.setAttribute("aria-pressed", chat ? "true" : "false");
  globalScope.hidden = chat;
  chatScope.hidden = !chat;
  if (chat) {
    loadChatScope();
  } else {
    loadGlobal();
  }
}

async function createRow() {
  if (newSave.dataset.processing === "true") {
    return;
  }
  const topic = newTopic.value.trim();
  const fact = newFact.value.trim();
  if (!topic || !fact) {
    if (!topic) {
      newTopic.setAttribute("aria-invalid", "true");
    }
    if (!fact) {
      newFact.setAttribute("aria-invalid", "true");
    }
    reportError(new Error("Укажите тему и факт."));
    (!topic ? newTopic : newFact).focus();
    return;
  }
  newTopic.removeAttribute("aria-invalid");
  newFact.removeAttribute("aria-invalid");
  setProcessing(newSave, true);
  try {
    await send("/api/memory", "POST", {
      topic: topic,
      fact: fact,
      source_url: newSource.value.trim()
    });
    newTopic.value = "";
    newFact.value = "";
    newSource.value = "";
    if (await loadGlobal()) {
      setStatus("Создано: " + topic, false);
    }
  } catch (error) {
    reportError(error);
  } finally {
    setProcessing(newSave, false);
  }
}

function refresh() {
  return chatScope.hidden ? loadGlobal() : loadChatScope();
}

export function initMemory() {
  scopeGlobal.addEventListener("click", () => showScope(false));
  scopeChat.addEventListener("click", () => showScope(true));
  memoryChat.addEventListener("change", async () => {
    if (chatBusy) {
      return;
    }
    chatBusy = true;
    memoryChat.dataset.processing = "true";
    memoryChat.setAttribute("aria-disabled", "true");
    try {
      let handled = null;
      while (handled !== memoryChat.value) {
        handled = memoryChat.value;
        const id = Number(handled);
        let rendered = false;
        if (Number.isInteger(id) && id !== 0) {
          rememberChatId(id);
          rendered = await renderChatMemory(memoryChatView, id);
        } else {
          rendered = await renderChatMemory(memoryChatView, null);
        }
        if (rendered) {
          announceMessageCount();
        }
      }
    } finally {
      chatBusy = false;
      delete memoryChat.dataset.processing;
      memoryChat.removeAttribute("aria-disabled");
    }
  });
  newTopic.addEventListener("input", () => newTopic.removeAttribute("aria-invalid"));
  newFact.addEventListener("input", () => newFact.removeAttribute("aria-invalid"));
  newSave.addEventListener("click", createRow);
  return refresh;
}

"use strict";

import {
  api,
  button,
  clearLoading,
  element,
  field,
  formatTime,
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

function memoryRow(row, reload) {
  const item = element("li", "topic");
  const heading = element("h2", null, row.topic);
  if (!row.source_url) {
    heading.append(element("span", "badge owner", "owner"));
  }
  item.append(heading);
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
  item.append(meta);

  const topicInput = document.createElement("input");
  topicInput.type = "text";
  topicInput.value = row.topic;
  topicInput.maxLength = row.topic_max_chars;
  item.append(field("Topic", topicInput));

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
    sourceInput.placeholder = "у директивы владельца source_url нет";
  }
  item.append(field("Source URL", sourceInput));

  const actions = element("div", "actions");
  const save = button("Сохранить запись", "secondary", async () => {
    save.disabled = true;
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
      } else {
        save.disabled = false;
      }
    } catch (error) {
      save.disabled = false;
      reportError(error);
    }
  });
  const remove = button("Удалить", "secondary", async () => {
    if (!window.confirm("Удалить запись «" + row.topic + "»?")) {
      return;
    }
    remove.disabled = true;
    try {
      await api("/api/memory/" + encodeURIComponent(row.topic), { method: "DELETE" });
      const reloaded = await reload();
      if (reloaded) {
        setStatus("Удалено: " + row.topic, false);
      } else {
        remove.disabled = false;
      }
    } catch (error) {
      remove.disabled = false;
      reportError(error);
    }
  });
  actions.append(save, remove);
  item.append(actions);
  return item;
}

async function loadGlobal() {
  const token = setLoading();
  try {
    const rows = await api("/api/memory", { method: "GET" });
    topicsEl.replaceChildren();
    for (const row of rows) {
      topicsEl.append(memoryRow(row, loadGlobal));
    }
    memoryEmpty.hidden = rows.length > 0;
    clearLoading(token);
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
    fillChatSelect(memoryChat, data.chats, active);
    if (active !== null) {
      rememberChatId(active);
    }
    await renderChatMemory(memoryChatView, active);
    return true;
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
  const topic = newTopic.value.trim();
  const fact = newFact.value.trim();
  if (!topic || !fact) {
    setStatus("Нужны topic и факт", true);
    return;
  }
  newSave.disabled = true;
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
    newSave.disabled = false;
  }
}

function refresh() {
  return chatScope.hidden ? loadGlobal() : loadChatScope();
}

export function initMemory() {
  scopeGlobal.addEventListener("click", () => showScope(false));
  scopeChat.addEventListener("click", () => showScope(true));
  memoryChat.addEventListener("change", async () => {
    const id = Number(memoryChat.value);
    const refocus = document.activeElement === memoryChat;
    memoryChat.disabled = true;
    try {
      if (Number.isInteger(id) && id !== 0) {
        rememberChatId(id);
        await renderChatMemory(memoryChatView, id);
      } else {
        await renderChatMemory(memoryChatView, null);
      }
    } finally {
      memoryChat.disabled = false;
      if (refocus) {
        memoryChat.focus();
      }
    }
  });
  newSave.addEventListener("click", createRow);
  return refresh;
}

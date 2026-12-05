"use strict";

import { api, button, element, formatTime, reportError, send, setStatus } from "./common.js";

const CHAT_STORAGE_KEY = "maksut.chat";
let chatCache = null;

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

export function fillChatSelect(select, rows, selected) {
  select.replaceChildren();
  const placeholder = document.createElement("option");
  placeholder.value = "";
  placeholder.textContent = rows.length ? "выберите чат" : "чатов нет";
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

function appendMedia(item, media, chatId, messageId) {
  const url = "/api/chats/" + encodeURIComponent(chatId) + "/media/" + messageId;
  if (!media.available) {
    item.append(element("p", "hint", "медиа не сохранено"));
  } else if (media.kind === "photo" || media.kind === "sticker") {
    const image = document.createElement("img");
    image.className = "chat-media";
    image.loading = "lazy";
    image.alt = "медиа";
    image.src = url;
    item.append(image);
  } else {
    const link = element("a", "chat-media-link", "скачать " + media.kind);
    link.href = url;
    link.target = "_blank";
    link.rel = "noopener noreferrer";
    item.append(link);
  }
  item.append(
    element(
      "p",
      "chat-media-desc",
      media.description ? media.description : "описание отсутствует"
    )
  );
}

function messageRow(message, chatId, rerender) {
  const item = element("li", "message");
  const head = element("p", "meta");
  head.append(
    document.createTextNode(message.author_name + " · " + formatTime(message.created_at) + " · ")
  );
  if (message.flags & 1) head.append(badge("injection", "bad"));
  if (message.flags & 2) head.append(badge("secret", "bad"));
  if (message.flags & 4 && !message.media) head.append(badge("junk", "warn"));
  if (message.flags & 8) head.append(badge("ignored", "warn"));
  if (message.flags & 16) head.append(badge("forgotten", "bad"));
  if (message.compacted) head.append(badge("compacted", "muted"));
  item.append(head);
  if (message.text !== "[вложение]") item.append(element("p", "body", message.text));
  if (message.media) {
    appendMedia(item, message.media, chatId, message.id);
  }
  if (!message.compacted) {
    const actions = element("div", "actions");
    const forget = button("Забыть", "secondary", async () => {
      if (!window.confirm("Скрыть это сообщение из памяти чата? Транскрипт останется.")) {
        return;
      }
      forget.disabled = true;
      try {
        await send("/api/chats/" + encodeURIComponent(chatId) + "/forget", "POST", {
          id: message.id
        });
        setStatus("Сообщение скрыто из памяти", false);
        await rerender();
      } catch (error) {
        forget.disabled = false;
        reportError(error);
      }
    });
    actions.append(forget);
    item.append(actions);
  }
  return item;
}

export async function renderChatMemory(container, chatId) {
  container.replaceChildren();
  if (!chatId) {
    container.append(element("p", "hint", "Выберите чат."));
    return;
  }
  let data;
  try {
    data = await api("/api/chats/" + encodeURIComponent(chatId) + "/memory");
  } catch (error) {
    reportError(error);
    return;
  }
  const rerender = () => renderChatMemory(container, chatId);

  const summaryCard = element("section", "card");
  summaryCard.append(element("h3", null, "Сводка"));
  if (data.summary) {
    summaryCard.append(
      element(
        "p",
        "meta",
        "обновлена " + formatTime(data.summary.updated_at) + " · " + data.summary.chars + " символов"
      )
    );
  } else {
    summaryCard.append(element("p", "hint", "Сводки нет."));
  }
  const editor = document.createElement("textarea");
  editor.rows = 6;
  editor.value = data.summary ? data.summary.text : "";
  summaryCard.append(editor);

  const actions = element("div", "actions");
  const save = button("Сохранить сводку", "", async () => {
    save.disabled = true;
    try {
      await send("/api/chats/" + encodeURIComponent(chatId) + "/memory", "PUT", {
        summary: editor.value
      });
      setStatus("Сводка сохранена", false);
      await rerender();
    } catch (error) {
      save.disabled = false;
      reportError(error);
    }
  });
  actions.append(save);
  if (data.summary) {
    const remove = button("Удалить сводку", "secondary", async () => {
      if (!window.confirm("Удалить сводку чата? Сообщения останутся.")) {
        return;
      }
      remove.disabled = true;
      try {
        await api("/api/chats/" + encodeURIComponent(chatId) + "/memory", { method: "DELETE" });
        setStatus("Сводка удалена", false);
        await rerender();
      } catch (error) {
        remove.disabled = false;
        reportError(error);
      }
    });
    actions.append(remove);
  }
  summaryCard.append(actions);
  container.append(summaryCard);

  container.append(element("h3", null, "Последние сообщения"));
  if (!data.messages.length) {
    container.append(element("p", "hint", "Сообщений нет."));
    return;
  }
  const list = element("ul", "messages");
  for (const message of data.messages) {
    list.append(messageRow(message, chatId, rerender));
  }
  container.append(list);
}

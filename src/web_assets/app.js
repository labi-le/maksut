"use strict";

import { initData, setStatus, telegramUser } from "./common.js";
import { initChats } from "./chats.js";
import { initConfig } from "./config.js";
import { initMemory } from "./memory.js";

const whoEl = document.getElementById("who");
if (telegramUser && telegramUser.first_name) {
  whoEl.textContent = telegramUser.username
    ? "владелец @" + telegramUser.username
    : "владелец " + telegramUser.first_name;
}

const tabs = [
  ["memory", document.getElementById("tab-memory"), document.getElementById("panel-memory")],
  ["config", document.getElementById("tab-config"), document.getElementById("panel-config")],
  ["chats", document.getElementById("tab-chats"), document.getElementById("panel-chats")]
];

const loaders = {
  memory: initMemory(),
  config: initConfig(),
  chats: initChats()
};

function selectTab(name) {
  for (const [key, tab, panel] of tabs) {
    tab.setAttribute("aria-selected", key === name ? "true" : "false");
    panel.hidden = key !== name;
  }
  loaders[name]();
}

for (const [name, tab] of tabs) {
  tab.addEventListener("click", () => selectTab(name));
}

if (!initData) {
  setStatus("Откройте эту страницу через Telegram: без initData доступа нет.", true);
  for (const [, tab] of tabs) {
    tab.disabled = true;
  }
} else {
  selectTab("memory");
}

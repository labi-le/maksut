"use strict";

import {
  api,
  clearLoading,
  send,
  setLoading,
  setStatus,
  setUnauthorizedHandler
} from "./common.js";
import { initChats } from "./chats.js";
import { stopChatPolling } from "./chat-view.js";
import { initConfig } from "./config.js";
import { initMemory } from "./memory.js";
import { initTasks, stopTaskPolling } from "./tasks.js";

const statusEl = document.getElementById("status");
const logoutEl = document.getElementById("logout");
const tabsEl = document.getElementById("tabs");
const authEl = document.getElementById("auth");
const authTitle = document.getElementById("auth-title");
const authStatus = document.getElementById("auth-status");
const setupForm = document.getElementById("auth-setup");
const loginForm = document.getElementById("auth-login");
const setupPassword = document.getElementById("setup-password");
const setupRepeat = document.getElementById("setup-repeat");
const loginPassword = document.getElementById("login-password");
const accessForm = document.getElementById("access-form");
const accessCurrent = document.getElementById("access-current");
const accessNew = document.getElementById("access-new");
const accessRepeat = document.getElementById("access-repeat");
const accessSave = document.getElementById("access-save");

const tabs = [
  ["memory", document.getElementById("tab-memory"), document.getElementById("panel-memory")],
  ["config", document.getElementById("tab-config"), document.getElementById("panel-config")],
  ["chats", document.getElementById("tab-chats"), document.getElementById("panel-chats")],
  ["tasks", document.getElementById("tab-tasks"), document.getElementById("panel-tasks")],
  ["access", document.getElementById("tab-access"), document.getElementById("panel-access")]
];

const loaders = {
  memory: initMemory(),
  config: initConfig(),
  chats: initChats(),
  tasks: initTasks()
};

let currentTab = null;
let appVisible = false;

function tabFromHash() {
  const name = window.location.hash.slice(1);
  return tabs.some(([key]) => key === name) ? name : null;
}

function setTabHash(name, replace) {
  const hash = "#" + name;
  if (window.location.hash === hash) {
    return;
  }
  const url = window.location.pathname + window.location.search + hash;
  if (replace) {
    window.history.replaceState(null, "", url);
  } else {
    window.history.pushState(null, "", url);
  }
}

function setAuthMessage(text) {
  authStatus.textContent = text || "";
}

function showAuth(state) {
  appVisible = false;
  const setup = state === "setup";
  authEl.hidden = false;
  tabsEl.hidden = true;
  statusEl.hidden = true;
  logoutEl.hidden = true;
  authTitle.textContent = setup ? "Первый запуск" : "Вход";
  setupForm.hidden = !setup;
  loginForm.hidden = setup;
  setupPassword.value = "";
  setupRepeat.value = "";
  loginPassword.value = "";
  setAuthMessage("");
  setStatus("");
  for (const [, tab, panel] of tabs) {
    tab.disabled = true;
    panel.hidden = true;
  }
  if (setup) {
    setupPassword.focus();
  } else {
    loginPassword.focus();
  }
}

function showApp() {
  appVisible = true;
  authEl.hidden = true;
  tabsEl.hidden = false;
  statusEl.hidden = false;
  logoutEl.hidden = false;
  setAuthMessage("");
  setStatus("");
  for (const [, tab] of tabs) {
    tab.disabled = false;
  }
  const requested = tabFromHash() || "memory";
  setTabHash(requested, true);
  selectTab(requested, { focusPanel: true });
}

async function selectTab(name, options = {}) {
  const focusTab = Boolean(options.focusTab);
  const focusPanel = Boolean(options.focusPanel);
  const active = tabs.find(([key]) => key === name);
  if (!active) {
    return;
  }
  const [, tab, panel] = active;
  currentTab = name;
  stopChatPolling();
  stopTaskPolling();
  for (const [key, candidate, candidatePanel] of tabs) {
    const selected = key === name;
    candidate.setAttribute("aria-selected", selected ? "true" : "false");
    candidate.tabIndex = selected ? 0 : -1;
    candidatePanel.hidden = !selected;
  }
  const loader = loaders[name];
  if (!loader) {
    if (focusPanel) {
      panel.focus();
    } else if (focusTab) {
      tab.focus();
    }
    return;
  }
  tab.disabled = true;
  const token = setLoading();
  try {
    await loader();
  } finally {
    clearLoading(token);
    tab.disabled = false;
    // A tab switched away from while its loader runs must not pull focus
    // back from the newly selected tab.
    if (tab.getAttribute("aria-selected") === "true") {
      if (focusPanel) {
        panel.focus();
      } else if (focusTab) {
        tab.focus();
      }
    }
  }
}

function syncTabFromLocation() {
  if (!appVisible) {
    return;
  }
  const name = tabFromHash();
  if (name && name !== currentTab) {
    selectTab(name, { focusPanel: true });
  }
}

window.addEventListener("hashchange", syncTabFromLocation);
window.addEventListener("popstate", syncTabFromLocation);

setUnauthorizedHandler(() => showAuth("login"));

for (const [name, tab] of tabs) {
  tab.addEventListener("click", () => {
    setTabHash(name, false);
    selectTab(name, { focusPanel: true });
  });
}

tabsEl.addEventListener("keydown", (event) => {
  if (event.altKey || event.ctrlKey || event.metaKey) {
    return;
  }
  const index = tabs.findIndex(([, tab]) => tab === document.activeElement);
  if (index < 0) {
    return;
  }
  let next = -1;
  if (event.key === "ArrowRight") {
    next = (index + 1) % tabs.length;
  } else if (event.key === "ArrowLeft") {
    next = (index - 1 + tabs.length) % tabs.length;
  } else if (event.key === "Home") {
    next = 0;
  } else if (event.key === "End") {
    next = tabs.length - 1;
  } else {
    return;
  }
  event.preventDefault();
  if (next === index) {
    tabs[index][1].focus();
    return;
  }
  const [name] = tabs[next];
  setTabHash(name, false);
  selectTab(name, { focusTab: true });
});

setupForm.addEventListener("submit", async (event) => {
  event.preventDefault();
  const password = setupPassword.value;
  const repeat = setupRepeat.value;
  if (password.length < 10) {
    setAuthMessage("Пароль должен быть не короче 10 символов.");
    return;
  }
  if (password !== repeat) {
    setAuthMessage("Пароли не совпадают.");
    return;
  }
  setAuthMessage("");
  try {
    await send("/api/auth/setup", "POST", { password: password });
    showApp();
  } catch (error) {
    if (error.status === 409) {
      showAuth("login");
      setAuthMessage("Пароль уже задан. Войдите.");
    } else if (error.status === 422) {
      setAuthMessage(error.message || "Пароль не подходит.");
    } else {
      setAuthMessage(error.message || "Не удалось задать пароль.");
    }
  }
});

loginForm.addEventListener("submit", async (event) => {
  event.preventDefault();
  const password = loginPassword.value;
  if (!password) {
    setAuthMessage("Введите пароль.");
    return;
  }
  setAuthMessage("");
  try {
    await send("/api/auth/login", "POST", { password: password });
    showApp();
  } catch (error) {
    if (error.status === 401) {
      setAuthMessage("Неверный пароль.");
    } else if (error.status === 429) {
      setAuthMessage("Слишком много попыток. Попробуйте позже.");
    } else {
      setAuthMessage(error.message || "Не удалось войти.");
    }
  }
});

logoutEl.addEventListener("click", async () => {
  logoutEl.disabled = true;
  try {
    await send("/api/auth/logout", "POST");
  } catch (error) {
    // The session may already be gone; either way show the login screen.
  } finally {
    logoutEl.disabled = false;
    showAuth("login");
  }
});

accessForm.addEventListener("submit", async (event) => {
  event.preventDefault();
  const current = accessCurrent.value;
  const next = accessNew.value;
  const repeat = accessRepeat.value;
  if (!current) {
    setStatus("Введите текущий пароль.", true);
    return;
  }
  if (next.length < 10) {
    setStatus("Новый пароль должен быть не короче 10 символов.", true);
    return;
  }
  if (next !== repeat) {
    setStatus("Новые пароли не совпадают.", true);
    return;
  }
  accessSave.disabled = true;
  setStatus("");
  try {
    await send("/api/auth/password", "POST", { current: current, new: next });
    accessCurrent.value = "";
    accessNew.value = "";
    accessRepeat.value = "";
    setStatus("Пароль изменён.", false);
  } catch (error) {
    if (error.status === 401) {
      setStatus("Неверный текущий пароль.", true);
    } else {
      setStatus(error.message || "Не удалось сменить пароль.", true);
    }
  } finally {
    accessSave.disabled = false;
  }
});

async function boot() {
  try {
    const info = await api("/api/auth", { method: "GET" });
    if (info && info.state === "ok") {
      showApp();
    } else {
      showAuth(info && info.state === "setup" ? "setup" : "login");
    }
  } catch (error) {
    showAuth("login");
    setAuthMessage("Не удалось проверить сессию. Войдите.");
  }
}

boot();

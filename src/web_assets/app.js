"use strict";

import { api, clearLoading, send, setLoading, setStatus, setUnauthorizedHandler } from "./common.js";
import { initChats } from "./chats.js";
import { stopChatPolling } from "./chat-view.js";
import { initConfig } from "./config.js";
import { initMemory } from "./memory.js";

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
const accessStatus = document.getElementById("access-status");

const tabs = [
  ["memory", document.getElementById("tab-memory"), document.getElementById("panel-memory")],
  ["config", document.getElementById("tab-config"), document.getElementById("panel-config")],
  ["chats", document.getElementById("tab-chats"), document.getElementById("panel-chats")],
  ["access", document.getElementById("tab-access"), document.getElementById("panel-access")]
];

const loaders = {
  memory: initMemory(),
  config: initConfig(),
  chats: initChats()
};

function setAuthMessage(text) {
  authStatus.textContent = text || "";
}

function showAuth(state) {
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
  authEl.hidden = true;
  tabsEl.hidden = false;
  statusEl.hidden = false;
  logoutEl.hidden = false;
  setAuthMessage("");
  setStatus("");
  for (const [, tab] of tabs) {
    tab.disabled = false;
  }
  selectTab("memory");
}

async function selectTab(name) {
  stopChatPolling();
  for (const [key, tab, panel] of tabs) {
    tab.setAttribute("aria-selected", key === name ? "true" : "false");
    panel.hidden = key !== name;
  }
  const loader = loaders[name];
  const active = tabs.find(([key]) => key === name);
  const tab = active ? active[1] : null;
  if (!loader) {
    return;
  }
  const refocus = tab !== null && document.activeElement === tab;
  if (tab) {
    tab.disabled = true;
  }
  setLoading();
  try {
    await loader();
  } finally {
    clearLoading();
    if (tab) {
      tab.disabled = false;
      if (refocus) {
        tab.focus();
      }
    }
  }
}

setUnauthorizedHandler(() => showAuth("login"));

for (const [name, tab] of tabs) {
  tab.addEventListener("click", () => selectTab(name));
}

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

function setAccessMessage(text, isError) {
  accessStatus.textContent = text || "";
  accessStatus.classList.toggle("error", Boolean(isError));
}

accessForm.addEventListener("submit", async (event) => {
  event.preventDefault();
  const current = accessCurrent.value;
  const next = accessNew.value;
  const repeat = accessRepeat.value;
  if (!current) {
    setAccessMessage("Введите текущий пароль.", true);
    return;
  }
  if (next.length < 10) {
    setAccessMessage("Новый пароль должен быть не короче 10 символов.", true);
    return;
  }
  if (next !== repeat) {
    setAccessMessage("Новые пароли не совпадают.", true);
    return;
  }
  accessSave.disabled = true;
  setAccessMessage("");
  try {
    await send("/api/auth/password", "POST", { current: current, new: next });
    accessCurrent.value = "";
    accessNew.value = "";
    accessRepeat.value = "";
    setAccessMessage("Пароль изменён.", false);
  } catch (error) {
    if (error.status === 401) {
      setAccessMessage("Неверный текущий пароль.", true);
    } else {
      setAccessMessage(error.message || "Не удалось сменить пароль.", true);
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

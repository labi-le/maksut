"use strict";

import {
  api,
  clearLoading,
  formatUsd,
  pluralRu,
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
const spendEl = document.getElementById("sidebar-spend");
const spendDayEl = document.getElementById("spend-day");
const spendWeekEl = document.getElementById("spend-week");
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
let spendTimer = null;
let spendRequest = 0;
let spendInFlight = false;
const desktopTabsQuery =
  typeof window.matchMedia === "function" ? window.matchMedia("(min-width: 900px)") : null;

function stopSpendPolling() {
  if (spendTimer !== null) {
    window.clearInterval(spendTimer);
    spendTimer = null;
  }
}

function formatSpendTitle(prefix, count) {
  const total = Math.max(0, Math.trunc(Number(count) || 0));
  return prefix + ": " + total + " " + pluralRu(total, ["запрос", "запроса", "запросов"]);
}

async function refreshSpend() {
  if (!appVisible || document.hidden || spendInFlight) {
    return;
  }
  spendInFlight = true;
  const reqId = ++spendRequest;
  try {
    const data = await api("/api/usage/summary", { method: "GET" });
    if (!appVisible || reqId !== spendRequest || !data) {
      return;
    }
    spendDayEl.textContent = formatUsd(data.day_usd);
    spendWeekEl.textContent = formatUsd(data.week_usd);
    spendDayEl.parentElement.title = formatSpendTitle("За сегодня по всем чатам", data.day_requests);
    spendWeekEl.parentElement.title = formatSpendTitle("За 7 дней по всем чатам", data.week_requests);
  } catch (error) {
    if (appVisible && reqId === spendRequest && error.status !== 401) {
      spendDayEl.textContent = "—";
      spendWeekEl.textContent = "—";
    }
  } finally {
    spendInFlight = false;
  }
}

function startSpendPolling() {
  stopSpendPolling();
  refreshSpend();
  spendTimer = window.setInterval(refreshSpend, 60000);
}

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

function markInvalid(control, message) {
  control.setAttribute("aria-invalid", "true");
  setAuthMessage(message);
  control.focus();
}

function clearInvalid(controls) {
  for (const control of controls) {
    control.removeAttribute("aria-invalid");
  }
}

function syncTabOrientation() {
  const vertical = desktopTabsQuery ? desktopTabsQuery.matches : false;
  tabsEl.setAttribute("aria-orientation", vertical ? "vertical" : "horizontal");
}

function showAuth(state) {
  const setup = state === "setup";
  const alreadyShowingSame = !appVisible && !authEl.hidden && setupForm.hidden === !setup;
  appVisible = false;
  document.body.dataset.auth = "true";
  authEl.hidden = false;
  stopSpendPolling();
  stopChatPolling();
  stopTaskPolling();
  tabsEl.hidden = true;
  statusEl.hidden = true;
  spendEl.hidden = true;
  logoutEl.hidden = true;
  setStatus("");
  if (alreadyShowingSame) {
    return;
  }
  authTitle.textContent = setup ? "Первый запуск" : "Вход";
  setupForm.hidden = !setup;
  loginForm.hidden = setup;
  setupPassword.value = "";
  setupRepeat.value = "";
  loginPassword.value = "";
  clearInvalid([setupPassword, setupRepeat, loginPassword]);
  setAuthMessage("");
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
  delete document.body.dataset.auth;
  authEl.hidden = true;
  tabsEl.hidden = false;
  statusEl.hidden = false;
  spendEl.hidden = false;
  logoutEl.hidden = false;
  startSpendPolling();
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
  // Focus before awaiting the loader so keyboard navigation tracks the newly
  // selected tab immediately, and loader completion never steals focus the
  // user moved into the panel while it loaded.
  if (focusPanel) {
    panel.focus({ preventScroll: true });
  } else if (focusTab) {
    tab.focus();
  }
  const loader = loaders[name];
  if (!loader) {
    return;
  }
  const token = setLoading();
  try {
    await loader();
  } finally {
    clearLoading(token);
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
  const vertical = desktopTabsQuery ? desktopTabsQuery.matches : false;
  let next = -1;
  if (event.key === "ArrowRight" || (vertical && event.key === "ArrowDown")) {
    next = (index + 1) % tabs.length;
  } else if (event.key === "ArrowLeft" || (vertical && event.key === "ArrowUp")) {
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
  if (setupForm.dataset.processing === "true") {
    return;
  }
  const password = setupPassword.value;
  const repeat = setupRepeat.value;
  if (password.length < 10) {
    markInvalid(setupPassword, "Пароль должен быть не короче 10 символов.");
    return;
  }
  if (password !== repeat) {
    markInvalid(setupRepeat, "Пароли не совпадают.");
    return;
  }
  setupForm.dataset.processing = "true";
  const submitBtn = setupForm.querySelector("button[type='submit']");
  if (submitBtn) {
    submitBtn.disabled = true;
  }
  setAuthMessage("");
  try {
    await send("/api/auth/setup", "POST", { password: password });
    clearInvalid([setupPassword, setupRepeat]);
    showApp();
  } catch (error) {
    if (error.status === 409) {
      showAuth("login");
      setAuthMessage("Пароль уже задан. Войдите.");
    } else if (error.status === 422) {
      markInvalid(setupPassword, error.message || "Пароль не подходит.");
    } else if (error.status === 400) {
      markInvalid(setupPassword, error.message || "Пароль не подходит.");
    } else {
      setAuthMessage(error.message || "Не удалось задать пароль.");
    }
  } finally {
    delete setupForm.dataset.processing;
    if (submitBtn) {
      submitBtn.disabled = false;
    }
  }
});

loginForm.addEventListener("submit", async (event) => {
  event.preventDefault();
  if (loginForm.dataset.processing === "true") {
    return;
  }
  const password = loginPassword.value;
  if (!password) {
    markInvalid(loginPassword, "Введите пароль.");
    return;
  }
  loginForm.dataset.processing = "true";
  const submitBtn = loginForm.querySelector("button[type='submit']");
  if (submitBtn) {
    submitBtn.disabled = true;
  }
  setAuthMessage("");
  try {
    await send("/api/auth/login", "POST", { password: password });
    clearInvalid([loginPassword]);
    showApp();
  } catch (error) {
    if (error.status === 401) {
      markInvalid(loginPassword, "Неверный пароль.");
    } else if (error.status === 429) {
      setAuthMessage("Слишком много попыток. Попробуйте позже.");
    } else {
      setAuthMessage(error.message || "Не удалось войти.");
    }
  } finally {
    delete loginForm.dataset.processing;
    if (submitBtn) {
      submitBtn.disabled = false;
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
  if (accessSave.dataset.processing === "true") {
    return;
  }
  const current = accessCurrent.value;
  const next = accessNew.value;
  const repeat = accessRepeat.value;
  if (!current) {
    accessCurrent.setAttribute("aria-invalid", "true");
    setStatus("Введите текущий пароль.", true);
    accessCurrent.focus();
    return;
  }
  if (next.length < 10) {
    accessNew.setAttribute("aria-invalid", "true");
    setStatus("Новый пароль должен быть не короче 10 символов.", true);
    accessNew.focus();
    return;
  }
  if (next !== repeat) {
    accessRepeat.setAttribute("aria-invalid", "true");
    setStatus("Новые пароли не совпадают.", true);
    accessRepeat.focus();
    return;
  }
  accessSave.dataset.processing = "true";
  accessSave.setAttribute("aria-disabled", "true");
  setStatus("");
  try {
    await send("/api/auth/password", "POST", { current: current, new: next });
    accessCurrent.value = "";
    accessNew.value = "";
    accessRepeat.value = "";
    clearInvalid([accessCurrent, accessNew, accessRepeat]);
    setStatus("Пароль изменён.", false);
  } catch (error) {
    if (error.status === 401) {
      accessCurrent.setAttribute("aria-invalid", "true");
      setStatus("Неверный текущий пароль.", true);
      accessCurrent.focus();
    } else {
      setStatus(error.message || "Не удалось сменить пароль.", true);
    }
  } finally {
    delete accessSave.dataset.processing;
    accessSave.removeAttribute("aria-disabled");
  }
});

for (const control of [
  setupPassword,
  setupRepeat,
  loginPassword,
  accessCurrent,
  accessNew,
  accessRepeat
]) {
  control.addEventListener("input", () => {
    control.removeAttribute("aria-invalid");
  });
}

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

syncTabOrientation();
if (desktopTabsQuery && typeof desktopTabsQuery.addEventListener === "function") {
  desktopTabsQuery.addEventListener("change", syncTabOrientation);
}
document.addEventListener("visibilitychange", () => {
  if (!document.hidden && appVisible) {
    refreshSpend();
  }
});
boot();

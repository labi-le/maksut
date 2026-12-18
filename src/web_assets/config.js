"use strict";

import {
  announce, api, button, clearLoading, displayValue, element, field,
  reportError, send, setLoading, setStatus
} from "./common.js";

const sectionsEl = document.getElementById("config-sections");
const searchEl = document.getElementById("config-search");
const changedEl = document.getElementById("config-changed");
const changedCountEl = document.getElementById("config-changed-count");
const toggleAllEl = document.getElementById("config-toggle-all");
const emptyEl = document.getElementById("config-empty");

const RISKY_PREFIXES = ["paths", "web.listen", "web.public_url", "llm.base_url", "memory.qdrant_url", "memory.embedding_url"];
const KIND_LABELS = {
  int: "целое число", optional_int: "целое число", float: "дробное число", bool: "переключатель",
  string: "строка", optional_string: "строка",
  string_list: "список через запятую", int_list: "список через запятую"
};

const drafts = new Map();
const openSections = new Set();
const programmaticOpens = new WeakMap();
let userTouchedOpen = false;
let pendingFocus = null;
let sections = [];

class ConfigValidationError extends Error {}

function isRisky(key) {
  return RISKY_PREFIXES.some((prefix) => key === prefix || key.startsWith(prefix + "."));
}

function isChanged(entry) {
  return JSON.stringify(entry.value) !== JSON.stringify(entry.default);
}

function splitList(text) {
  return text.split(/[\s,]+/).map((part) => part.trim()).filter((part) => part.length > 0);
}

function initialControlValue(entry) {
  if (entry.secret) return "";
  if (entry.kind === "string_list" || entry.kind === "int_list") {
    const text = displayValue(entry.value);
    return text === "—" ? "" : text;
  }
  return entry.value === null || entry.value === undefined ? "" : String(entry.value);
}

function controlFor(entry) {
  const control = document.createElement("input");
  if (entry.kind === "bool") {
    control.type = "checkbox";
    control.checked = Boolean(entry.value);
    return control;
  }
  if (entry.kind === "int" || entry.kind === "float" || entry.kind === "optional_int") {
    control.type = "number";
    control.step = entry.kind === "float" ? "any" : "1";
  } else if (entry.kind === "string_list" || entry.kind === "int_list") {
    control.type = "text";
    control.placeholder = "Значения через запятую";
  } else {
    control.type = entry.secret ? "password" : "text";
    control.placeholder = entry.secret ? "Новое значение" : "";
  }
  control.autocomplete = "off";
  control.value = initialControlValue(entry);
  return control;
}

function readValue(entry, control) {
  if (entry.kind === "bool") return control.checked;
  if (entry.kind === "int" || entry.kind === "optional_int") {
    const text = control.value.trim();
    if (!/^-?\d+$/.test(text)) {
      throw new ConfigValidationError("Для «" + entry.label + "» введите целое число");
    }
    return Number(text);
  }
  if (entry.kind === "float") {
    const text = control.value.trim();
    if (text === "" || !Number.isFinite(Number(text))) {
      throw new ConfigValidationError("Для «" + entry.label + "» введите число");
    }
    return Number(text);
  }
  if (entry.kind === "string_list") return splitList(control.value);
  if (entry.kind === "int_list") {
    return splitList(control.value).map((part) => {
      if (!/^-?\d+$/.test(part)) {
        throw new ConfigValidationError("Для «" + entry.label + "» введите список целых чисел через запятую");
      }
      return Number(part);
    });
  }
  if (entry.kind === "optional_string") return control.value;
  if (entry.secret && control.value === "") {
    throw new ConfigValidationError("Для «" + entry.label + "» введите новое значение");
  }
  return control.value;
}

function applyDraft(entry, control) {
  if (!drafts.has(entry.key)) return;
  const value = drafts.get(entry.key);
  if (entry.kind === "bool") control.checked = Boolean(value);
  else control.value = String(value);
}

function isDirty(entry, control) {
  if (entry.kind === "bool") return Boolean(control.checked) !== Boolean(entry.value);
  if (entry.secret) return control.value !== "";
  return control.value !== initialControlValue(entry);
}

function setAriaDisabled(node, disabled) {
  if (disabled) node.setAttribute("aria-disabled", "true");
  else node.removeAttribute("aria-disabled");
}

function describeFocus(node) {
  if (!node || !node.dataset || !node.dataset.configRole) return null;
  const card = node.closest("details");
  return {
    key: node.dataset.configKey || "",
    role: node.dataset.configRole,
    section: card ? card.dataset.sectionTitle || "" : ""
  };
}

function captureFocus() {
  const active = document.activeElement;
  return active && sectionsEl.contains(active) ? describeFocus(active) : null;
}

function findByKey(key, role) {
  for (const node of sectionsEl.querySelectorAll("[data-config-key]")) {
    if (node.dataset.configKey === key && node.dataset.configRole === role) return node;
  }
  return null;
}

function summaryForSection(title) {
  if (!title) return null;
  for (const card of sectionsEl.querySelectorAll("details")) {
    if (card.dataset.sectionTitle === title) return card.querySelector("summary");
  }
  return null;
}

function restoreFocusAfterRender(info) {
  if (!info) return;
  if (info.key && info.role !== "summary") {
    const target = findByKey(info.key, info.role);
    const card = target ? target.closest("details") : null;
    if (target && !target.disabled && !target.hidden && (!card || card.open)) {
      target.focus();
      return;
    }
  }
  const summary = summaryForSection(info.section) || sectionsEl.querySelector("details > summary");
  if (summary) summary.focus();
  else if (changedEl.checked) changedEl.focus();
  else searchEl.focus();
}

function restoreAfterAction(primary, fallback) {
  const active = document.activeElement;
  if (active && active !== document.body && active !== document.documentElement) return;
  const target = primary && !primary.disabled && !primary.hidden ? primary : fallback;
  if (target && !target.disabled && !target.hidden) target.focus();
}

function markProgrammaticOpen(details, open) {
  if (details.open === open) return;
  programmaticOpens.set(details, open);
  details.open = open;
}

function seedOpenSections() {
  openSections.clear();
  for (const card of sectionsEl.querySelectorAll("details")) {
    const title = card.dataset.sectionTitle;
    if (title && card.open) openSections.add(title);
  }
  userTouchedOpen = true;
}

function handleSectionToggle(details) {
  const expected = programmaticOpens.get(details);
  if (expected !== undefined) {
    programmaticOpens.delete(details);
    if (details.open === expected) return;
  }
  if (!userTouchedOpen) seedOpenSections();
  const title = details.dataset.sectionTitle;
  if (!title) return;
  if (details.open) openSections.add(title);
  else openSections.delete(title);
  syncToggleAll();
}

function keyRow(entry, reload) {
  const item = element("li", "config-row");
  const info = element("div", "config-info");
  const headingId = "config-heading-" + entry.key;
  const heading = element("h3", null, entry.label);
  heading.id = headingId;
  if (isChanged(entry)) heading.append(element("span", "badge changed", "изменено"));
  info.append(heading);

  const meta = element("p", "meta");
  const defaultId = "config-default-" + entry.key;
  if (entry.label !== entry.key) {
    meta.append(element("code", "config-key", entry.key));
    meta.append(document.createTextNode(" · "));
  }
  meta.append(
    document.createTextNode(
      (KIND_LABELS[entry.kind] || entry.kind) +
        " · По умолчанию: " + displayValue(entry.default)
    )
  );
  meta.id = defaultId;
  info.append(meta);

  const described = [defaultId];
  if (entry.env_shadowed) {
    const envId = "config-env-" + entry.key;
    const warning = element("p", "meta warn", "Задано переменной окружения " + entry.env + "; правка файла не действует.");
    warning.id = envId;
    info.append(warning);
    described.push(envId);
  }
  if (isRisky(entry.key)) {
    const riskyId = "config-risky-" + entry.key;
    const warning = element("p", "meta warn", "Меняет адрес или путь, по которому работает бот.");
    warning.id = riskyId;
    info.append(warning);
    described.push(riskyId);
  }
  if (JSON.stringify(entry.active) !== JSON.stringify(entry.value)) {
    const activeId = "config-active-" + entry.key;
    const active = element("p", "meta", "Действует сейчас: " + displayValue(entry.active));
    active.id = activeId;
    info.append(active);
    described.push(activeId);
  }

  const control = controlFor(entry);
  control.id = "config-input-" + entry.key;
  control.disabled = Boolean(entry.env_shadowed);
  control.dataset.configKey = entry.key;
  control.dataset.configRole = "control";
  applyDraft(entry, control);

  const wrapper = entry.kind === "bool"
    ? field("Включено", control)
    : (() => {
        control.setAttribute("aria-labelledby", headingId);
        return control;
      })();
  const controlBox = element("div", "config-control");
  controlBox.append(wrapper);

  const errorId = "config-error-" + entry.key;
  let errorEl = null;

  function syncDescribedBy() {
    if (described.length) control.setAttribute("aria-describedby", described.join(" "));
    else control.removeAttribute("aria-describedby");
  }

  function showFieldError(message) {
    if (!errorEl) {
      errorEl = element("p", "meta warn");
      errorEl.id = errorId;
      errorEl.setAttribute("role", "alert");
      info.append(errorEl);
    }
    errorEl.textContent = message;
    control.setAttribute("aria-invalid", "true");
    if (!described.includes(errorId)) {
      described.push(errorId);
      syncDescribedBy();
    }
  }

  function clearFieldError() {
    if (errorEl) {
      errorEl.remove();
      errorEl = null;
    }
    control.removeAttribute("aria-invalid");
    const index = described.indexOf(errorId);
    if (index >= 0) {
      described.splice(index, 1);
      syncDescribedBy();
    }
  }

  syncDescribedBy();
  const actions = element("div", "config-actions");
  const optional = entry.kind === "optional_string" || entry.kind === "optional_int";
  const resetMessage = () =>
    entry.default === null || entry.default === undefined
      ? "Ключ удалён из файла, действует значение по умолчанию"
      : "Сброшено к значению по умолчанию: " + displayValue(entry.default);
  let busy = false;

  function updateRowState() {
    const dirty = isDirty(entry, control);
    if (dirty) drafts.set(entry.key, entry.kind === "bool" ? control.checked : control.value);
    else drafts.delete(entry.key);
    const saveDisabled = Boolean(entry.env_shadowed) || !dirty;
    save.disabled = saveDisabled;
    setAriaDisabled(save, saveDisabled);
    save.hidden = !dirty || Boolean(entry.env_shadowed);
    const canReset = isChanged(entry) || dirty;
    const resetDisabled = Boolean(entry.env_shadowed) || !canReset;
    reset.hidden = !canReset;
    reset.disabled = resetDisabled;
    setAriaDisabled(reset, resetDisabled);
  }

  function handleEdit() {
    clearFieldError();
    updateRowState();
  }

  const save = button("Сохранить", "primary", async () => {
    if (busy) return;
    busy = true;
    save.disabled = true;
    try {
      if (optional && control.value.trim() === "") {
        if (entry.kind === "optional_string" && entry.default !== null && entry.default !== undefined) {
          await send("/api/config", "PUT", { key: entry.key, value: "" });
          setStatus("Значение очищено; применится после рестарта", false);
        } else if (entry.value === null) {
          setStatus("Поле не задано; действует значение по умолчанию: " + displayValue(entry.default), false);
          return;
        } else {
          await send("/api/config", "PUT", { key: entry.key, reset: true });
          setStatus(resetMessage(), false);
        }
      } else {
        const value = readValue(entry, control);
        await send("/api/config", "PUT", { key: entry.key, value: value });
        setStatus("Записано в config.toml; применится после рестарта", false);
      }
      drafts.delete(entry.key);
      clearFieldError();
      pendingFocus = describeFocus(save);
      await reload();
    } catch (error) {
      if (error instanceof ConfigValidationError) {
        showFieldError(error.message);
        control.focus();
      } else {
        reportError(error);
      }
    } finally {
      busy = false;
      if (save.isConnected) {
        updateRowState();
        restoreAfterAction(save, control);
      }
    }
  });
  save.setAttribute("aria-label", "Сохранить " + entry.key);
  save.dataset.configKey = entry.key;
  save.dataset.configRole = "save";
  save.disabled = true;

  const reset = button("Сбросить", "ghost", async () => {
    if (busy) return;
    busy = true;
    reset.disabled = true;
    try {
      await send("/api/config", "PUT", { key: entry.key, reset: true });
      setStatus(resetMessage(), false);
      drafts.delete(entry.key);
      clearFieldError();
      pendingFocus = describeFocus(reset);
      await reload();
    } catch (error) {
      reportError(error);
    } finally {
      busy = false;
      if (reset.isConnected) {
        updateRowState();
        restoreAfterAction(reset, control);
      }
    }
  });
  reset.setAttribute("aria-label", "Сбросить «" + entry.label + "» к значению по умолчанию");
  reset.dataset.configKey = entry.key;
  reset.dataset.configRole = "reset";
  reset.disabled = true;
  reset.hidden = true;

  control.addEventListener("input", handleEdit);
  control.addEventListener("change", handleEdit);
  actions.append(save, reset);
  controlBox.append(actions);
  item.append(info, controlBox);
  updateRowState();
  return item;
}

function syncToggleAll() {
  const details = Array.from(sectionsEl.querySelectorAll("details"));
  const allOpen = details.length > 0 && details.every((item) => item.open);
  toggleAllEl.disabled = details.length === 0;
  toggleAllEl.textContent = allOpen ? "Свернуть все" : "Развернуть все";
}

function render(reload, announceCount) {
  const focusInfo = pendingFocus || captureFocus();
  pendingFocus = null;
  const rawQuery = searchEl.value.trim();
  const query = rawQuery.toLowerCase();
  const changedOnly = changedEl.checked;
  const changedCount = sections.reduce((total, section) => total + section.keys.filter(isChanged).length, 0);
  const total = sections.reduce((sum, section) => sum + section.keys.length, 0);
  changedCountEl.textContent = "Изменено: " + changedCount;
  sectionsEl.replaceChildren();
  let shown = 0;
  for (const section of sections) {
    const keys = section.keys.filter((entry) => {
      if (changedOnly && !isChanged(entry)) return false;
      return !query || entry.key.toLowerCase().includes(query) || entry.label.toLowerCase().includes(query);
    });
    if (!keys.length) continue;
    shown += keys.length;
    const details = document.createElement("details");
    details.className = "card config-section";
    details.dataset.sectionTitle = section.title;
    const shouldOpen = userTouchedOpen
      ? openSections.has(section.title)
      : Boolean(query) || changedOnly || keys.some(isChanged);
    const summary = document.createElement("summary");
    summary.textContent = section.title + " · " + keys.length;
    summary.dataset.configRole = "summary";
    details.append(summary);
    details.addEventListener("toggle", () => handleSectionToggle(details));
    const list = element("ul", "settings");
    for (const entry of keys) list.append(keyRow(entry, reload));
    details.append(list);
    markProgrammaticOpen(details, shouldOpen);
    sectionsEl.append(details);
  }
  if (shown === 0) {
    if (rawQuery && changedOnly) {
      emptyEl.textContent = "Ничего не найдено по запросу «" + rawQuery + "» среди изменённых настроек.";
    } else if (rawQuery) {
      emptyEl.textContent = "Ничего не найдено по запросу «" + rawQuery + "».";
    } else if (changedOnly) {
      emptyEl.textContent = "Изменённых настроек нет.";
    } else {
      emptyEl.textContent = "Настроек нет.";
    }
  }
  emptyEl.hidden = shown > 0;
  syncToggleAll();
  restoreFocusAfterRender(focusInfo);
  if (announceCount) announce("Показано " + shown + " из " + total);
}

async function loadConfig() {
  const token = setLoading();
  try {
    sections = await api("/api/config", { method: "GET" });
    clearLoading(token);
    render(loadConfig, false);
  } catch (error) {
    pendingFocus = null;
    reportError(error);
  }
}

export function initConfig() {
  searchEl.addEventListener("input", () => render(loadConfig, true));
  changedEl.addEventListener("change", () => render(loadConfig, true));
  toggleAllEl.addEventListener("click", () => {
    const details = Array.from(sectionsEl.querySelectorAll("details"));
    if (!details.length) return;
    const allOpen = details.every((item) => item.open);
    if (!userTouchedOpen) seedOpenSections();
    for (const item of details) {
      const title = item.dataset.sectionTitle;
      if (title) {
        if (allOpen) openSections.delete(title);
        else openSections.add(title);
      }
      markProgrammaticOpen(item, !allOpen);
    }
    syncToggleAll();
  });
  return loadConfig;
}

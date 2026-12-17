"use strict";

import {
  api,
  button,
  clearLoading,
  displayValue,
  element,
  field,
  reportError,
  send,
  setLoading,
  setStatus
} from "./common.js";

const sectionsEl = document.getElementById("config-sections");
const searchEl = document.getElementById("config-search");
const changedEl = document.getElementById("config-changed");
const changedCountEl = document.getElementById("config-changed-count");
const toggleAllEl = document.getElementById("config-toggle-all");
const emptyEl = document.getElementById("config-empty");

let sections = [];

const RISKY_PREFIXES = ["paths", "web.listen", "web.public_url", "llm.base_url", "memory.qdrant_url", "memory.embedding_url"];

function isRisky(key) {
  return RISKY_PREFIXES.some((prefix) => key === prefix || key.startsWith(prefix + "."));
}

function isChanged(entry) {
  return JSON.stringify(entry.value) !== JSON.stringify(entry.default);
}

function splitList(text) {
  return text
    .split(/[\s,]+/)
    .map((part) => part.trim())
    .filter((part) => part.length > 0);
}

function controlFor(entry) {
  if (entry.kind === "bool") {
    const control = document.createElement("input");
    control.type = "checkbox";
    control.checked = Boolean(entry.value);
    return control;
  }
  if (entry.kind === "int" || entry.kind === "float" || entry.kind === "optional_int") {
    const control = document.createElement("input");
    control.type = "number";
    control.step = entry.kind === "float" ? "any" : "1";
    control.value = entry.value === null ? "" : String(entry.value);
    return control;
  }
  if (entry.kind === "string_list" || entry.kind === "int_list") {
    const control = document.createElement("input");
    control.type = "text";
    control.value = displayValue(entry.value) === "—" ? "" : displayValue(entry.value);
    control.placeholder = "значения через запятую";
    return control;
  }
  const control = document.createElement("input");
  control.type = entry.secret ? "password" : "text";
  control.autocomplete = "off";
  if (entry.secret) {
    control.value = "";
    control.placeholder = "новое значение";
  } else {
    control.value = entry.value === null ? "" : String(entry.value);
  }
  return control;
}

function readValue(entry, control) {
  if (entry.kind === "bool") {
    return control.checked;
  }
  if (entry.kind === "int") {
    const text = control.value.trim();
    if (!/^-?\d+$/.test(text)) {
      throw new Error(entry.key + " ожидает целое число");
    }
    return Number(text);
  }
  if (entry.kind === "float") {
    const number = Number(control.value);
    if (!Number.isFinite(number)) {
      throw new Error(entry.key + " ожидает число");
    }
    return number;
  }
  if (entry.kind === "string_list") {
    return splitList(control.value);
  }
  if (entry.kind === "int_list") {
    return splitList(control.value).map((part) => {
      if (!/^-?\d+$/.test(part)) {
        throw new Error(entry.key + " ожидает список целых чисел");
      }
      return Number(part);
    });
  }
  if (entry.kind === "optional_string") {
    return control.value;
  }
  if (entry.kind === "optional_int") {
    const text = control.value.trim();
    if (!/^-?\d+$/.test(text)) {
      throw new Error(entry.key + " ожидает целое число");
    }
    return Number(text);
  }
  if (entry.secret && control.value === "") {
    throw new Error(entry.key + ": введите новое значение");
  }
  return control.value;
}

function keyRow(entry, reload) {
  const item = element("li");
  const heading = element("h2", null, entry.label);
  if (isChanged(entry)) {
    heading.append(element("span", "badge changed", "изменено"));
  }
  item.append(heading);
  item.append(element("p", "meta", entry.key + " · " + entry.kind));

  if (entry.env_shadowed) {
    item.append(
      element("p", "meta warn", "Задано переменной окружения " + entry.env + "; правка файла не действует.")
    );
  }
  if (isRisky(entry.key)) {
    item.append(element("p", "meta warn", "Меняет адрес или путь, по которому работает бот."));
  }

  const control = controlFor(entry);
  control.disabled = entry.env_shadowed;
  control.setAttribute("aria-label", entry.key);
  if (entry.kind === "bool") {
    item.append(field("Значение", control));
  } else {
    item.append(control);
  }
  const fallback = element("p", "meta", "по умолчанию: " + displayValue(entry.default));
  item.append(fallback);
  if (JSON.stringify(entry.active) !== JSON.stringify(entry.value)) {
    item.append(element("p", "meta", "действует сейчас: " + displayValue(entry.active)));
  }

  const actions = element("div", "actions");
  const optional = entry.kind === "optional_string" || entry.kind === "optional_int";
  const resetMessage = () =>
    entry.default === null || entry.default === undefined
      ? "Ключ удалён из файла, действует значение по умолчанию"
      : "Сброшено к значению по умолчанию: " + displayValue(entry.default);
  const save = button("Сохранить", "", async () => {
    save.disabled = true;
    try {
      if (optional && control.value.trim() === "") {
        if (
          entry.kind === "optional_string" &&
          entry.default !== null &&
          entry.default !== undefined
        ) {
          // An empty string is the explicit "off" value (for example
          // `llm.reasoning_effort`); a reset would restore the non-null
          // default and refill the field.
          await send("/api/config", "PUT", { key: entry.key, value: "" });
          setStatus("Значение очищено; применится после рестарта", false);
        } else if (entry.value === null) {
          setStatus(
            "Поле не задано; действует значение по умолчанию: " + displayValue(entry.default),
            false
          );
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
      await reload();
    } catch (error) {
      reportError(error);
    } finally {
      // `reload` swallows its own failure, so a network error must still
      // re-enable the button instead of leaving the row permanently disabled.
      save.disabled = false;
    }
  });
  const reset = button("Сбросить к значению по умолчанию", "secondary", async () => {
    reset.disabled = true;
    try {
      await send("/api/config", "PUT", { key: entry.key, reset: true });
      setStatus(resetMessage(), false);
      await reload();
    } catch (error) {
      reportError(error);
    } finally {
      reset.disabled = false;
    }
  });
  save.disabled = entry.env_shadowed;
  reset.disabled = entry.env_shadowed;
  actions.append(save, reset);
  item.append(actions);
  return item;
}

function syncToggleAll() {
  const details = Array.from(sectionsEl.querySelectorAll("details"));
  const allOpen = details.length > 0 && details.every((item) => item.open);
  toggleAllEl.disabled = details.length === 0;
  toggleAllEl.textContent = allOpen ? "Свернуть все" : "Развернуть все";
}

function render(reload) {
  const query = searchEl.value.trim().toLowerCase();
  const changedOnly = changedEl.checked;
  const changedCount = sections.reduce(
    (total, section) => total + section.keys.filter(isChanged).length,
    0
  );
  changedCountEl.textContent = "Изменено: " + changedCount;
  sectionsEl.replaceChildren();
  let shown = 0;
  for (const section of sections) {
    const keys = section.keys.filter((entry) => {
      if (changedOnly && !isChanged(entry)) {
        return false;
      }
      return (
        !query ||
        entry.key.toLowerCase().includes(query) ||
        entry.label.toLowerCase().includes(query)
      );
    });
    if (!keys.length) {
      continue;
    }
    shown += keys.length;
    const details = document.createElement("details");
    details.className = "card";
    details.open = Boolean(query) || changedOnly || keys.some(isChanged);
    details.addEventListener("toggle", syncToggleAll);
    const summary = document.createElement("summary");
    summary.textContent = section.title + " · " + keys.length;
    details.append(summary);
    const list = element("ul", "settings");
    for (const entry of keys) {
      list.append(keyRow(entry, reload));
    }
    details.append(list);
    sectionsEl.append(details);
  }
  emptyEl.hidden = shown > 0;
  syncToggleAll();
}

async function loadConfig() {
  const token = setLoading();
  try {
    sections = await api("/api/config", { method: "GET" });
    clearLoading(token);
    render(loadConfig);
  } catch (error) {
    reportError(error);
  }
}

export function initConfig() {
  searchEl.addEventListener("input", () => render(loadConfig));
  changedEl.addEventListener("change", () => render(loadConfig));
  toggleAllEl.addEventListener("click", () => {
    const details = Array.from(sectionsEl.querySelectorAll("details"));
    const allOpen = details.length > 0 && details.every((item) => item.open);
    for (const item of details) {
      item.open = !allOpen;
    }
    syncToggleAll();
  });
  return loadConfig;
}

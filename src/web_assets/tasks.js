"use strict";

import {
  announce,
  api,
  clearLoading,
  element,
  field,
  focusById,
  formatTime,
  formatUsd,
  pluralRu,
  reportError,
  send,
  setLoading,
  setStatus
} from "./common.js";
import { chatLabel, loadChatList } from "./chat-view.js";

const panel = document.getElementById("panel-tasks");
const searchEl = document.getElementById("task-search");
const filterEl = document.getElementById("task-chat-filter");
const defaultsEl = document.getElementById("tasks-defaults");
const emptyEl = document.getElementById("tasks-empty");
const emptyTextEl = document.getElementById("tasks-empty-text");
const emptyCreateEl = document.getElementById("tasks-empty-create");
const listEl = document.getElementById("tasks-list");
const newChatEl = document.getElementById("task-new-chat");
const newCronEl = document.getElementById("task-new-cron");
const newPromptEl = document.getElementById("task-new-prompt");
const newSpendEl = document.getElementById("task-new-spend");
const newEnabledEl = document.getElementById("task-new-enabled");
const newSaveEl = document.getElementById("task-new-save");
const runsPanel = document.getElementById("task-runs-panel");
const runsTitle = document.getElementById("task-runs-title");
const runsClose = document.getElementById("task-runs-close");
const runsEmpty = document.getElementById("task-runs-empty");
const runsList = document.getElementById("task-runs-list");

const STATUS_LABELS = {
  running: "выполняется",
  success: "успешно",
  error: "ошибка",
  skipped: "пропуск"
};
const ERROR_LABELS = {
  empty: "пустой ответ",
  markup: "только разметка",
  tools: "закончились раунды",
  context: "контекст",
  timeout: "таймаут",
  provider: "провайдер",
  bad_cron: "кривой cron",
  disabled: "чат выключен",
  paused: "задача выключена",
  deleted: "задача удалена",
  spend_cap: "лимит расходов",
  usage: "учёт расходов",
  overlap: "уже выполняется",
  chat_unavailable: "чат недоступен",
  delivery: "доставка",
  no_model: "нет модели",
  interrupted: "прервано",
  cancelled: "отменено",
  failed: "ошибка"
};

let tasks = [];
let defaults = null;
let chats = [];
let chatFilter = "";
let searchQuery = "";
let activeHistoryTaskId = null;
let historyTriggerId = null;
let runsRequest = 0;
let pollTimer = 0;
let pollGeneration = 0;
let pollTaskId = null;
const drafts = new Map();
const expandedTasks = new Set();
const MAX_TASK_DRAFTS = 100;

function setProcessing(button, active) {
  if (active) {
    button.dataset.processing = "true";
    button.setAttribute("aria-disabled", "true");
  } else {
    delete button.dataset.processing;
    button.removeAttribute("aria-disabled");
  }
}

export function stopTaskPolling() {
  pollGeneration += 1;
  pollTaskId = null;
  if (pollTimer) {
    window.clearTimeout(pollTimer);
    pollTimer = 0;
  }
}

function chatName(chatId) {
  const row = chats.find((item) => item.chat_id === chatId);
  if (row) {
    return chatLabel(row);
  }
  return "чат " + chatId;
}

function filterChatOptions() {
  filterEl.replaceChildren();
  const all = document.createElement("option");
  all.value = "";
  all.textContent = "все чаты";
  filterEl.append(all);
  for (const row of chats) {
    const option = document.createElement("option");
    option.value = String(row.chat_id);
    option.textContent = chatLabel(row);
    filterEl.append(option);
  }
  filterEl.value = chatFilter;
  const selectedNewChat = newChatEl.value;
  newChatEl.replaceChildren();
  const placeholder = document.createElement("option");
  placeholder.value = "";
  placeholder.textContent = chats.length ? "выберите чат" : "чатов нет";
  newChatEl.append(placeholder);
  for (const row of chats) {
    const option = document.createElement("option");
    option.value = String(row.chat_id);
    option.textContent = chatLabel(row);
    newChatEl.append(option);
  }
  if (chats.some((row) => String(row.chat_id) === selectedNewChat)) {
    newChatEl.value = selectedNewChat;
  }
}

function statusText(run) {
  if (!run) {
    return "запусков ещё не было";
  }
  const status = STATUS_LABELS[run.status] || run.status;
  const code = run.error_code ? " (" + (ERROR_LABELS[run.error_code] || run.error_code) + ")" : "";
  return status + code;
}

function filteredTasks() {
  const query = searchQuery.trim().toLowerCase();
  return tasks.filter((task) => {
    if (chatFilter && String(task.chat_id) !== chatFilter) {
      return false;
    }
    if (!query) {
      return true;
    }
    return (
      task.prompt.toLowerCase().includes(query) ||
      task.cron_expr.toLowerCase().includes(query) ||
      String(task.chat_id).includes(query) ||
      chatName(task.chat_id).toLowerCase().includes(query)
    );
  });
}

function renderRuns(task, options = {}) {
  if (activeHistoryTaskId !== task.id) {
    return;
  }
  runsPanel.hidden = false;
  runsTitle.textContent = "История задачи #" + task.id;
  runsEmpty.hidden = true;
  runsList.replaceChildren(element("li", "hint", "Загрузка…"));
  runsRequest += 1;
  const request = runsRequest;
  if (options.focusTitle) {
    runsTitle.tabIndex = -1;
    runsTitle.focus({ preventScroll: true });
  }
  api("/api/scheduled-tasks/" + encodeURIComponent(task.id) + "/runs")
    .then((data) => {
      if (activeHistoryTaskId !== task.id || request !== runsRequest) {
        return;
      }
      const runs = data.runs || [];
      runsList.replaceChildren();
      runsEmpty.hidden = runs.length > 0;
      for (const run of runs) {
        const item = element("li");
        const trigger = run.trigger === "manual" ? "вручную" : "по расписанию";
        const stamp = formatTime(run.started_at);
        const cost = formatUsd(run.cost_usd);
        item.append(
          element(
            "h2",
            null,
            "#" + run.id + " · " + trigger + " · " + statusText(run)
          )
        );
        item.append(
          element(
            "p",
            "meta",
            (stamp ? stamp + " · " : "") +
              "расход " + cost +
              (run.finished_at ? " · завершён " + formatTime(run.finished_at) : "")
          )
        );
        if (run.preview) {
          item.append(element("p", "hint", run.preview));
        }
        runsList.append(item);
      }
    })
    .catch((error) => {
      if (activeHistoryTaskId !== task.id || request !== runsRequest) {
        return;
      }
      runsEmpty.hidden = true;
      const message = error && error.message ? error.message : String(error);
      runsList.replaceChildren(
        element("li", "hint", "Не удалось загрузить историю: " + message)
      );
    });
}

function syncHistoryButtons() {
  for (const historyButton of listEl.querySelectorAll("button[data-history-task]")) {
    historyButton.setAttribute(
      "aria-expanded",
      historyButton.dataset.historyTask === String(activeHistoryTaskId) ? "true" : "false"
    );
  }
}

function restoreListFocus(focusId) {
  const target = document.getElementById(focusId);
  if (
    target &&
    listEl.contains(target) &&
    !target.matches(":disabled") &&
    !target.closest("[hidden]")
  ) {
    target.focus({ preventScroll: true });
    return;
  }
  const match = /^task-(?:save|run|history|delete)-(\d+)$/.exec(focusId);
  if (match) {
    const heading = document.getElementById("task-heading-" + match[1]);
    if (heading && listEl.contains(heading)) {
      heading.tabIndex = -1;
      heading.focus({ preventScroll: true });
      return;
    }
  }
  focusById(listEl, "#" + focusId);
}

function pollRun(task) {
  stopTaskPolling();
  const gen = pollGeneration;
  pollTaskId = task.id;
  let attempts = 0;
  const tick = async () => {
    if (gen !== pollGeneration || panel.hidden) {
      if (gen === pollGeneration) {
        stopTaskPolling();
      }
      return;
    }
    attempts += 1;
    try {
      const data = await api("/api/scheduled-tasks/" + encodeURIComponent(task.id) + "/runs");
      if (gen !== pollGeneration || panel.hidden) {
        return;
      }
      const runs = data.runs || [];
      const running = runs.some((run) => run.status === "running");
      if (!running || attempts >= 45) {
        stopTaskPolling();
        await refresh(true);
        if (activeHistoryTaskId === task.id) {
          renderRuns(task);
        }
        return;
      }
    } catch (error) {
      if (gen !== pollGeneration) {
        return;
      }
      stopTaskPolling();
      reportError(error);
      return;
    }
    if (gen === pollGeneration) {
      pollTimer = window.setTimeout(tick, 2000);
    }
  };
  pollTimer = window.setTimeout(tick, 1500);
}

function storeDraft(taskId, draft) {
  drafts.delete(taskId);
  drafts.set(taskId, draft);
  while (drafts.size > MAX_TASK_DRAFTS) {
    const oldest = drafts.keys().next().value;
    if (oldest === undefined) {
      break;
    }
    drafts.delete(oldest);
  }
}

function draftSnapshot(promptEl, cronInput, spendInput, enabledInput) {
  return {
    prompt: promptEl.value,
    cron_expr: cronInput.value,
    spend: spendInput.value,
    enabled: enabledInput.checked
  };
}

function sameDraft(left, right) {
  return (
    left.prompt === right.prompt &&
    left.cron_expr === right.cron_expr &&
    left.spend === right.spend &&
    left.enabled === right.enabled
  );
}

function taskRow(task) {
  const item = element("li", "task-row");
  const lastRun = task.last_run;
  const nextRuns = Array.isArray(task.next_runs) ? task.next_runs : [];
  const nextRun = task.next_run_at || (nextRuns.length ? nextRuns[0] : null);
  const laterRuns = nextRuns.filter((slot) => slot !== nextRun);
  const draft = drafts.get(task.id);

  const summary = element("div", "task-summary");
  const main = element("div", "task-summary-main");
  const heading = element("h3", null, chatName(task.chat_id));
  heading.id = "task-heading-" + task.id;
  heading.append(
    element(
      "span",
      task.enabled ? "badge" : "badge muted",
      task.enabled ? "включена" : "выключена"
    )
  );
  if (lastRun) {
    heading.append(element("span", "badge", statusText(lastRun)));
  }
  main.append(heading);
  const metaParts = [
    "#" + task.id,
    "cron " + task.cron_expr,
    "следующий " + (nextRun ? formatTime(nextRun) : "нет"),
    "за сегодня " + formatUsd(task.spent_today_usd) +
      " из " + formatUsd(task.spend_cap_usd)
  ];
  main.append(element("p", "meta", metaParts.join(" · ")));
  main.append(element("p", "task-preview", task.prompt));
  const rowActions = element("div", "actions");
  summary.append(main, rowActions);
  item.append(summary);

  const editor = element("div", "task-editor");
  editor.id = "task-editor-" + task.id;
  const promptLabel = document.createElement("label");
  promptLabel.textContent = "Промпт";
  const promptEl = document.createElement("textarea");
  promptEl.rows = 2;
  promptEl.value = draft ? draft.prompt : task.prompt;
  promptLabel.append(promptEl);
  editor.append(promptLabel);
  const fields = element("div", "fields");
  const cronInput = document.createElement("input");
  cronInput.type = "text";
  cronInput.value = draft ? draft.cron_expr : task.cron_expr;
  cronInput.autocomplete = "off";
  const spendInput = document.createElement("input");
  spendInput.type = "number";
  spendInput.step = "0.01";
  spendInput.min = "0";
  spendInput.value = draft ? draft.spend : String(task.spend_cap_usd);
  const enabledInput = document.createElement("input");
  enabledInput.type = "checkbox";
  enabledInput.checked = draft ? draft.enabled : task.enabled;
  const enabledLabel = document.createElement("label");
  enabledLabel.append(enabledInput, document.createTextNode("включена"));
  fields.append(
    field("Cron", cronInput),
    field("Лимит в день, USD", spendInput),
    enabledLabel
  );
  editor.append(fields);
  if (laterRuns.length) {
    const details = element("details", "hint");
    details.append(element("summary", null, "Следующие запуски"));
    details.append(
      element("p", "meta", laterRuns.map((slot) => formatTime(slot)).join(" · "))
    );
    editor.append(details);
  }
  if (lastRun && lastRun.preview) {
    editor.append(element("p", "hint", lastRun.preview));
  }
  item.append(editor);
  const draftMatchesTask = () =>
    promptEl.value === task.prompt &&
    cronInput.value === task.cron_expr &&
    spendInput.value === String(task.spend_cap_usd) &&
    enabledInput.checked === task.enabled;
  let syncSaveState = () => {};
  const captureDraft = () => {
    if (draftMatchesTask()) {
      drafts.delete(task.id);
    } else {
      storeDraft(task.id, draftSnapshot(promptEl, cronInput, spendInput, enabledInput));
    }
    syncSaveState();
  };
  item.addEventListener("input", captureDraft);
  item.addEventListener("change", captureDraft);
  const editorActions = element("div", "actions");
  const saveBtn = element("button", "primary", "Сохранить");
  saveBtn.type = "button";
  saveBtn.id = "task-save-" + task.id;
  saveBtn.setAttribute("aria-label", "Сохранить задачу #" + task.id);
  syncSaveState = () => {
    if (saveBtn.dataset.processing === "true") {
      return;
    }
    saveBtn.disabled = draftMatchesTask();
  };
  saveBtn.addEventListener("click", async () => {
    if (saveBtn.dataset.processing === "true" || saveBtn.disabled) {
      return;
    }
    setProcessing(saveBtn, true);
    try {
      const savedDraft = draftSnapshot(promptEl, cronInput, spendInput, enabledInput);
      const body = {
        prompt: savedDraft.prompt,
        cron_expr: savedDraft.cron_expr,
        enabled: savedDraft.enabled
      };
      if (savedDraft.spend.trim() !== "") {
        body.spend_cap_usd = Number(savedDraft.spend);
      }
      await send("/api/scheduled-tasks/" + encodeURIComponent(task.id), "PUT", body);
      const currentDraft = drafts.get(task.id);
      if (!currentDraft || sameDraft(currentDraft, savedDraft)) {
        drafts.delete(task.id);
      }
      if (await refresh(true)) {
        setStatus("Сохранено: задача #" + task.id, false);
      }
    } catch (error) {
      reportError(error);
    } finally {
      setProcessing(saveBtn, false);
      syncSaveState();
    }
  });
  const editBtn = element("button", "secondary", "Изменить");
  editBtn.type = "button";
  editBtn.id = "task-edit-" + task.id;
  editBtn.setAttribute("aria-controls", editor.id);
  editBtn.setAttribute("aria-label", "Изменить задачу #" + task.id);
  const syncEditor = () => {
    const open = expandedTasks.has(task.id);
    editor.hidden = !open;
    editBtn.setAttribute("aria-expanded", open ? "true" : "false");
  };
  editBtn.addEventListener("click", () => {
    if (editor.hidden) {
      expandedTasks.add(task.id);
    } else {
      expandedTasks.delete(task.id);
    }
    syncEditor();
  });
  const runBtn = element("button", "secondary", "Запустить");
  runBtn.type = "button";
  runBtn.id = "task-run-" + task.id;
  runBtn.setAttribute("aria-label", "Запустить сейчас задачу #" + task.id);
  runBtn.addEventListener("click", async () => {
    if (runBtn.dataset.processing === "true") {
      return;
    }
    setProcessing(runBtn, true);
    try {
      const data = await send(
        "/api/scheduled-tasks/" + encodeURIComponent(task.id) + "/run",
        "POST",
        {}
      );
      setStatus("Запуск #" + data.run_id + " начат", false);
      pollRun(task);
    } catch (error) {
      reportError(error);
    } finally {
      setProcessing(runBtn, false);
    }
  });
  const historyBtn = element("button", "secondary", "История");
  historyBtn.type = "button";
  historyBtn.id = "task-history-" + task.id;
  historyBtn.dataset.historyTask = String(task.id);
  historyBtn.setAttribute("aria-controls", "task-runs-panel");
  historyBtn.setAttribute(
    "aria-expanded",
    activeHistoryTaskId === task.id ? "true" : "false"
  );
  historyBtn.setAttribute("aria-label", "История задачи #" + task.id);
  historyBtn.addEventListener("click", () => {
    activeHistoryTaskId = task.id;
    historyTriggerId = historyBtn.id;
    syncHistoryButtons();
    renderRuns(task, { focusTitle: true });
  });
  const deleteBtn = element("button", "danger", "Удалить");
  deleteBtn.type = "button";
  deleteBtn.id = "task-delete-" + task.id;
  deleteBtn.setAttribute("aria-label", "Удалить задачу #" + task.id);
  deleteBtn.addEventListener("click", async () => {
    if (deleteBtn.dataset.processing === "true") {
      return;
    }
    if (!window.confirm("Удалить задачу #" + task.id + "? История запусков сохранится до истечения срока хранения.")) {
      return;
    }
    setProcessing(deleteBtn, true);
    try {
      await api("/api/scheduled-tasks/" + encodeURIComponent(task.id), {
        method: "DELETE"
      });
      if (pollTaskId === task.id) {
        stopTaskPolling();
      }
      if (activeHistoryTaskId === task.id) {
        activeHistoryTaskId = null;
        historyTriggerId = null;
        runsPanel.hidden = true;
        runsRequest += 1;
        syncHistoryButtons();
      }
      drafts.delete(task.id);
      expandedTasks.delete(task.id);
      if (await refresh(true)) {
        setStatus("Задача #" + task.id + " удалена", false);
      }
    } catch (error) {
      reportError(error);
    } finally {
      setProcessing(deleteBtn, false);
    }
  });
  rowActions.append(editBtn, runBtn, historyBtn, deleteBtn);
  editorActions.append(saveBtn);
  editor.append(editorActions);
  syncSaveState();
  syncEditor();
  return item;
}

function renderTasks() {
  const active = document.activeElement;
  const focusId =
    active instanceof HTMLElement && active.id && listEl.contains(active) ? active.id : null;
  const rows = filteredTasks();
  emptyEl.hidden = rows.length > 0;
  if (!rows.length) {
    if (!tasks.length) {
      emptyTextEl.textContent = "Задач пока нет. Создайте первую задачу по расписанию.";
    } else if (searchQuery.trim()) {
      emptyTextEl.textContent = "Ничего не найдено по запросу «" + searchQuery.trim() + "».";
    } else {
      emptyTextEl.textContent = "Ничего не найдено по выбранному чату.";
    }
  }
  listEl.replaceChildren();
  for (const task of rows) {
    listEl.append(taskRow(task));
  }
  if (focusId) {
    restoreListFocus(focusId);
  }
}

function announceTaskResults() {
  const rows = filteredTasks();
  announce(
    rows.length
      ? "Найдено " + rows.length + " " + pluralRu(rows.length, ["задача", "задачи", "задач"])
      : "Ничего не найдено"
  );
}

async function refresh(force) {
  const token = setLoading();
  try {
    const chatData = await loadChatList(force);
    chats = chatData.chats || [];
    if (chatFilter && !chats.some((row) => String(row.chat_id) === chatFilter)) {
      chatFilter = "";
    }
    filterChatOptions();
    const data = await api("/api/scheduled-tasks");
    tasks = data.tasks || [];
    const taskIds = new Set(tasks.map((task) => task.id));
    for (const id of drafts.keys()) {
      if (!taskIds.has(id)) {
        drafts.delete(id);
      }
    }
    for (const id of expandedTasks) {
      if (!taskIds.has(id)) {
        expandedTasks.delete(id);
      }
    }
    defaults = data.defaults;
    const maxTasks = Number(defaults.max_tasks_per_chat) || 0;
    defaultsEl.textContent =
      "Минимальный интервал " + defaults.min_interval_minutes + " мин · до " +
      maxTasks + " " +
      pluralRu(maxTasks, ["активной задачи", "активных задач", "активных задач"]) +
      " на чат · лимит " + formatUsd(defaults.task_spend_cap_usd) +
      " на задачу и " + formatUsd(defaults.chat_spend_cap_usd) + " на чат в день";
    newSpendEl.placeholder = String(defaults.task_spend_cap_usd);
    newPromptEl.maxLength = defaults.max_prompt_chars;
    renderTasks();
    clearLoading(token);
    return true;
  } catch (error) {
    reportError(error);
    return false;
  }
}

export function initTasks() {
  searchEl.addEventListener("input", () => {
    searchQuery = searchEl.value;
    renderTasks();
    announceTaskResults();
  });
  filterEl.addEventListener("change", () => {
    chatFilter = filterEl.value;
    renderTasks();
    announceTaskResults();
  });
  emptyCreateEl.addEventListener("click", () => {
    const card = document.getElementById("task-create-card");
    if (card) {
      card.open = true;
    }
    newChatEl.focus();
  });
  newChatEl.addEventListener("change", () => {
    newChatEl.removeAttribute("aria-invalid");
  });
  runsClose.addEventListener("click", () => {
    activeHistoryTaskId = null;
    runsRequest += 1;
    runsPanel.hidden = true;
    runsList.replaceChildren();
    syncHistoryButtons();
    const trigger =
      (historyTriggerId && document.getElementById(historyTriggerId)) ||
      listEl.querySelector("button[data-history-task]");
    historyTriggerId = null;
    if (trigger instanceof HTMLElement) {
      trigger.focus({ preventScroll: true });
    } else {
      focusById(listEl, null);
    }
  });
  newSaveEl.addEventListener("click", async () => {
    if (newSaveEl.dataset.processing === "true") {
      return;
    }
    const chatId = Number(newChatEl.value);
    if (!Number.isInteger(chatId) || chatId === 0) {
      newChatEl.setAttribute("aria-invalid", "true");
      reportError(new Error("Выберите чат."));
      newChatEl.focus();
      return;
    }
    newChatEl.removeAttribute("aria-invalid");
    setProcessing(newSaveEl, true);
    try {
      const spend = newSpendEl.value.trim() === "" ? undefined : Number(newSpendEl.value);
      const body = {
        chat_id: chatId,
        prompt: newPromptEl.value,
        cron_expr: newCronEl.value,
        enabled: newEnabledEl.checked
      };
      if (spend !== undefined) {
        body.spend_cap_usd = spend;
      }
      await send("/api/scheduled-tasks", "POST", body);
      newPromptEl.value = "";
      newCronEl.value = "";
      newSpendEl.value = "";
      newEnabledEl.checked = true;
      if (await refresh(true)) {
        setStatus("Задача создана", false);
      }
    } catch (error) {
      reportError(error);
    } finally {
      setProcessing(newSaveEl, false);
    }
  });
  return () => refresh(true);
}

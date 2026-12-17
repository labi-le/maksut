"use strict";

import {
  api,
  clearLoading,
  element,
  field,
  formatTime,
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
let pollTimer = 0;
const drafts = new Map();
const MAX_TASK_DRAFTS = 100;

export function stopTaskPolling() {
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
    return "запусков нет";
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

function renderRuns(task) {
  if (activeHistoryTaskId !== task.id) {
    return;
  }
  runsPanel.hidden = false;
  runsTitle.textContent = "История задачи #" + task.id;
  api("/api/scheduled-tasks/" + encodeURIComponent(task.id) + "/runs")
    .then((data) => {
      if (activeHistoryTaskId !== task.id) {
        return;
      }
      const runs = data.runs || [];
      runsEmpty.hidden = runs.length > 0;
      runsList.replaceChildren();
      for (const run of runs) {
        const item = element("li");
        const trigger = run.trigger === "manual" ? "вручную" : "по расписанию";
        const stamp = formatTime(run.started_at);
        const cost = "$" + Number(run.cost_usd || 0).toFixed(4);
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
    .catch(reportError);
}

function pollRun(task) {
  stopTaskPolling();
  let attempts = 0;
  const tick = async () => {
    if (panel.hidden) {
      stopTaskPolling();
      return;
    }
    attempts += 1;
    try {
      const data = await api("/api/scheduled-tasks/" + encodeURIComponent(task.id) + "/runs");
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
      stopTaskPolling();
      reportError(error);
      return;
    }
    pollTimer = window.setTimeout(tick, 2000);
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
  const item = element("li");
  const heading = element("h2", null, "#" + task.id + " · " + chatName(task.chat_id));
  item.append(heading);
  const lastRun = task.last_run;
  const metaParts = [
    task.enabled ? "включена" : "выключена",
    "cron " + task.cron_expr,
    "следующий " + (task.next_run_at ? formatTime(task.next_run_at) : "нет"),
    "за сегодня $" + Number(task.spent_today_usd || 0).toFixed(4) +
      " из $" + Number(task.spend_cap_usd || 0).toFixed(2),
    "последний: " + statusText(lastRun)
  ];
  item.append(element("p", "meta", metaParts.join(" · ")));
  if (task.next_runs && task.next_runs.length) {
    item.append(
      element(
        "p",
        "hint",
        "ближайшие: " + task.next_runs.map((slot) => formatTime(slot)).join(", ")
      )
    );
  }
  if (lastRun && lastRun.preview) {
    item.append(element("p", "hint", lastRun.preview));
  }
  const draft = drafts.get(task.id);
  const promptLabel = document.createElement("label");
  promptLabel.textContent = "Промпт";
  const promptEl = document.createElement("textarea");
  promptEl.rows = 2;
  promptEl.value = draft ? draft.prompt : task.prompt;
  promptLabel.append(promptEl);
  item.append(promptLabel);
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
  item.append(fields);
  const captureDraft = () => {
    storeDraft(task.id, draftSnapshot(promptEl, cronInput, spendInput, enabledInput));
  };
  item.addEventListener("input", captureDraft);
  item.addEventListener("change", captureDraft);
  const actions = element("div", "actions");
  const saveBtn = element("button", null, "Сохранить");
  saveBtn.type = "button";
  saveBtn.addEventListener("click", async () => {
    saveBtn.disabled = true;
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
      saveBtn.disabled = false;
    }
  });
  const runBtn = element("button", "secondary", "Запустить сейчас");
  runBtn.type = "button";
  runBtn.addEventListener("click", async () => {
    runBtn.disabled = true;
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
      runBtn.disabled = false;
    }
  });
  const historyBtn = element("button", "secondary", "История");
  historyBtn.type = "button";
  historyBtn.addEventListener("click", async () => {
    activeHistoryTaskId = task.id;
    renderRuns(task);
  });
  const deleteBtn = element("button", "danger", "Удалить");
  deleteBtn.type = "button";
  deleteBtn.addEventListener("click", async () => {
    if (!window.confirm("Удалить задачу #" + task.id + "? История запусков сохранится до истечения срока хранения.")) {
      return;
    }
    deleteBtn.disabled = true;
    try {
      await api("/api/scheduled-tasks/" + encodeURIComponent(task.id), {
        method: "DELETE"
      });
      if (activeHistoryTaskId === task.id) {
        activeHistoryTaskId = null;
        runsPanel.hidden = true;
      }
      drafts.delete(task.id);
      if (await refresh(true)) {
        setStatus("Задача #" + task.id + " удалена", false);
      }
    } catch (error) {
      reportError(error);
    } finally {
      deleteBtn.disabled = false;
    }
  });
  actions.append(saveBtn, runBtn, historyBtn, deleteBtn);
  item.append(actions);
  return item;
}

function renderTasks() {
  const rows = filteredTasks();
  emptyEl.hidden = rows.length > 0;
  if (!rows.length) {
    if (!tasks.length) {
      emptyEl.textContent = "Задач пока нет. Создайте первую задачу по расписанию.";
    } else if (searchQuery.trim()) {
      emptyEl.textContent = "Ничего не найдено по запросу «" + searchQuery.trim() + "».";
    } else {
      emptyEl.textContent = "Ничего не найдено по выбранному чату.";
    }
  }
  listEl.replaceChildren();
  for (const task of rows) {
    listEl.append(taskRow(task));
  }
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
    defaults = data.defaults;
    defaultsEl.textContent =
      "Минимальный интервал " + defaults.min_interval_minutes + " мин · до " +
      defaults.max_tasks_per_chat + " активных задач на чат · лимит $" +
      Number(defaults.task_spend_cap_usd).toFixed(2) + " на задачу и $" +
      Number(defaults.chat_spend_cap_usd).toFixed(2) + " на чат в день";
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
  });
  filterEl.addEventListener("change", () => {
    chatFilter = filterEl.value;
    renderTasks();
  });
  runsClose.addEventListener("click", () => {
    activeHistoryTaskId = null;
    runsPanel.hidden = true;
  });
  newSaveEl.addEventListener("click", async () => {
    const chatId = Number(newChatEl.value);
    if (!Number.isInteger(chatId) || chatId === 0) {
      reportError(new Error("выберите чат"));
      return;
    }
    newSaveEl.disabled = true;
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
      newSaveEl.disabled = false;
    }
  });
  return () => refresh(true);
}

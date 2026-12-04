"use strict";

const telegram = window.Telegram && window.Telegram.WebApp ? window.Telegram.WebApp : null;
if (telegram) {
  telegram.ready();
  telegram.expand();
}

export const initData = telegram ? telegram.initData : "";
export const telegramUser = telegram && telegram.initDataUnsafe ? telegram.initDataUnsafe.user : null;

const statusEl = document.getElementById("status");

export function setStatus(text, isError) {
  statusEl.textContent = text || "";
  statusEl.classList.toggle("error", Boolean(isError));
}

export function reportError(error) {
  setStatus(error && error.message ? error.message : String(error), true);
}

export async function api(path, options) {
  const request = Object.assign({}, options);
  request.headers = Object.assign(
    { Authorization: "tma " + initData },
    options && options.headers ? options.headers : {}
  );
  const response = await fetch(path, request);
  const text = await response.text();
  let body = null;
  if (text) {
    try {
      body = JSON.parse(text);
    } catch (error) {
      body = null;
    }
  }
  if (!response.ok) {
    const message = body && body.error ? body.error : "HTTP " + response.status;
    throw new Error(message);
  }
  return body;
}

export function send(path, method, body) {
  const options = { method: method, headers: { "Content-Type": "application/json" } };
  if (body !== undefined) {
    options.body = JSON.stringify(body);
  }
  return api(path, options);
}

export function button(label, className, onClick) {
  const element = document.createElement("button");
  element.type = "button";
  element.textContent = label;
  if (className) {
    element.className = className;
  }
  element.addEventListener("click", onClick);
  return element;
}

export function element(tag, className, text) {
  const node = document.createElement(tag);
  if (className) {
    node.className = className;
  }
  if (text !== undefined && text !== null) {
    node.textContent = text;
  }
  return node;
}

export function field(labelText, control) {
  const wrapper = document.createElement("label");
  wrapper.append(document.createTextNode(labelText + " "), control);
  return wrapper;
}

export function formatTime(seconds) {
  if (!seconds) {
    return "";
  }
  return new Date(seconds * 1000).toLocaleString("ru-RU", {
    dateStyle: "short",
    timeStyle: "short"
  });
}

export function displayValue(value) {
  if (value === null || value === undefined) {
    return "—";
  }
  if (Array.isArray(value)) {
    return value.join(", ");
  }
  return String(value);
}

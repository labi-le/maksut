"use strict";

const statusEl = document.getElementById("status");
const errorEl = document.getElementById("error");
const LOADING_TEXT = "Загрузка…";

let unauthorizedHandler = null;

export function setUnauthorizedHandler(handler) {
  unauthorizedHandler = handler;
}

export function setStatus(text, isError) {
  const message = text || "";
  if (isError) {
    statusEl.textContent = "";
    errorEl.textContent = message;
    return;
  }
  errorEl.textContent = "";
  statusEl.textContent = message;
}

let loadingToken = 0;

export function setLoading() {
  errorEl.textContent = "";
  statusEl.textContent = LOADING_TEXT;
  loadingToken += 1;
  return loadingToken;
}

export function clearLoading(token) {
  if (token === loadingToken && statusEl.textContent === LOADING_TEXT) {
    statusEl.textContent = "";
  }
}

export function restoreFocus(element, wasFocused) {
  if (
    wasFocused &&
    (document.activeElement === document.body || document.activeElement === document.documentElement)
  ) {
    element.focus();
  }
}

export function reportError(error) {
  setStatus(error && error.message ? error.message : String(error), true);
}

export async function api(path, options) {
  const request = Object.assign({}, options);
  request.credentials = "same-origin";
  request.headers = Object.assign(
    options && options.headers ? options.headers : {},
    { "Content-Type": "application/json" }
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
    const failure = new Error(message);
    failure.status = response.status;
    if (
      response.status === 401 &&
      unauthorizedHandler &&
      !path.startsWith("/api/auth")
    ) {
      unauthorizedHandler();
    }
    throw failure;
  }
  return body;
}

export function send(path, method, body) {
  const options = { method: method };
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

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
  if (error && error.unauthorizedHandled) {
    return;
  }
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
      failure.unauthorizedHandled = true;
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

export function pluralRu(count, forms) {
  const value = Math.abs(Math.trunc(Number(count) || 0));
  const mod10 = value % 10;
  const mod100 = value % 100;
  if (mod10 === 1 && mod100 !== 11) {
    return forms[0];
  }
  if (mod10 >= 2 && mod10 <= 4 && (mod100 < 12 || mod100 > 14)) {
    return forms[1];
  }
  return forms[2];
}

export function formatUsd(value) {
  const amount = Number(value);
  const safe = Number.isFinite(amount) ? amount : 0;
  const fixed = safe !== 0 && Math.abs(safe) < 0.01 ? safe.toFixed(4) : safe.toFixed(2);
  const trimmed = fixed.replace(/(\.\d*?)0+$/, "$1").replace(/\.$/, "");
  return "$" + trimmed;
}

export function announce(text) {
  statusEl.textContent = text ? String(text) : "";
}

function findById(scope, id) {
  if (scope instanceof Document) {
    return document.getElementById(id);
  }
  if (scope instanceof HTMLElement && scope.id === id) {
    return scope;
  }
  const direct = document.getElementById(id);
  if (direct && scope.contains(direct)) {
    return direct;
  }
  for (const node of scope.querySelectorAll("[id]")) {
    if (node.id === id) {
      return node;
    }
  }
  return null;
}

function nearestHeading(scope) {
  if (!(scope instanceof Element)) {
    return null;
  }
  const inside = scope.querySelector("h1, h2, h3, h4, h5, h6");
  if (inside) {
    return inside;
  }
  let node = scope;
  while (node && node !== document.body && node.parentElement) {
    let sibling = node.previousElementSibling;
    while (sibling) {
      if (/^H[1-6]$/.test(sibling.tagName)) {
        return sibling;
      }
      const nested = sibling.querySelector("h1, h2, h3, h4, h5, h6");
      if (nested) {
        return nested;
      }
      sibling = sibling.previousElementSibling;
    }
    node = node.parentElement;
  }
  return null;
}

function focusIfAvailable(target) {
  if (!(target instanceof HTMLElement) || target.matches(":disabled")) {
    return null;
  }
  target.focus({ preventScroll: true });
  return target;
}

export function focusById(container, selector) {
  const scope =
    container instanceof Element || container instanceof Document ? container : document;
  if (selector) {
    const raw = String(selector);
    const id = raw.startsWith("#") ? raw.slice(1) : raw;
    const direct = findById(scope, id);
    if (direct) {
      const focused = focusIfAvailable(direct);
      if (focused) {
        return focused;
      }
    }
    let queried = null;
    try {
      queried = scope.querySelector(raw);
    } catch (error) {
      queried = null;
    }
    if (queried) {
      const focused = focusIfAvailable(queried);
      if (focused) {
        return focused;
      }
    }
  }
  const heading = nearestHeading(scope);
  if (heading) {
    heading.tabIndex = -1;
    const focused = focusIfAvailable(heading);
    if (focused) {
      return focused;
    }
  }
  if (scope instanceof HTMLElement) {
    if (!scope.hasAttribute("tabindex")) {
      scope.tabIndex = -1;
    }
    return focusIfAvailable(scope);
  }
  return null;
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

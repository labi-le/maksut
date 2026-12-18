"use strict";

import { appendInlineText } from "./message-text.js";

const SWIPE_MIN_PX = 48;
const DRAG_MIN_PX = 4;
const CLOSE_SWIPE_PX = 72;
const SCALE_MIN = 1;
const SCALE_MAX = 4;
const SCALE_STEP = 0.5;

// One lazily created <dialog> serves every chat list: the panel replaces the
// message rows on each poll, so the overlay must live outside the list to
// survive a refresh mid-view.
let view = null;

function isVideoKind(kind) {
  return kind === "animation" || kind === "video" || kind === "video_note";
}

function isVideo(item) {
  if (typeof item.mime === "string" && item.mime.startsWith("video/")) {
    return true;
  }
  return isVideoKind(item.kind);
}

function actionButton(label, className) {
  const button = document.createElement("button");
  button.type = "button";
  button.className = className;
  button.textContent = label;
  return button;
}

function setBlocked(button, blocked) {
  if (blocked) {
    button.setAttribute("aria-disabled", "true");
  } else {
    button.removeAttribute("aria-disabled");
  }
}

function prefersReducedMotion() {
  return (
    typeof window.matchMedia === "function" &&
    window.matchMedia("(prefers-reduced-motion: reduce)").matches
  );
}

function buildView() {
  const dialog = document.createElement("dialog");
  dialog.className = "lightbox";
  dialog.setAttribute("aria-label", "Просмотр медиа");
  dialog.setAttribute("aria-describedby", "lightbox-caption");

  const counter = document.createElement("p");
  counter.className = "lightbox-counter";

  const zoomOut = actionButton("−", "lightbox-zoom");
  zoomOut.setAttribute("aria-label", "Мельче");
  const zoomIn = actionButton("+", "lightbox-zoom");
  zoomIn.setAttribute("aria-label", "Крупнее");
  const zoomGroup = document.createElement("div");
  zoomGroup.className = "lightbox-zoom-group";
  zoomGroup.append(zoomOut, zoomIn);

  const close = actionButton("×", "lightbox-close");
  close.setAttribute("aria-label", "Закрыть");
  const controls = document.createElement("div");
  controls.className = "lightbox-controls";
  controls.append(zoomGroup, close);

  const top = document.createElement("div");
  top.className = "lightbox-top";
  top.append(counter, controls);

  const stage = document.createElement("div");
  stage.className = "lightbox-stage";
  const media = document.createElement("div");
  media.className = "lightbox-media";
  const prev = actionButton("‹", "lightbox-nav lightbox-prev");
  prev.setAttribute("aria-label", "Назад");
  const next = actionButton("›", "lightbox-nav lightbox-next");
  next.setAttribute("aria-label", "Вперёд");
  stage.append(media, prev, next);

  const bar = document.createElement("div");
  bar.className = "lightbox-bar";
  const caption = document.createElement("p");
  caption.className = "lightbox-caption";
  caption.id = "lightbox-caption";
  bar.append(caption);
  bar.hidden = true;

  const live = document.createElement("p");
  live.className = "visually-hidden";
  live.setAttribute("aria-live", "polite");
  live.setAttribute("aria-atomic", "true");

  dialog.append(top, stage, bar, live);
  document.body.append(dialog);

  const state = {
    dialog,
    stage,
    media,
    counter,
    caption,
    bar,
    live,
    prev,
    next,
    zoomIn,
    zoomOut,
    zoomGroup,
    close,
    items: [],
    index: 0,
    current: null,
    pointer: null,
    suppressClick: false,
    opener: null,
    fallback: null,
    scale: SCALE_MIN,
    x: 0,
    y: 0
  };
  attachHandlers(state);
  return state;
}

function canZoom() {
  return Boolean(view && view.current && view.current.tagName === "IMG");
}

function applyTransform() {
  if (!canZoom()) {
    return;
  }
  const image = view.current;
  image.style.setProperty("--lightbox-scale", String(view.scale));
  image.style.setProperty("--lightbox-x", view.x + "px");
  image.style.setProperty("--lightbox-y", view.y + "px");
  setBlocked(view.zoomIn, view.scale >= SCALE_MAX);
  setBlocked(view.zoomOut, view.scale <= SCALE_MIN);
}

function clampPan() {
  if (!canZoom()) {
    return;
  }
  const image = view.current;
  const limitX = Math.max(0, (image.clientWidth * view.scale - view.stage.clientWidth) / 2);
  const limitY = Math.max(0, (image.clientHeight * view.scale - view.stage.clientHeight) / 2);
  view.x = Math.min(limitX, Math.max(-limitX, view.x));
  view.y = Math.min(limitY, Math.max(-limitY, view.y));
}

function zoom(delta) {
  if (!canZoom()) {
    return;
  }
  const scale = Math.min(
    SCALE_MAX,
    Math.max(SCALE_MIN, Math.round((view.scale + delta) * 2) / 2)
  );
  if (scale === view.scale) {
    return;
  }
  view.scale = scale;
  if (scale === SCALE_MIN) {
    view.x = 0;
    view.y = 0;
  }
  clampPan();
  applyTransform();
}

function toggleZoom() {
  if (!canZoom()) {
    return;
  }
  if (view.scale > SCALE_MIN) {
    view.scale = SCALE_MIN;
    view.x = 0;
    view.y = 0;
  } else {
    view.scale = 2;
  }
  clampPan();
  applyTransform();
}

function mediaError() {
  const message = document.createElement("p");
  message.className = "lightbox-error";
  message.textContent = "не удалось открыть медиа";
  return message;
}

function show(index) {
  view.index = index;
  const item = view.items[index];
  const video = isVideo(item);
  if (view.current && view.current.tagName === "VIDEO") {
    view.current.pause();
  }
  view.media.replaceChildren();
  view.media.removeAttribute("data-dragging");
  view.pointer = null;
  view.scale = SCALE_MIN;
  view.x = 0;
  view.y = 0;
  let node;
  if (video) {
    const loop =
      !prefersReducedMotion() &&
      (item.kind === "animation" || item.kind === "video_note");
    node = document.createElement("video");
    node.controls = true;
    node.playsInline = true;
    node.preload = "metadata";
    if (loop) {
      node.loop = true;
      node.autoplay = true;
      node.muted = true;
    }
  } else {
    node = document.createElement("img");
    node.alt = item.description ? item.description : "медиа";
  }
  node.addEventListener("error", () => {
    if (!view || view.current !== node) {
      return;
    }
    view.current = null;
    if (view.zoomGroup.contains(document.activeElement)) {
      view.close.focus({ preventScroll: true });
    }
    view.zoomGroup.hidden = true;
    view.media.replaceChildren(mediaError());
  });
  node.src = item.url;
  view.current = node;
  view.media.append(node);
  view.counter.textContent = index + 1 + " / " + view.items.length;
  view.counter.hidden = view.items.length < 2;
  view.live.textContent = "Элемент " + (index + 1) + " из " + view.items.length;
  const description = typeof item.description === "string" ? item.description : "";
  const hasDescription = description.trim() !== "";
  view.caption.replaceChildren();
  if (hasDescription) {
    appendInlineText(view.caption, description);
    view.dialog.setAttribute("aria-describedby", "lightbox-caption");
  } else {
    view.dialog.removeAttribute("aria-describedby");
  }
  view.bar.hidden = !hasDescription;
  setBlocked(view.prev, index === 0);
  setBlocked(view.next, index === view.items.length - 1);
  view.prev.hidden = view.items.length < 2;
  view.next.hidden = view.items.length < 2;
  if (video && view.zoomGroup.contains(document.activeElement)) {
    view.close.focus({ preventScroll: true });
  }
  view.zoomGroup.hidden = video;
  applyTransform();
}

function step(delta) {
  if (!view || view.items.length < 2) {
    return;
  }
  const index = view.index + delta;
  if (index < 0 || index >= view.items.length) {
    return;
  }
  show(index);
}

function reset() {
  if (!view) {
    return;
  }
  if (view.current && view.current.tagName === "VIDEO") {
    view.current.pause();
  }
  view.media.replaceChildren();
  view.media.removeAttribute("data-dragging");
  view.current = null;
  view.pointer = null;
  view.suppressClick = false;
  view.scale = SCALE_MIN;
  view.x = 0;
  view.y = 0;
  const opener = view.opener;
  const target =
    opener &&
    opener !== document.body &&
    opener !== document.documentElement &&
    opener.isConnected
      ? opener
      : view.fallback;
  view.opener = null;
  view.fallback = null;
  view.live.textContent = "";
  view.caption.replaceChildren();
  view.bar.hidden = true;
  if (target && target.isConnected) {
    target.focus({ preventScroll: true });
  }
}

function onPointerDown(event) {
  // A video owns pointer gestures: dragging its seek or volume control must
  // not turn into a swipe to the neighbouring item.
  if (!view || event.button !== 0 || event.target.tagName === "VIDEO") {
    return;
  }
  view.suppressClick = false;
  const dragging = view.scale > SCALE_MIN;
  view.pointer = {
    id: event.pointerId,
    x: event.clientX,
    y: event.clientY,
    baseX: view.x,
    baseY: view.y,
    dragging,
    moved: false
  };
  if (dragging) {
    view.stage.setPointerCapture(event.pointerId);
    view.media.setAttribute("data-dragging", "true");
  }
}

function onPointerMove(event) {
  const pointer = view && view.pointer;
  if (!pointer || pointer.id !== event.pointerId || !pointer.dragging) {
    return;
  }
  if (
    Math.abs(event.clientX - pointer.x) >= DRAG_MIN_PX ||
    Math.abs(event.clientY - pointer.y) >= DRAG_MIN_PX
  ) {
    pointer.moved = true;
  }
  view.x = pointer.baseX + (event.clientX - pointer.x);
  view.y = pointer.baseY + (event.clientY - pointer.y);
  clampPan();
  applyTransform();
}

function onPointerUp(event) {
  const pointer = view && view.pointer;
  if (!pointer || pointer.id !== event.pointerId) {
    return;
  }
  view.pointer = null;
  view.media.removeAttribute("data-dragging");
  if (pointer.dragging) {
    // The browser emits a click after the drag; without this it would hit the
    // letterbox or the captured stage and close the overlay mid-pan.
    view.suppressClick = pointer.moved;
    return;
  }
  const dx = event.clientX - pointer.x;
  const dy = event.clientY - pointer.y;
  if (Math.abs(dx) >= SWIPE_MIN_PX && Math.abs(dx) > Math.abs(dy)) {
    view.suppressClick = true;
    step(dx < 0 ? 1 : -1);
  } else if (dy >= CLOSE_SWIPE_PX && Math.abs(dy) > Math.abs(dx)) {
    view.suppressClick = true;
    view.dialog.close();
  }
}

function attachHandlers(state) {
  state.close.addEventListener("click", () => state.dialog.close());
  for (const nav of [state.prev, state.next]) {
    nav.addEventListener("pointerdown", (event) => event.stopPropagation());
    nav.addEventListener("dblclick", (event) => event.stopPropagation());
  }
  state.prev.addEventListener("click", (event) => {
    event.stopPropagation();
    state.suppressClick = false;
    step(-1);
  });
  state.next.addEventListener("click", (event) => {
    event.stopPropagation();
    state.suppressClick = false;
    step(1);
  });
  state.zoomIn.addEventListener("click", () => zoom(SCALE_STEP));
  state.zoomOut.addEventListener("click", () => zoom(-SCALE_STEP));
  state.stage.addEventListener("click", (event) => {
    if (state.suppressClick) {
      state.suppressClick = false;
      return;
    }
    if (event.target === state.stage || event.target === state.media) {
      state.dialog.close();
    }
  });
  state.stage.addEventListener("dblclick", (event) => {
    event.preventDefault();
    toggleZoom();
  });
  state.stage.addEventListener("wheel", (event) => {
    if (!canZoom()) {
      return;
    }
    event.preventDefault();
    zoom(event.deltaY < 0 ? SCALE_STEP : -SCALE_STEP);
  }, { passive: false });
  state.stage.addEventListener("pointerdown", onPointerDown);
  state.stage.addEventListener("pointermove", onPointerMove);
  state.stage.addEventListener("pointerup", onPointerUp);
  state.stage.addEventListener("pointercancel", () => {
    if (!view) {
      return;
    }
    view.pointer = null;
    view.media.removeAttribute("data-dragging");
  });
  state.dialog.addEventListener("keydown", (event) => {
    // Arrow keys seek a focused video; navigation stays on the buttons then.
    if (event.target.tagName === "VIDEO") {
      return;
    }
    if (event.key === "ArrowLeft") {
      step(-1);
      event.preventDefault();
    } else if (event.key === "ArrowRight") {
      step(1);
      event.preventDefault();
    } else if (event.key === "+" || event.key === "=") {
      zoom(SCALE_STEP);
      event.preventDefault();
    } else if (event.key === "-") {
      zoom(-SCALE_STEP);
      event.preventDefault();
    }
  });
  state.dialog.addEventListener("close", () => reset());
}

// A detached or hidden <video> keeps playing audio while the overlay shows
// another item, so silence the inline players the modal covers.
function pauseInlineVideos() {
  for (const inline of document.querySelectorAll("video,audio")) {
    if (!view.dialog.contains(inline)) {
      inline.pause();
    }
  }
}

export function openMediaLightbox(items, startIndex, fallback) {
  if (!Array.isArray(items) || items.length === 0) {
    return;
  }
  if (!view) {
    view = buildView();
  }
  const last = items.length - 1;
  const index = Math.min(Math.max(Number.isInteger(startIndex) ? startIndex : 0, 0), last);
  view.items = items;
  view.fallback = fallback && fallback.isConnected ? fallback : null;
  show(index);
  if (!view.dialog.open) {
    view.opener = document.activeElement;
    view.dialog.showModal();
  }
  pauseInlineVideos();
  view.close.focus();
}

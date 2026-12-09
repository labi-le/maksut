"use strict";

// The panel receives the stored model output verbatim: `chat_messages.text`
// keeps the markdown the reply was written in. Render the two constructs the
// chat relies on and leave every other character alone. DOM text nodes escape
// `<`, `>` and `&` by construction, so a description or a path cannot break the
// panel markup.
const LINK_SCHEME = /^https?:\/\//i;

export function appendInlineText(node, text) {
  const value = typeof text === "string" ? text : "";
  const pattern = /`([^`\n]+)`|\[([^\]\n]+)\]\(([^\s)]+)\)/g;
  let cursor = 0;
  let match = pattern.exec(value);
  while (match) {
    if (match.index > cursor) {
      node.append(document.createTextNode(value.slice(cursor, match.index)));
    }
    if (match[1] !== undefined) {
      const code = document.createElement("code");
      code.textContent = match[1];
      node.append(code);
    } else if (LINK_SCHEME.test(match[3])) {
      const link = document.createElement("a");
      link.href = match[3];
      link.target = "_blank";
      link.rel = "noopener noreferrer";
      link.textContent = match[2];
      node.append(link);
    } else {
      node.append(document.createTextNode(match[0]));
    }
    cursor = pattern.lastIndex;
    match = pattern.exec(value);
  }
  if (cursor < value.length) {
    node.append(document.createTextNode(value.slice(cursor)));
  }
  return node;
}

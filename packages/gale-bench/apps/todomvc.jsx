// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// The official TodoMVC components for React, driven without a user.

import { useReducer } from "react";
import { flushSync } from "react-dom";
import { createRoot } from "react-dom/client";
import { HashRouter, Route, Routes } from "react-router-dom";
import { App } from "todomvc/src/todo/app";
import { Header } from "todomvc/src/todo/components/header";
import { Main } from "todomvc/src/todo/components/main";
import { Footer } from "todomvc/src/todo/components/footer";
import { todoReducer } from "todomvc/src/todo/reducer";
import "todomvc-app-css/index.css";
import "todomvc-common/base.css";

// App with a starting list; the official one always starts empty.
function FullApp({ todos: start }) {
  const [todos, dispatch] = useReducer(todoReducer, start);
  return (
    <>
      <Header dispatch={dispatch} />
      <Main todos={todos} dispatch={dispatch} />
      <Footer todos={todos} dispatch={dispatch} />
    </>
  );
}
function mount(element) {
  const root = createRoot(document.getElementById("root"));
  flushSync(() =>
    root.render(
      <HashRouter>
        <Routes>
          <Route path="*" element={element} />
        </Routes>
      </HashRouter>,
    ),
  );
}
// The same text everywhere: attributes in name order, live form state, text.
function serialize(node) {
  if (node.nodeType === 3) return "#" + node.data;
  let out = "<" + node.localName;
  for (const name of Array.from(node.getAttributeNames()).sort())
    out += " " + name + "=" + JSON.stringify(node.getAttribute(name));
  if (node.localName === "input")
    out +=
      node.type === "checkbox"
        ? " :checked=" + node.checked
        : " :value=" + JSON.stringify(node.value);
  out += ">";
  for (let child = node.firstChild; child; child = child.nextSibling) out += serialize(child);
  return out + "</>";
}
// The learning visit types other todos than the measured one.
let title = (i) => `Buy item number ${i}`;
globalThis.__bench = {
  words(text) {
    title = (i) => `${text} ${i}`;
    return 0;
  },
  empty() {
    mount(<App />);
    return 0;
  },
  full(n) {
    const todos = [];
    for (let i = 0; i < n; i++) todos.push({ id: "todo-" + i, title: title(i), completed: false });
    mount(<FullApp todos={todos} />);
    return n;
  },
  // flushSync makes React render before the event call returns, so each step is one script.
  add(n) {
    const input = document.querySelector(".new-todo");
    for (let i = 0; i < n; i++) {
      input.value = title(i);
      flushSync(() =>
        input.dispatchEvent(
          new KeyboardEvent("keydown", {
            key: "Enter",
            code: "Enter",
            keyCode: 13,
            which: 13,
            bubbles: true,
            cancelable: true,
          }),
        ),
      );
    }
    return n;
  },
  toggle() {
    flushSync(() => document.querySelector(".toggle-all").click());
    return 1;
  },
  clear() {
    flushSync(() => document.querySelector(".clear-completed").click());
    return 1;
  },
  check() {
    const text = serialize(document.getElementById("root"));
    let hash = 5381;
    for (let i = 0; i < text.length; i++) hash = (Math.imul(hash, 33) ^ text.charCodeAt(i)) | 0;
    return (hash >>> 0).toString(16) + ":" + text.length;
  },
};

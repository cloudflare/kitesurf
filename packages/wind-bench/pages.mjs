// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// The page benchmarks: prebuilt Speedometer 3 apps, served to the engine from this process.

import { existsSync, readFileSync, statSync } from "node:fs";
import { createServer } from "node:http";
import { extname, join, resolve, sep } from "node:path";

const todo = (path, input = ".new-todo") => ({
  path: `suites/todomvc/${path}/dist/index.html`,
  ready: `!!document.querySelector(${JSON.stringify(input)})`,
  work: `(() => {
    for (let i = 0; i < 25; i++) {
      const input = document.querySelector(${JSON.stringify(input)});
      input.value = "Something to do " + i;
      input.dispatchEvent(new Event("input", { bubbles: true }));
      input.dispatchEvent(new Event("change", { bubbles: true }));
      for (const type of ["keydown", "keypress", "keyup"]) {
        const init = { bubbles: true, cancelable: true, key: "Enter", keyCode: 13, which: 13 };
        input.dispatchEvent(new KeyboardEvent(type, init));
      }
    }
  })()`,
  done: `document.querySelectorAll(".todo-list li").length >= 25`,
});
const click = (...ids) => ids.map((id) => `document.querySelector("#${id}").click();`).join("\n");
const app = (path, ready, work, done = "true") => ({
  path: "suites/" + path,
  ready: `!!document.querySelector(${JSON.stringify(ready)})`,
  work: `(() => { ${work} })()`,
  done,
});
const news = (path) =>
  app(
    `newssite/${path}/dist/index.html`,
    "#navbar-dropdown-toggle",
    `for (let i = 0; i < 50; i++) {
      document.querySelector("#navbar-dropdown-toggle").click();
      document.body.getBoundingClientRect();
    }
    ${click("navbar-navlist-us-link")}`,
    `location.hash.includes("us") || location.pathname.endsWith("us")`,
  );
const editor = (path) =>
  app(`editors/dist/${path}.html`, "#create", click("create", "long", "layout", "highlight"));

/** What each page loads, and the expressions that tell when it is ready and when work is done.
 * The work is a part of what Speedometer does with the same page. */
export const PAGES = {
  "todo-es5": todo("vanilla-examples/javascript-es5"),
  "todo-es6": todo("vanilla-examples/javascript-es6-webpack"),
  "todo-react": todo("architecture-examples/react"),
  "todo-react-redux": todo("architecture-examples/react-redux"),
  "todo-preact": todo("architecture-examples/preact"),
  "todo-vue": todo("architecture-examples/vue"),
  "todo-angular": todo("architecture-examples/angular"),
  "todo-svelte": todo("architecture-examples/svelte"),
  "todo-jquery": todo("architecture-examples/jquery"),
  "todo-backbone": todo("architecture-examples/backbone"),
  "news-next": news("news-next"),
  "news-nuxt": news("news-nuxt"),
  codemirror: editor("codemirror"),
  tiptap: editor("tiptap"),
  plot: app(
    "charts/dist/observable-plot.html",
    "#prepare",
    click("prepare", "reset", "add-stacked-chart-button", "reset", "add-dotted-chart-button"),
    `document.querySelectorAll("svg").length > 0`,
  ),
  chartjs: app(
    "charts/dist/chartjs.html",
    "#prepare",
    click("prepare", "add-scatter-chart-button", "open-tooltip"),
    `document.querySelectorAll("canvas").length > 0`,
  ),
  stockcharts: app(
    "react-stockcharts/build/index.html?type=svg",
    "#render",
    click("render"),
    `!!document.querySelector(".react-stockcharts-crosshair-cursor")`,
  ),
};

const TYPES = {
  ".html": "text/html; charset=utf-8",
  ".js": "text/javascript; charset=utf-8",
  ".mjs": "text/javascript; charset=utf-8",
  ".css": "text/css; charset=utf-8",
  ".json": "application/json",
  ".svg": "image/svg+xml",
  ".png": "image/png",
  ".woff2": "font/woff2",
};

/** Lets a small loader insert the scripts, as tag managers and chunk loaders do. The engine cannot
 * find them before the page runs, so they run in Wind instead of V8.
 * @param {string} html
 * @returns {string} */
export function insertScripts(html) {
  const scripts = [];
  const runs = /^(module|text\/javascript|application\/javascript)?$/i;
  const markup = html.replace(
    /<script\b([^>]*)>([\s\S]*?)<\/script>/gi,
    (tag, attributes, text) => {
      const read = (name) => attributes.match(new RegExp(`\\b${name}=["']?([^"'\\s>]+)`, "i"))?.[1];
      if (!runs.test(read("type") ?? "")) return tag;
      if (/\bnomodule\b/i.test(attributes)) return "";
      scripts.push({ src: read("src"), type: read("type"), text });
      return "";
    },
  );
  const list = Buffer.from(JSON.stringify(scripts)).toString("base64");
  const loader = `<script>addEventListener("DOMContentLoaded", async () => {
    const bytes = Uint8Array.from(atob("${list}"), (c) => c.charCodeAt(0));
    for (const { src, type, text } of JSON.parse(new TextDecoder().decode(bytes))) {
      const script = document.createElement("script");
      if (type) script.type = type;
      if (!src) script.text = text;
      const loaded = src && new Promise((done) => (script.onload = script.onerror = done));
      if (src) script.src = src;
      document.body.append(script);
      await loaded;
    }
    globalThis.__inserted = true;
  });</script>`;
  const unannounced = markup.replace(
    /<link\b[^>]*\brel=["']?(modulepreload|preload)\b[^>]*>/gi,
    "",
  );
  return unannounced.replace(/<\/body>|$/i, (end) => loader + end);
}

/** @param {string} root the Speedometer checkout
 * @returns {Promise<import("node:http").Server>} listening on a free local port */
export async function servePages(root) {
  const base = resolve(root);
  const server = createServer((request, response) => {
    const url = new URL(request.url, "http://localhost");
    const file = resolve(join(base, decodeURIComponent(url.pathname)));
    if (!file.startsWith(base + sep) || !existsSync(file) || !statSync(file).isFile()) {
      response.writeHead(404).end();
      return;
    }
    let body = readFileSync(file);
    if (url.searchParams.has("insert")) body = insertScripts(body.toString());
    const type = TYPES[extname(file)] ?? "application/octet-stream";
    response.writeHead(200, { "content-type": type }).end(body);
  });
  await new Promise((done) => server.listen(0, "127.0.0.1", done));
  return server;
}

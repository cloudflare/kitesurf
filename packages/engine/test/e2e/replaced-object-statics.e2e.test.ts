// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";

const OBJECT_STATICS = [
  "getOwnPropertyDescriptor",
  "getOwnPropertyDescriptors",
  "getOwnPropertyNames",
  "getOwnPropertySymbols",
  "defineProperty",
  "defineProperties",
  "getPrototypeOf",
  "setPrototypeOf",
  "create",
  "keys",
  "values",
  "entries",
  "assign",
  "freeze",
  "isFrozen",
  "isExtensible",
  "preventExtensions",
  "seal",
  "hasOwn",
  "is",
  "fromEntries",
];

const REFLECT_STATICS = [
  "apply",
  "construct",
  "get",
  "set",
  "has",
  "ownKeys",
  "defineProperty",
  "deleteProperty",
  "getOwnPropertyDescriptor",
  "getPrototypeOf",
  "setPrototypeOf",
  "isExtensible",
  "preventExtensions",
];

const PROBE = `function probe(which) {
  var out = [];
  var box = document.getElementById("named" + which);
  var host = document.getElementById("host" + which);
  out.push(window["named" + which] === box);
  out.push(box.tagName, box.id, box.className, box.textContent);
  var nodes = host.childNodes;
  out.push(nodes.length, nodes[0].nodeName, nodes[1].nodeName, nodes[2].nodeName);
  out.push(box.dataset.kind);
  box.dataset.extra = "7";
  out.push(box.dataset.extra, box.getAttribute("data-extra"));
  out.push(box.style.color);
  box.style.color = "green";
  out.push(box.style.color);
  out.push(box.attributes.length, box.attributes.getNamedItem("data-kind").value);
  var events = [];
  host.addEventListener("ping", function (event) {
    events.push(event.type, event.target === host, event.currentTarget === host);
  });
  host.dispatchEvent(new Event("ping", { bubbles: true }));
  out.push(events.join("/"));
  var added = document.createElement("i");
  added.id = "added";
  added.textContent = "added";
  host.appendChild(added);
  out.push(
    host.childNodes.length,
    host.lastChild === added,
    added.parentNode === host,
    added.textContent,
  );
  return out.join("|");
}`;

const MARKUP = `
<p id="namedPage" class="box" data-kind="demo" style="color: red">named</p>
<div id="hostPage"><span>one</span><!--c--><b>two</b></div>
<p id="namedEval" class="box" data-kind="demo" style="color: red">named</p>
<div id="hostEval"><span>one</span><!--c--><b>two</b></div>`;

function expected(which: string) {
  return [
    "true",
    "P",
    "named" + which,
    "box",
    "named",
    "3",
    "SPAN",
    "#comment",
    "B",
    "demo",
    "7",
    "7",
    "red",
    "green",
    "5",
    "demo",
    "ping/true/true",
    "4",
    "true",
    "true",
    "added",
  ].join("|");
}

const CASES = [
  ...OBJECT_STATICS.map((method) => [
    `Object.${method}`,
    `Object.${method} = function () { throw new Error("replaced"); };`,
  ]),
  ...REFLECT_STATICS.map((method) => [
    `Reflect.${method}`,
    `Reflect.${method} = function () { throw new Error("replaced"); };`,
  ]),
  ["Object", "Object = null;"],
  ["Reflect", "Reflect = null;"],
];

for (const [label, setup] of CASES) {
  test(`a page that replaces ${label} still reads and changes the DOM`, async ({ page }) => {
    await setContent(
      page,
      `<!doctype html>${MARKUP}<script>
        ${setup}
        ${PROBE}
        window.__pageResult = probe("Page");
      </script>`,
    );
    expect(await page.evaluate("window.__pageResult")).toBe(expected("Page"));
    expect(await page.evaluate(`(${PROBE})("Eval")`)).toBe(expected("Eval"));
  }, 60_000);
}

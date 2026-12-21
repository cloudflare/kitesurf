// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import type { Page } from "@cloudflare/puppeteer";
import { expect, test } from "./harness";
import { setContent } from "./set-content";

const BODY = `<div id="root">
  <p id="p1" class="k"></p>
  <template id="t"><p id="tp" class="k"><b id="tb"></b></p></template>
  <svg id="svg"><linearGradient id="grad"></linearGradient><a id="svg-a"></a>
    <foreignObject id="fo"><div id="fo-div" class="k"></div></foreignObject></svg>
  <x:y id="parsed-colon"></x:y>
  <p id="p2" class="k"></p>
</div>
<div id="host"><p id="light"></p></div>`;

// Runs `script` as page code on V8, where querySelector is the DOM shim's. Runtime.evaluate would
// run it on Boa, whose fast path answers querySelector without the shim.
async function runOnPage(page: Page, script: string): Promise<unknown> {
  await setContent(
    page,
    `<!doctype html><body>${BODY}<script>
      window.result = JSON.stringify((() => {
        const HTML = "http://www.w3.org/1999/xhtml", SVG = "http://www.w3.org/2000/svg";
        const root = document.getElementById("root");
        const ids = (list) => Array.from(list, (node) => node.id);
        ${script}
      })());
    </script></body>`,
  );
  return JSON.parse(String(await page.evaluate("window.result")));
}

test("querySelector is the first of querySelectorAll in every kind of root", async ({ page }) => {
  const result = await runOnPage(
    page,
    `
    const markup = root.outerHTML;
    const shadow = document.getElementById("host").attachShadow({ mode: "open" });
    shadow.innerHTML = '<div><p id="inner" class="k"></p></div>';
    const fragment = document.createDocumentFragment();
    fragment.append(root.cloneNode(true));
    const detached = document.createElement("section");
    detached.innerHTML = markup;
    const created = document.implementation.createHTMLDocument("");
    created.body.innerHTML = markup;
    const parsed = new DOMParser().parseFromString(markup, "text/html");
    const roots = {
      document, root, shadow, fragment, detached, created, parsed, parsedBody: parsed.body,
      content: document.getElementById("t").content, leaf: document.getElementById("p1"),
    };
    const selectors = ["p", ".k", "p.k", "#p2", "#tb", ":scope > p", "b, p", "div p", ".none",
      "p::before"];
    const wrong = [];
    const errors = new Set();
    for (const [name, scope] of Object.entries(roots)) {
      for (const selector of selectors) {
        const first = scope.querySelector(selector);
        const all = scope.querySelectorAll(selector);
        if (first !== (all[0] ?? null)) wrong.push(name + " " + selector);
      }
      for (const invalid of ["p[", ""]) {
        try {
          scope.querySelector(invalid);
          wrong.push(name + " accepted " + JSON.stringify(invalid));
        } catch (error) {
          errors.add(error.name);
        }
      }
    }
    return {
      wrong,
      errors: [...errors],
      found: [document, shadow, fragment, detached, created].map((r) => r.querySelector("p").id),
    };`,
  );
  expect(result).toEqual({
    wrong: [],
    errors: ["SyntaxError"],
    found: ["p1", "inner", "p1", "p1", "p1"],
  });
}, 60_000);

test("getElementsByTagName and NS agree with a scan of every element", async ({ page }) => {
  const result = await runOnPage(
    page,
    `
    const add = (node, id) => { node.id = id; root.append(node); };
    add(document.createElementNS(SVG, "svg:rect"), "svg-prefixed");
    add(document.createElementNS(SVG, "rect"), "svg-rect");
    add(document.createElementNS(HTML, "DIV"), "html-upper");
    add(document.createElementNS(HTML, "h:p"), "html-prefixed");
    add(document.createElementNS("urn:x", "Foo"), "custom-upper");
    add(document.createElementNS("urn:x", "foo"), "custom-lower");
    add(document.createElementNS("urn:x", "x:foo"), "custom-prefixed");
    add(document.createElement("a:b"), "created-colon");
    add(document.createElement("\\u212a"), "kelvin");
    const xhtml = document.implementation.createDocument(HTML, "html");
    add(xhtml.createElement("Bar"), "xhtml-upper");
    add(xhtml.createElement("Bar").cloneNode(false), "xhtml-clone");

    const created = document.implementation.createHTMLDocument("");
    created.body.append(root.cloneNode(true));
    const roots = {
      document, root, svg: document.getElementById("svg"), detached: root.cloneNode(true), created,
    };
    const names = ["div", "DIV", "Div", "p", "P", "h:p", "rect", "svg:rect", "linearGradient",
      "lineargradient", "LINEARGRADIENT", "foo", "Foo", "FOO", "x:foo", "bar", "Bar", "a:b", "b",
      "k", "\\u212a", "x:y", "y", "*", "", "1", "-x", "b,p", "p.k", "div p", " p"];
    const lower = (name) => name.replace(/[A-Z]/g, (c) => c.toLowerCase());
    const qualified = (el) => (el.prefix === null ? "" : el.prefix + ":") + el.localName;
    const wrong = [];
    const check = (label, list, want) => {
      const got = Array.from(list);
      const same = got.length === want.length && got.every((el, i) => el === want[i]);
      if (!same) wrong.push(label + ": " + ids(got) + " instead of " + ids(want));
    };
    for (const [where, scope] of Object.entries(roots)) {
      const every = Array.from(scope.querySelectorAll("*"));
      for (const name of names) {
        const byName = every.filter((el) => name === "*" ||
          qualified(el) === (el.namespaceURI === HTML ? lower(name) : name));
        check(where + " " + name, scope.getElementsByTagName(name), byName);
        for (const ns of ["*", HTML, SVG, "urn:x", ""]) {
          const byLocal = every.filter((el) => (ns === "*" || el.namespaceURI === (ns || null)) &&
            (name === "*" || el.localName === name));
          check(where + " {" + ns + "}" + name, scope.getElementsByTagNameNS(ns, name), byLocal);
        }
      }
    }
    return {
      wrong,
      rect: ids(root.getElementsByTagName("rect")),
      localRect: ids(root.getElementsByTagNameNS("*", "rect")),
      gradient: ids(root.getElementsByTagName("linearGradient")),
      upperDiv: ids(root.getElementsByTagName("DIV")),
      localUpperDiv: ids(root.getElementsByTagNameNS(HTML, "DIV")),
      localBar: ids(root.getElementsByTagNameNS(HTML, "Bar")),
    };`,
  );
  expect(result).toEqual({
    wrong: [],
    rect: ["svg-rect"],
    localRect: ["svg-prefixed", "svg-rect"],
    gradient: ["grad"],
    upperDiv: ["fo-div"],
    localUpperDiv: ["html-upper"],
    localBar: ["xhtml-upper", "xhtml-clone"],
  });
}, 60_000);

test("tag and class collections stay live and keep wrapper identity", async ({ page }) => {
  const result = await runOnPage(
    page,
    `
    const xml = document.implementation.createDocument(null, "r");
    const host = document.createElement("section");
    const lists = {
      tag: host.getElementsByTagName("i"),
      upper: host.getElementsByTagName("I"),
      ns: host.getElementsByTagNameNS("*", "i"),
      className: host.getElementsByClassName("k"),
      xml: xml.getElementsByTagNameNS("*", "rect"),
    };
    const lengths = () => Object.values(lists).map((list) => list.length);
    const steps = [lengths()];
    const added = document.createElement("i");
    host.append(added);
    steps.push(lengths());
    added.className = "k";
    xml.documentElement.innerHTML = "<svg:rect xmlns:svg='" + SVG + "'/>";
    steps.push(lengths());
    const same = [lists.tag[0], lists.upper[0], lists.ns[0], lists.className[0],
      host.querySelector("i")].every((node) => node === added);
    const tagAfterXml = host.getElementsByTagName("i")[0] === added;
    added.remove();
    steps.push(lengths());
    return { steps, same, tagAfterXml, type: lists.tag instanceof HTMLCollection };`,
  );
  expect(result).toEqual({
    steps: [
      [0, 0, 0, 0, 0],
      [1, 1, 1, 0, 0],
      [1, 1, 1, 1, 1],
      [0, 0, 0, 0, 1],
    ],
    same: true,
    tagAfterXml: true,
    type: true,
  });
}, 60_000);

test("a prefixed element adopted from a parsed document keeps its local name", async ({ page }) => {
  const result = await runOnPage(
    page,
    `
    const parsed = new DOMParser().parseFromString("<p></p>", "text/html");
    const foreign = parsed.createElementNS(SVG, "svg:rect");
    root.appendChild(foreign);
    return {
      attached: Array.from(root.querySelectorAll("*")).includes(foreign),
      found: root.getElementsByTagNameNS("*", "rect")[0] === foreign,
    };`,
  );
  expect(result).toEqual({ attached: true, found: true });
}, 60_000);

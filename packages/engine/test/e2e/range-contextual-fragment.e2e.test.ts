// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import type { Page } from "@cloudflare/puppeteer";

import { expect, test } from "./harness";
import { setContent } from "./set-content";
import { readJsonReport } from "./eval-report";

const html = `<table><tbody id=tb></tbody></table><div id=d>text</div><template id=tpl></template><svg id=sv></svg><script>
  (function () {
    function fragmentAt(node, markup) {
      var r = document.createRange();
      r.setStart(node, 0);
      return r.createContextualFragment(markup);
    }
    function firstName(fragment) {
      return fragment.firstChild ? fragment.firstChild.nodeName : null;
    }
    var out = {};
    // A <template> start parses in template context and keeps its nodes,
    // including the row a <div> context would drop.
    var tpl = document.getElementById("tpl");
    var tplFrag = fragmentAt(tpl, "<b>x</b>");
    out.template = [tplFrag.childNodes.length, firstName(tplFrag),
      firstName(fragmentAt(tpl, "<tr><td>x</td></tr>"))];
    // A custom element start must not construct a second instance.
    var constructed = 0;
    customElements.define("x-probe", class extends HTMLElement {
      constructor() { super(); constructed++; }
    });
    var probe = document.body.appendChild(document.createElement("x-probe"));
    var created = constructed;
    var ceFrag = fragmentAt(probe, "<i>c</i>");
    out.customElement = [created, constructed, firstName(ceFrag)];
    // Page replacements of the document factories, the innerHTML setter and
    // the methods innerHTML uses to stamp IDs must not see the
    // engine-internal parse.
    var tb = document.getElementById("tb");
    var hooked = [];
    function hookMethod(obj, name) {
      var owner = obj;
      while (owner && !Object.prototype.hasOwnProperty.call(owner, name)) {
        owner = Object.getPrototypeOf(owner);
      }
      var orig = owner[name];
      owner[name] = function () {
        hooked.push(name);
        return orig.apply(this, arguments);
      };
      return function () { owner[name] = orig; };
    }
    var unhooks = [
      hookMethod(document.createDocumentFragment(), "querySelectorAll"),
      hookMethod(document.body, "getAttribute"),
      hookMethod(document, "getElementById"),
    ];
    var origCreateElementNS = document.createElementNS;
    var origCreateFragment = document.createDocumentFragment;
    var innerHTMLDesc = Object.getOwnPropertyDescriptor(Element.prototype, "innerHTML");
    document.createElementNS = function () {
      hooked.push("createElementNS");
      return origCreateElementNS.apply(this, arguments);
    };
    document.createDocumentFragment = function () {
      hooked.push("createDocumentFragment");
      return origCreateFragment.apply(this, arguments);
    };
    Object.defineProperty(Element.prototype, "innerHTML", {
      configurable: true,
      get: innerHTMLDesc.get,
      set: function (v) { hooked.push("innerHTML"); innerHTMLDesc.set.call(this, v); },
    });
    try {
      out.hooks = [hooked, firstName(fragmentAt(tb, "<tr id=hk><td>h</td></tr>"))];
    } finally {
      unhooks.forEach(function (unhook) { unhook(); });
      document.createElementNS = origCreateElementNS;
      document.createDocumentFragment = origCreateFragment;
      Object.defineProperty(Element.prototype, "innerHTML", innerHTMLDesc);
    }
    // An ID in the parsed markup names the element once it is inserted.
    var idFrag = fragmentAt(document.body, "<p id=cfp>x</p>");
    var idTarget = idFrag.firstChild;
    document.body.appendChild(idFrag);
    out.namedGlobal = window.cfp === idTarget;
    // usvg turns svg <text> into outlines, so a parse that can create one
    // asks for the full fonts, as innerHTML does. Expose the parser so the
    // test can watch the upgrade the parse demands.
    globalThis.__cfFragAt = fragmentAt;
    // A <tbody> context keeps the <tr>; a <div> context drops the row
    // and cell tags and keeps only their text.
    out.tbody = fragmentAt(document.getElementById("tb"), "<tr><td>x</td></tr>").firstChild.nodeName;
    out.div = fragmentAt(document.getElementById("d"), "<tr><td>x</td></tr>").firstChild.nodeName;
    // Text starts use their parent; the document and <html> use <body>.
    out.text = fragmentAt(document.getElementById("d").firstChild, "<b>t</b>").firstChild.nodeName;
    out.documentStart = fragmentAt(document, "<p>a</p>").firstChild.nodeName;
    out.htmlStart = fragmentAt(document.documentElement, "<p>a</p>").firstChild.nodeName;
    var frag = fragmentAt(document.body, "<i>1</i>2");
    out.shape = [frag instanceof DocumentFragment, frag.ownerDocument === document,
      frag.childNodes.length, Range.prototype.createContextualFragment.length];
    out.nullMarkup = fragmentAt(document.body, null).textContent;
    document.body.appendChild(fragmentAt(document.body, "<script>window.__fragRan = 1<\\/script>"));
    var div = document.createElement("div");
    div.innerHTML = "<script>window.__innerRan = 1<\\/script>";
    document.body.appendChild(div);
    setTimeout(function () {
      out.scripts = [window.__fragRan === 1, window.__innerRan === undefined];
      globalThis.__cfReport = JSON.stringify(out);
    }, 50);
  })();
</script>`;

test("Range.createContextualFragment parses in context", async ({ page, cdpSession, browser }) => {
  await setContent(page, html, { waitUntil: "load" });
  await page.waitForFunction("typeof globalThis.__cfReport === 'string'");
  expect(await readJsonReport(cdpSession, "globalThis.__cfReport")).toEqual({
    template: [1, "B", "TR"],
    customElement: [1, 1, "I"],
    hooks: [[], "TR"],
    namedGlobal: true,
    tbody: "TR",
    div: "#text",
    text: "B",
    documentStart: "P",
    htmlStart: "P",
    shape: [true, true, 2, 1],
    nullMarkup: "null",
    scripts: [true, true],
  });

  // Parsing markup that can create svg <text> upgrades the page to full fonts; plain markup
  // does not. The upgrade is visible as the font loader's console log.
  const watchUpgrades = (target: Page): string[] => {
    const upgrades: string[] = [];
    target.on("console", (message) => {
      const text = message.text();
      if (text.includes("[kitesurf-fonts] upgraded")) upgrades.push(text);
    });
    return upgrades;
  };
  const settle = () => new Promise((resolve) => setTimeout(resolve, 300));

  const upgrades = watchUpgrades(page);
  await page.evaluate('globalThis.__cfFragAt(document.body, "<p>no svg text</p>")');
  await settle();
  expect(upgrades, "plain markup does not demand full fonts").toEqual([]);
  await page.evaluate(
    'globalThis.__cfFragAt(document.body, "<svg><text x=0 y=10>Hi</text></svg>")',
  );
  await expect.poll(() => upgrades.length, { timeout: 10_000 }).toBeGreaterThan(0);

  const second = await browser.newPage();
  try {
    await setContent(second, html, { waitUntil: "load" });
    await second.waitForFunction("typeof globalThis.__cfReport === 'string'");
    const secondUpgrades = watchUpgrades(second);
    await second.evaluate(
      'globalThis.__cfFragAt(document.getElementById("sv"), "<text x=0 y=10>Hi</text>")',
    );
    await expect.poll(() => secondUpgrades.length, { timeout: 10_000 }).toBeGreaterThan(0);
  } finally {
    await second.close();
  }
}, 60_000);

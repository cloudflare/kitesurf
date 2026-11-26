// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";

// https://webidl.spec.whatwg.org/#interface-object
const interfaceNames = [
  "Event",
  "CustomEvent",
  "EventTarget",
  "AbortController",
  "AbortSignal",
  "Node",
  "Document",
  "DOMImplementation",
  "DocumentFragment",
  "ProcessingInstruction",
  "DocumentType",
  "Element",
  "Attr",
  "CharacterData",
  "Text",
  "Comment",
  "NodeIterator",
  "TreeWalker",
  "NodeFilter",
  "NodeList",
  "HTMLCollection",
  "DOMTokenList",
];

// Window's event methods are EventTarget.prototype's, so a call with another receiver targets
// that receiver and a nullish receiver is the window.
// https://dom.spec.whatwg.org/#interface-eventtarget
test("window publishes EventTarget.prototype's event methods", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><title>t</title><body><script>
      const bodyEvent = "custom-body-event";
      const windowEvent = "custom-window-event";
      let bodyThis;
      let windowThis;
      window.addEventListener.call(document.body, bodyEvent, function () { bodyThis = this; });
      document.body.dispatchEvent(new CustomEvent(bodyEvent, { bubbles: true }));
      window.addEventListener.call(null, windowEvent, function () { windowThis = this; });
      document.body.dispatchEvent(new CustomEvent(windowEvent, { bubbles: true }));
      window.__res = JSON.stringify({
        inherited: [
          window.addEventListener === EventTarget.prototype.addEventListener,
          window.removeEventListener === EventTarget.prototype.removeEventListener,
          window.dispatchEvent === EventTarget.prototype.dispatchEvent,
        ],
        bodyReceiver: bodyThis === document.body,
        nullishReceiver: windowThis === window,
      });
    </script></body>`,
  );

  const json = await page.evaluate("window.__res");

  expect(JSON.parse(String(json))).toEqual({
    inherited: [true, true, true],
    bodyReceiver: true,
    nullishReceiver: true,
  });
}, 120_000);

// Negative control: a native EventTarget receiver keeps workerd's listener store, both when
// the page calls its own method and when it borrows the bridged prototype method.
test("native EventTarget receivers still register and fire", async ({ page }) => {
  await setContent(page, "<!doctype html><title>t</title>");

  const json = await page.evaluate(`JSON.stringify((() => {
    const controller = new AbortController();
    const calls = [];
    controller.signal.addEventListener("abort", function () { calls.push("direct"); });
    EventTarget.prototype.addEventListener.call(controller.signal, "abort", function () {
      calls.push("borrowed");
    });
    controller.abort();
    return calls;
  })())`);

  expect(JSON.parse(String(json))).toEqual(["direct", "borrowed"]);
}, 120_000);

test("interface objects are not enumerable on the window", async ({ page }) => {
  await setContent(page, "<!doctype html><title>t</title>");

  const json = await page.evaluate(`JSON.stringify((() => {
    const interfaces = ${JSON.stringify(interfaceNames)};
    const seen = [];
    for (const name in window) {
      if (interfaces.indexOf(name) !== -1) seen.push(name);
    }
    return seen;
  })())`);

  expect(JSON.parse(String(json))).toEqual([]);
}, 120_000);

// The window owns each interface object, so deleting one removes it instead of revealing a
// shim global underneath. Fresh page because the deletions must not reach any other test.
test("deleting an interface object from the window removes it", async ({ page }) => {
  await setContent(page, "<!doctype html><title>t</title>");

  const json = await page.evaluate(`JSON.stringify((() => {
    const interfaces = ${JSON.stringify(interfaceNames)};
    return interfaces.map((name) => {
      const existed = !!window[name];
      const deleted = delete window[name];
      return { name, existed, deleted, gone: window[name] === undefined };
    });
  })())`);

  const report = JSON.parse(String(json)) as {
    name: string;
    existed: boolean;
    deleted: boolean;
    gone: boolean;
  }[];
  expect(report).toHaveLength(interfaceNames.length);
  expect(report.filter((entry) => !entry.existed || !entry.deleted || !entry.gone)).toEqual([]);
}, 120_000);

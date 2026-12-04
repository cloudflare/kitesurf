// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import type { CDPSession } from "@cloudflare/puppeteer";

import { expect, test } from "./harness";
import { setContent } from "./set-content";

const ANSWER_MS = 10_000;

// core-js 3's web.queue-microtask over internals/microtask, as storefront bundles ship it. With
// no visible native, queueMicrotask becomes a text-node toggle that waits on observer delivery.
const CORE_JS_QUEUE_MICROTASK = `(function () {
  var fails = function (exec) { try { return !!exec(); } catch (e) { return true; } };
  var WRONG_ARITY = fails(function () {
    return Object.getOwnPropertyDescriptor(globalThis, "queueMicrotask").value.length !== 1;
  });
  var descriptor = Object.getOwnPropertyDescriptor(globalThis, "queueMicrotask");
  var microtask = descriptor && descriptor.value;
  var path = "native";
  if (!microtask) {
    path = "mutation-observer";
    var head = null, tail = null, toggle = true, node = document.createTextNode("");
    var flush = function () {
      while (head) { var fn = head.fn; head = head.next; if (!head) tail = null; fn(); }
    };
    new MutationObserver(flush).observe(node, { characterData: true });
    var notify = function () { node.data = toggle = !toggle; };
    microtask = function (fn) {
      if (!head) notify();
      var task = { fn: fn, next: null };
      if (tail) tail.next = task; else head = task;
      tail = task;
    };
  }
  if (WRONG_ARITY) {
    globalThis.queueMicrotask = function queueMicrotask(fn) {
      window.__pageQueueCalls = (window.__pageQueueCalls || 0) + 1;
      microtask(fn);
    };
  }
  window.__polyfillPath = WRONG_ARITY ? path : "not installed";
})();`;

const PAGE_MUTATION_OBSERVER_QUEUE = `<script>
  (function () {
    var queue = [], toggle = true, node = document.createTextNode("");
    new MutationObserver(function () {
      var q = queue;
      queue = [];
      for (var i = 0; i < q.length; i++) q[i]();
    }).observe(node, { characterData: true });
    window.queueMicrotask = function queueMicrotask(fn) {
      window.__pageQueueCalls = (window.__pageQueueCalls || 0) + 1;
      if (!queue.length) node.data = toggle = !toggle;
      queue.push(fn);
    };
  })();
</script>`;

const PAGE_DROPPING_QUEUE = `<script>
  window.queueMicrotask = function queueMicrotask() {
    window.__pageQueueCalls = (window.__pageQueueCalls || 0) + 1;
  };
</script>`;

const PAGE_QUEUE_ROUND_TRIP = `new Promise((resolve) => {
  const before = window.__pageQueueCalls || 0;
  queueMicrotask(() => {
    resolve(window.__pageQueueCalls > before ? "page queue ran it" : "bypassed");
  });
})`;

async function evaluateWithin(
  cdp: CDPSession,
  expression: string,
  awaitPromise = false,
): Promise<unknown> {
  const answered = cdp
    .send("Runtime.evaluate", { expression, awaitPromise, returnByValue: true })
    .then((reply) => reply.result.value);
  let timer: ReturnType<typeof setTimeout> | undefined;
  const silent = new Promise((resolve) => {
    timer = setTimeout(() => resolve("no answer"), ANSWER_MS);
  });
  try {
    return await Promise.race([answered, silent]);
  } finally {
    clearTimeout(timer);
  }
}

test("a core-js queueMicrotask polyfill in an inserted script leaves evaluate answering", async ({
  page,
}) => {
  const src = "data:text/javascript," + encodeURIComponent(CORE_JS_QUEUE_MICROTASK);
  await setContent(
    page,
    "<script>" +
      'var s = document.createElement("script");' +
      `s.src = ${JSON.stringify(src)};` +
      's.onload = function () { document.title = "polyfill: " + window.__polyfillPath; };' +
      "document.head.appendChild(s);" +
      "</script>",
  );
  const cdp = await page.createCDPSession();

  let title: unknown = "";
  for (let tries = 0; tries < 50 && !String(title).startsWith("polyfill: "); tries++) {
    title = await evaluateWithin(cdp, "document.title");
    if (title === "no answer") break;
    await new Promise((resolve) => setTimeout(resolve, 100));
  }
  expect(title, "Runtime.evaluate answers once the polyfill is in").not.toBe("no answer");
  expect(title, "the inserted script takes core-js's MutationObserver path").toBe(
    "polyfill: mutation-observer",
  );
  expect(await evaluateWithin(cdp, "document.title")).toBe("polyfill: mutation-observer");
  expect(await evaluateWithin(cdp, PAGE_QUEUE_ROUND_TRIP, true)).toBe("page queue ran it");
}, 60_000);

test("a page's MutationObserver-based queueMicrotask still runs its callbacks", async ({
  page,
}) => {
  await setContent(page, `<title>page queue</title>${PAGE_MUTATION_OBSERVER_QUEUE}`);
  const cdp = await page.createCDPSession();

  expect(await evaluateWithin(cdp, "document.title")).toBe("page queue");
  expect(await evaluateWithin(cdp, PAGE_QUEUE_ROUND_TRIP, true)).toBe("page queue ran it");
}, 60_000);

test("a page queueMicrotask that drops callbacks keeps them from the page only", async ({
  page,
}) => {
  await setContent(page, `<title>dropping queue</title>${PAGE_DROPPING_QUEUE}`);
  const cdp = await page.createCDPSession();

  expect(await evaluateWithin(cdp, "document.title")).toBe("dropping queue");
  const pageView = `(() => {
    const before = window.__pageQueueCalls || 0;
    let ran = false;
    queueMicrotask(() => { ran = true; });
    const calls = window.__pageQueueCalls - before;
    return new Promise((resolve) => setTimeout(() => resolve({ ran, calls }), 50));
  })()`;
  expect(await evaluateWithin(cdp, pageView, true)).toEqual({ ran: false, calls: 1 });
}, 60_000);

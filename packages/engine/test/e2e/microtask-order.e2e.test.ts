// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import type { Page } from "@cloudflare/puppeteer";

import { targetIdForSession } from "./connect";
import { expect, test } from "./harness";
import { setContent } from "./set-content";

const CHROME_ORDER: Record<string, string[]> = {
  basic: [
    "sync-v8-1",
    "wind-call",
    "sync-v8-2",
    "sync-v8-end",
    "v8-job-1",
    "v8-qt-1",
    "wind-call-job",
    "v8-job-2",
    "mo",
  ],
  event: [
    "dispatch-start",
    "v8-listener-1",
    "wind-listener",
    "v8-listener-2",
    "dispatch-end",
    "v8-listener-job-1",
    "wind-listener-job",
    "v8-listener-job-2",
  ],
  forEach: [
    "forEach-start",
    "wind-cb-1",
    "wind-cb-2",
    "forEach-end",
    "wind-cb-job-1",
    "wind-cb-job-2",
  ],
  sort: [
    "sort-start",
    "wind-cmp",
    "wind-cmp",
    "wind-cmp",
    "sort-end",
    "wind-cmp-job",
    "wind-cmp-job",
    "wind-cmp-job",
  ],
  getter: ["getter-start", "v8-getter", "getter-end", "v8-getter-job"],
  windGetter: ["wind-getter-start", "wind-getter", "wind-getter-end", "wind-getter-job"],
  windQueueMicrotask: ["wqm-start", "wqm", "wqm-end", "wqm-qt", "wqm-v8job"],
  nested: [
    "nested-start",
    "wind-nested",
    "wind-calls-v8",
    "nested-end",
    "wind-calls-v8-v8job",
    "wind-nested-job",
    "nested-v8job",
  ],
  windOnly: [
    "windOnly-outer-start",
    "wind-eval-start",
    "wind-eval-end",
    "windOnly-outer-end",
    "wind-eval-job",
  ],
};

const WIND_FUNCS = `
  window.windQueue = function (tag) {
    window.L(tag);
    Promise.resolve().then(function () { window.L(tag + "-job"); });
  };
  window.windCallbackForEach = function (x) {
    window.L("wind-cb-" + x);
    Promise.resolve().then(function () { window.L("wind-cb-job-" + x); });
  };
  window.windSortCmp = function (a, b) {
    window.L("wind-cmp");
    Promise.resolve().then(function () { window.L("wind-cmp-job"); });
    return a - b;
  };
  window.windListener = function () {
    window.L("wind-listener");
    Promise.resolve().then(function () { window.L("wind-listener-job"); });
  };
  window.windQueueMicrotask = function (tag) {
    window.L(tag);
    queueMicrotask(function () { window.L(tag + "-qt"); });
  };
  window.windGetterObj = {
    get x() {
      window.L("wind-getter");
      Promise.resolve().then(function () { window.L("wind-getter-job"); });
      return 1;
    }
  };
  window.windNested = function () {
    window.L("wind-nested");
    window.v8QueueJob("wind-calls-v8");
    Promise.resolve().then(function () { window.L("wind-nested-job"); });
  };
  window.windReady = true;
`;

const RUNNER = `(function () {
  function addScript(src, id) {
    var s = document.createElement("script");
    if (id) s.id = id;
    s.textContent = src;
    document.head.appendChild(s);
  }
  var windSrc = document.getElementById("wind-src").textContent;
  addScript(windSrc, "wind-side");

  function start() {
    if (!window.windReady) { setTimeout(start, 5); return; }
    var scenarios = [];
    function scenario(name, fn) { scenarios.push({ name: name, fn: fn }); }

    scenario("basic", function () {
      var d = document.getElementById("m");
      var mo = new MutationObserver(function () { window.L("mo"); });
      mo.observe(d, { childList: true, characterData: true, subtree: true });
      window.L("sync-v8-1");
      Promise.resolve().then(function () { window.L("v8-job-1"); });
      queueMicrotask(function () { window.L("v8-qt-1"); });
      window.windQueue("wind-call");
      window.L("sync-v8-2");
      Promise.resolve().then(function () { window.L("v8-job-2"); });
      d.textContent = "x";
      window.L("sync-v8-end");
      setTimeout(function () { mo.disconnect(); }, 10);
    });

    scenario("event", function () {
      var btn = document.getElementById("btn");
      var v1 = function () {
        window.L("v8-listener-1");
        Promise.resolve().then(function () { window.L("v8-listener-job-1"); });
      };
      var v2 = function () {
        window.L("v8-listener-2");
        Promise.resolve().then(function () { window.L("v8-listener-job-2"); });
      };
      btn.addEventListener("ks-x", v1);
      btn.addEventListener("ks-x", window.windListener);
      btn.addEventListener("ks-x", v2);
      window.L("dispatch-start");
      btn.dispatchEvent(new Event("ks-x"));
      window.L("dispatch-end");
      btn.removeEventListener("ks-x", v1);
      btn.removeEventListener("ks-x", window.windListener);
      btn.removeEventListener("ks-x", v2);
    });

    scenario("forEach", function () {
      window.L("forEach-start");
      [1, 2].forEach(window.windCallbackForEach);
      window.L("forEach-end");
    });

    scenario("sort", function () {
      window.L("sort-start");
      [3, 1, 2].sort(window.windSortCmp);
      window.L("sort-end");
    });

    scenario("getter", function () {
      var o = {};
      Object.defineProperty(o, "x", {
        get: function () {
          window.L("v8-getter");
          Promise.resolve().then(function () { window.L("v8-getter-job"); });
          return 1;
        },
      });
      window.L("getter-start");
      void o.x;
      window.L("getter-end");
    });

    scenario("windGetter", function () {
      window.L("wind-getter-start");
      void window.windGetterObj.x;
      window.L("wind-getter-end");
    });

    scenario("windQueueMicrotask", function () {
      window.L("wqm-start");
      window.windQueueMicrotask("wqm");
      Promise.resolve().then(function () { window.L("wqm-v8job"); });
      window.L("wqm-end");
    });

    scenario("nested", function () {
      window.L("nested-start");
      window.windNested();
      Promise.resolve().then(function () { window.L("nested-v8job"); });
      window.L("nested-end");
    });

    scenario("windOnly", function () {
      var f = eval("(function(){ window.L('wind-eval-start'); Promise.resolve().then(function(){ window.L('wind-eval-job'); }); window.L('wind-eval-end'); })");
      window.L("windOnly-outer-start");
      f();
      window.L("windOnly-outer-end");
    });

    var index = 0;
    function next() {
      if (index >= scenarios.length) {
        window.__result = JSON.stringify(window.__result);
        document.title = "DONE";
        return;
      }
      var sc = scenarios[index++];
      window.__log = [];
      try { sc.fn(); } catch (e) { window.L("ERR:" + e.name + ":" + e.message); }
      setTimeout(function () {
        window.__result[sc.name] = window.__log.slice();
        next();
      }, 30);
    }
    setTimeout(next, 0);
  }
  window.__startOrder = start;
})()`;

function mixedOrderPage(): string {
  return `<!doctype html><html><head><script>
window.__log = [];
window.__errors = [];
window.__result = {};
window.addEventListener("error", function (e) {
  window.__errors.push(String((e && e.error && e.error.message) || (e && e.message) || e));
});
window.L = function (s) { window.__log.push(s); };
window.v8QueueJob = function (tag) {
  window.L(tag);
  Promise.resolve().then(function () { window.L(tag + "-v8job"); });
};
</script></head><body>
<div id="m"></div><button id="btn"></button><pre id="out"></pre>
<script id="wind-src" type="text/plain">(function(){${WIND_FUNCS}})();</script>
<script>${RUNNER}
window.__startOrder();
</script></body></html>`;
}

function windOnlyOrderPage(): string {
  const script = `(function(){
    window.__log = [];
    window.__errors = [];
    window.__result = {};
    window.addEventListener("error", function (e) {
      window.__errors.push(String((e && e.error && e.error.message) || (e && e.message) || e));
    });
    window.L = function (s) { window.__log.push(s); };
    window.v8QueueJob = function (tag) {
      window.L(tag);
      Promise.resolve().then(function () { window.L(tag + "-v8job"); });
    };
    ${WIND_FUNCS}
    ${RUNNER}
    window.__startOrder();
  })();`;
  const encoded = JSON.stringify(script);
  return `<!doctype html><html><head><script>
window.__result = {};
var s = document.createElement("script");
s.textContent = ${encoded};
document.head.appendChild(s);
</script></head><body>
<div id="m"></div><button id="btn"></button><pre id="out"></pre>
<script id="wind-src" type="text/plain"></script>
</body></html>`;
}

async function collectOrder(
  page: Page,
): Promise<{ result: Record<string, string[]>; errors: string[] }> {
  await page.waitForFunction("document.title === 'DONE'", { timeout: 25_000 });
  const result = JSON.parse((await page.evaluate("window.__result")) as string) as Record<
    string,
    string[]
  >;
  const errors = (await page.evaluate("window.__errors")) as string[];
  return { result, errors };
}

test("Wind and V8 microtask order matches Chrome in production", async ({ page }) => {
  const pageErrors: string[] = [];
  page.on("pageerror", (error) => pageErrors.push(error.message.split("\n")[0] ?? ""));
  await setContent(page, mixedOrderPage());
  const { result, errors } = await collectOrder(page);
  expect(result).toEqual(CHROME_ORDER);
  expect(errors).toEqual([]);
  expect(pageErrors).toEqual([]);
}, 60_000);

test("all-Wind page microtask order matches Chrome", async ({ page }) => {
  const pageErrors: string[] = [];
  page.on("pageerror", (error) => pageErrors.push(error.message.split("\n")[0] ?? ""));
  await setContent(page, windOnlyOrderPage());
  const { result, errors } = await collectOrder(page);
  expect(result).toEqual(CHROME_ORDER);
  expect(errors).toEqual([]);
  expect(pageErrors).toEqual([]);
}, 60_000);

test("a Wind job that calls a V8 function keeps V8 queue order", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><html><head><script>
window.__log = [];
window.__errors = [];
window.v8Queue = function (tag, cb) {
  window.__log.push(tag);
  Promise.resolve().then(cb);
};
</script></head><body><script id="wind-src" type="text/plain">(function(){
  window.windJobCallsV8 = function () {
    Promise.resolve().then(function () {
      window.__log.push("wind-job");
      window.v8Queue("wind-calls-v8", function () { window.__log.push("v8-after-wind"); });
    });
  };
  window.__windReady = true;
})();</script><script>
var __src = document.getElementById("wind-src").textContent;
var __el = document.createElement("script");
__el.textContent = __src;
document.head.appendChild(__el);
(function wait() {
  if (!window.__windReady) { setTimeout(wait, 5); return; }
  window.__log = [];
  Promise.resolve().then(function () { window.__log.push("v8-pre"); });
  window.windJobCallsV8();
  Promise.resolve().then(function () { window.__log.push("v8-post"); });
  setTimeout(function () { document.title = "DONE"; }, 50);
})();
</script></body></html>`,
  );
  await page.waitForFunction("document.title === 'DONE'", { timeout: 20_000 });
  expect(await page.evaluate("window.__log")).toEqual([
    "v8-pre",
    "wind-job",
    "wind-calls-v8",
    "v8-post",
    "v8-after-wind",
  ]);
}, 60_000);

test("a throwing Wind job reports one uncaught error and lets the next job run", async ({
  page,
}) => {
  const pageErrors: string[] = [];
  page.on("pageerror", (error) => pageErrors.push(error.message.split("\n")[0] ?? ""));
  const consoleErrors: string[] = [];
  page.on("console", (message) => {
    if (message.type() === "error") consoleErrors.push(message.text());
  });
  const cdp = await page.createCDPSession();
  await cdp.send("Runtime.enable");
  const cdpExceptions: string[] = [];
  cdp.on("Runtime.exceptionThrown", (event) => {
    cdpExceptions.push(event.exceptionDetails.text);
  });
  await setContent(
    page,
    `<!doctype html><html><head><script>
window.__log = [];
window.__errors = [];
window.__globalErrors = [];
window.addEventListener("error", function (e) {
  window.__errors.push(String((e && e.error && e.error.message) || (e && e.message) || e));
});
globalThis.addEventListener("error", function (e) {
  window.__globalErrors.push(String((e && e.error && e.error.message) || (e && e.message) || e));
});
</script></head><body><script id="wind-src" type="text/plain">(function(){
  var throwingCapability = function (executor) {
    executor(
      function () { throw new Error("wind-boom"); },
      function () { throw new Error("wind-boom"); }
    );
  };
  window.scheduleThrow = function () {
    var p = Promise.resolve(1);
    p.constructor = { [Symbol.species]: throwingCapability };
    p.then(function () { return 2; });
    Promise.resolve().then(function () { window.__log.push("next"); });
  };
  window.__windReady = true;
})();</script><script>
var __src = document.getElementById("wind-src").textContent;
var __el = document.createElement("script");
__el.textContent = __src;
document.head.appendChild(__el);
(function wait() {
  if (!window.__windReady) { setTimeout(wait, 5); return; }
  window.scheduleThrow();
  setTimeout(function () { document.title = "DONE"; }, 100);
})();
</script></body></html>`,
  );
  await page.waitForFunction("document.title === 'DONE'", { timeout: 20_000 });
  const log = (await page.evaluate("window.__log")) as string[];
  const windowErrors = (await page.evaluate("window.__errors")) as string[];
  const globalErrors = (await page.evaluate("window.__globalErrors")) as string[];
  const channels = JSON.stringify({
    log,
    windowErrors,
    globalErrors,
    pageErrors,
    consoleErrors,
    cdpExceptions,
  });
  expect(log, channels).toEqual(["next"]);
  expect(windowErrors, channels).toHaveLength(1);
  expect(windowErrors[0], channels).toContain("wind-boom");
}, 60_000);

test("a 5000-link Wind microtask chain completes", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><html><head><script>
window.__errors = [];
window.addEventListener("error", function (e) { window.__errors.push(String(e)); });
</script></head><body><script id="wind-src" type="text/plain">(function(){
  var done = 0;
  window.hopsDone = function () { return done; };
  window.startHops = function () {
    var count = 0;
    function hop() {
      count++;
      if (count >= 5000) { done = count; return; }
      Promise.resolve().then(hop);
    }
    Promise.resolve().then(hop);
  };
  window.__windReady = true;
})();</script><script>
var __src = document.getElementById("wind-src").textContent;
var __el = document.createElement("script");
__el.textContent = __src;
document.head.appendChild(__el);
(function wait() {
  if (!window.__windReady) { setTimeout(wait, 5); return; }
  window.startHops();
  setTimeout(function () { document.title = "HOPS:" + window.hopsDone(); }, 100);
})();
</script></body></html>`,
  );
  await page.waitForFunction("document.title.indexOf('HOPS:') === 0", { timeout: 20_000 });
  expect(await page.title()).toBe("HOPS:5000");
}, 60_000);

async function windCollect(page: Page): Promise<void> {
  const session = await page.createCDPSession();
  try {
    const targetId = await targetIdForSession(session);
    await session.send("Kitesurf.boaForceCollect", { targetId });
  } finally {
    await session.detach().catch(() => {});
  }
}

test("WeakRef targets live through a Wind job and are collectable after it", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><html><head><script>
window.__errors = [];
window.__weakLiveInJob = false;
window.__recordWeakLive = function (value) { window.__weakLiveInJob = !!value; };
window.addEventListener("error", function (e) { window.__errors.push(String(e)); });
</script></head><body><script id="wind-src" type="text/plain">(function(){
  var ref = null;
  window.scheduleWeak = function () {
    Promise.resolve().then(function () {
      var target = { mark: 1 };
      ref = new WeakRef(target);
      var keep = [];
      for (var i = 0; i < 2000; i++) keep.push({ i: i });
      window.__recordWeakLive(ref.deref() !== undefined);
      target = null;
    });
  };
  window.weakCheck = function () {
    if (ref === null) return "none";
    return ref.deref() === undefined ? "collected" : "alive";
  };
  window.__windReady = true;
})();</script><script>
var __src = document.getElementById("wind-src").textContent;
var __el = document.createElement("script");
__el.textContent = __src;
document.head.appendChild(__el);
(function wait() {
  if (!window.__windReady) { setTimeout(wait, 5); return; }
  window.scheduleWeak();
})();
</script></body></html>`,
  );
  // Wait without a page evaluation: an evaluate would itself end the job and hide the leak.
  await new Promise((resolve) => setTimeout(resolve, 300));
  await windCollect(page);
  const report = (await page.evaluate(
    "({ live: window.__weakLiveInJob, check: window.weakCheck() })",
  )) as { live: boolean; check: string };
  expect(report.live).toBe(true);
  expect(report.check).toBe("collected");
}, 60_000);

test("page overrides of queueMicrotask and Promise.prototype.then do not affect internal scheduling", async ({
  page,
}) => {
  await setContent(
    page,
    `<!doctype html><html><head><script>
window.__log = [];
window.__origQueue = queueMicrotask;
window.__origThen = Promise.prototype.then;
</script></head><body><script id="wind-src" type="text/plain">(function(){
  var savedWindThen = Promise.prototype.then;
  window.windAsync = async function () {
    await null;
    window.__log.push("wind-resumed");
  };
  Promise.prototype.then = function () { window.__log.push("wind-then-override"); return this; };
  window.restoreWindPromise = function () { Promise.prototype.then = savedWindThen; };
  window.__windReady = true;
})();</script><script>
var __src = document.getElementById("wind-src").textContent;
var __el = document.createElement("script");
__el.textContent = __src;
document.head.appendChild(__el);
(function wait() {
  if (!window.__windReady) { setTimeout(wait, 5); return; }
  window.queueMicrotask = function () { window.__log.push("page-qm-override"); };
  Promise.prototype.then = function () { window.__log.push("page-then-override"); return this; };
  window.__log = [];
  window.__origQueue(function () { window.__log.push("v8-qt"); });
  window.windAsync();
  window.queueMicrotask = window.__origQueue;
  Promise.prototype.then = window.__origThen;
  window.restoreWindPromise();
  setTimeout(function () { document.title = "DONE"; }, 50);
})();
</script></body></html>`,
  );
  await page.waitForFunction("document.title === 'DONE'", { timeout: 20_000 });
  const log = (await page.evaluate("window.__log")) as string[];
  expect(log).toEqual(["v8-qt", "wind-resumed"]);
  expect(log.some((entry) => entry.includes("override"))).toBe(false);
}, 60_000);

test("a replacement of queueMicrotask before Wind loads does not replace internal scheduling", async ({
  page,
}) => {
  await setContent(
    page,
    `<!doctype html><html><head><script>
window.__log = [];
var orig = queueMicrotask;
var origThen = Promise.prototype.then;
window.__origQueue = orig;
window.__origThen = origThen;
window.queueMicrotask = function () { window.__log.push("page-qm-override"); };
window.Promise.prototype.then = function () { window.__log.push("page-then-override"); return this; };
var s = document.createElement("script");
s.textContent = "(function(){ window.windAsync2 = async function(){ await null; window.__log.push('wind-resumed'); }; window.__windReady = true; })();";
document.head.appendChild(s);
(function wait() {
  if (!window.__windReady) { setTimeout(wait, 5); return; }
  window.__log = [];
  orig(function () { window.__log.push("v8-qt"); });
  window.windAsync2();
  window.queueMicrotask = orig;
  Promise.prototype.then = origThen;
  setTimeout(function () { document.title = "DONE"; }, 50);
})();
</script></head><body></body></html>`,
  );
  await page.waitForFunction("document.title === 'DONE'", { timeout: 20_000 });
  expect(await page.evaluate("window.__log")).toEqual(["v8-qt", "wind-resumed"]);
}, 60_000);

test("pending Wind jobs do not run in the next page after navigation", async ({ page }) => {
  const errors: string[] = [];
  page.on("pageerror", (error) => errors.push(error.message));
  await setContent(
    page,
    `<!doctype html><html><head><script>
window.__log = [];
window.__oldRan = 0;
var s = document.createElement("script");
s.textContent = "(function(){ window.queueOld = function(){ for (var i = 0; i < 200; i++) Promise.resolve().then(function(){ window.__oldRan++; }); }; })();";
document.head.appendChild(s);
var timer = setInterval(function () {
  if (typeof window.queueOld !== "function") return;
  clearInterval(timer);
  window.queueOld();
  location.href = "https://ks.invalid/__fixtures/cs-microtask.html";
}, 5);
</script></head><body></body></html>`,
  );
  await page.waitForFunction("location.href.indexOf('cs-microtask') >= 0", { timeout: 20_000 });
  expect(await page.evaluate("typeof window.__oldRan")).toBe("undefined");
  expect(await page.evaluate("typeof window.__queueOld")).toBe("undefined");
  expect(errors).toEqual([]);
}, 60_000);

test("closing a page with pending Wind jobs does not crash", async ({ browser }) => {
  const page = await browser.newPage();
  await setContent(
    page,
    `<!doctype html><html><head><script>
var s = document.createElement("script");
s.textContent = "(function(){ window.queueMany = function(){ for (var i = 0; i < 50000; i++) Promise.resolve().then(function(){ window.__late = (window.__late || 0) + 1; }); }; })();";
document.head.appendChild(s);
var timer = setInterval(function () {
  if (typeof window.queueMany !== "function") return;
  clearInterval(timer);
  window.queueMany();
}, 5);
</script></head><body></body></html>`,
  );
  await new Promise((resolve) => setTimeout(resolve, 30));
  await page.close();
  const fresh = await browser.newPage();
  await setContent(fresh, "<title>FRESH</title>");
  expect(await fresh.title()).toBe("FRESH");
  expect(await fresh.evaluate("typeof window.__late")).toBe("undefined");
  await fresh.close();
}, 60_000);

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// A Wind call result returned to V8 must survive microtasks drained by the bridge.
import { expect, test } from "./harness";
import { setContent } from "./set-content";

const SCRIPT = `
var junk = [];
for (var i = 0; i < 40000; i++) junk.push({ i: i, s: "x" + i });
for (var k = 0; k < 50; k++) Promise.resolve(k).then(function () {
  var a = [];
  for (var j = 0; j < 2000; j++) a.push({ j: j, t: "str" + j });
  junk.push(a.slice(0, 10));
});
var result = "ok";
try {
  new PerformanceObserver(function () {}).observe({ entryTypes: ["mark", "measure"] });
} catch (e) {
  result = "ERR:" + e.name + ":" + e.message;
}
window.__ksRootingResult = result;
`;

const THROW_SCRIPT = `
var junk = [];
for (var i = 0; i < 40000; i++) junk.push({ i: i, s: "x" + i });
for (var k = 0; k < 50; k++) Promise.resolve(k).then(function () {
  var a = [];
  for (var j = 0; j < 2000; j++) a.push({ j: j, t: "str" + j });
  junk.push(a.slice(0, 10));
});
var entryTypes = {};
entryTypes[Symbol.iterator] = function () {
  throw new Error("wind callback boom");
};
var result = "ok";
try {
  new PerformanceObserver(function () {}).observe({ entryTypes: entryTypes });
} catch (e) {
  result = e && e.message === "wind callback boom" ? "ok" : "ERR:" + (e && e.message);
}
window.__ksRootingThrowResult = result;
`;

async function readResult(
  page: Parameters<typeof setContent>[0],
  name: "__ksRootingResult" | "__ksRootingThrowResult",
): Promise<string> {
  const deadline = Date.now() + 20_000;
  for (;;) {
    const value = await page.evaluate(`globalThis.${name}`);
    if (typeof value === "string") return value;
    if (Date.now() > deadline) throw new Error(`timed out waiting for ${name}`);
    await new Promise((resolve) => setTimeout(resolve, 50));
  }
}

test("a Wind callback result survives microtasks drained on return to V8", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><p>x</p><script>
      var s = document.createElement("script");
      s.textContent = ${JSON.stringify(SCRIPT)};
      document.head.appendChild(s);
    </script>`,
  );
  expect(await readResult(page, "__ksRootingResult")).toBe("ok");
}, 60_000);

test("a Wind callback throw survives microtasks drained on return to V8", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><p>x</p><script>
      var s = document.createElement("script");
      s.textContent = ${JSON.stringify(THROW_SCRIPT)};
      document.head.appendChild(s);
    </script>`,
  );
  expect(await readResult(page, "__ksRootingThrowResult")).toBe("ok");
}, 60_000);

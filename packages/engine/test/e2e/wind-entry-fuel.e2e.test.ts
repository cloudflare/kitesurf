// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";

const TRAP_ITERATIONS = 500_000;

function expectedTrapSum(iterations: number): number {
  let a = 1;
  let sum = 0;
  for (let i = 0; i < iterations; i++) {
    sum = (sum + a + 7) | 0;
    a = (i & 7) + 1;
  }
  return sum;
}

function windPage(windScript: string, v8Script: string): string {
  const encoded = JSON.stringify(windScript);
  return `<!doctype html><html><head><script>
window.__log = [];
window.v8Step = function () { Promise.resolve().then(window.windStep); };
function __runWindScript() {
  var s = document.createElement("script");
  s.textContent = ${encoded};
  document.head.appendChild(s);
}
</script></head><body><script>
__runWindScript();
${v8Script}
</script></body></html>`;
}

test("synchronous proxy traps do not spend microtask fuel and later tasks still run", async ({
  page,
}) => {
  const errors: string[] = [];
  page.on("pageerror", (error) => errors.push(String(error)));
  await setContent(
    page,
    windPage(
      `window.boaObj = { a: 1, label: "node", active: true, nested: { v: 7 } };
window.windTimer = function () { window.__log.push("timer"); };
window.addEventListener("ks-check", function () { window.__log.push("event"); });
window.__windReady = true;`,
      `function __start() {
  if (!window.__windReady) { setTimeout(__start, 5); return; }
  setTimeout(window.windTimer, 0);
  var obj = window.boaObj;
  var sum = 0;
  for (var i = 0; i < ${TRAP_ITERATIONS}; i++) {
    sum = (sum + (obj.a | 0) + (obj.nested.v | 0)) | 0;
    obj.a = (i & 7) + 1;
  }
  window.__sum = sum;
  window.dispatchEvent(new Event("ks-check"));
  window.__trapsDone = true;
}
setTimeout(__start, 0);`,
    ),
  );
  await page.waitForFunction("window.__trapsDone === true", { timeout: 60_000 });
  await page.waitForFunction("window.__log.indexOf('timer') >= 0", { timeout: 10_000 });
  expect(errors).toEqual([]);
  expect(await page.evaluate("window.__log.slice().sort()")).toEqual(["event", "timer"]);
  expect(await page.evaluate("window.__sum")).toBe(expectedTrapSum(TRAP_ITERATIONS));
}, 120_000);

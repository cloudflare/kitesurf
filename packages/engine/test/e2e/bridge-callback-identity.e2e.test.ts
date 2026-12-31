// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";

// A script in the markup runs in V8, and eval runs in Wind.
const html = `<body><script>
  window.first = (list) => list[0];
  window.sameTwice = (box) => box.run === box.run && box.run === box.list[0];
  window.callOn = (box, self) => box.run.call(self);
  window.callFree = (box) => { "use strict"; const run = box.run; return run(); };
  window.callMethod = (box) => box.run();
</script></body>`;

const SOURCE = `(() => {
  const out = {};
  const removed = (remove) => {
    let calls = 0;
    const listener = () => { calls++; };
    const target = document.createElement("div");
    target.addEventListener("click", listener);
    remove(target, listener);
    target.dispatchEvent(new Event("click"));
    return calls === 0;
  };
  out.direct = removed((t, f) => t.removeEventListener("click", f));
  out.apply = removed((t, f) => t.removeEventListener.apply(t, ["click", f]));
  out.wrapped = removed((t, f) => {
    const native = t.removeEventListener;
    t.removeEventListener = function () { return native.apply(this, arguments); };
    t.removeEventListener("click", f);
  });
  const run = function () { "use strict"; return this; };
  const box = { run, list: [run] };
  const other = {};
  out.identity = window.first([run]) === run && window.sameTwice(box);
  out.explicitThis = window.callOn(box, other) === other;
  out.noThis = window.callFree(box) === undefined;
  out.methodThis = window.callMethod(box) === box;
  return JSON.stringify(out);
})()`;

test("a function that V8 reads from an object of Wind stays itself", async ({ page }) => {
  await setContent(page, html, { waitUntil: "load" });
  const report = await page.evaluate((source) => String((0, eval)(source)), SOURCE);
  expect(JSON.parse(report)).toEqual({
    direct: true,
    apply: true,
    wrapped: true,
    identity: true,
    explicitThis: true,
    noThis: true,
    methodThis: true,
  });
});

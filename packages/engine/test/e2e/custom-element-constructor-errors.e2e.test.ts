// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// A Wind custom-element constructor that throws must hand V8 the constructor's own error,
// not the proxy trap's non-object TypeError. Expected values are Chrome 159's.
import { expect, test } from "./harness";
import { setContent } from "./set-content";
import type { Page } from "@cloudflare/puppeteer";

const WIND_SOURCE = `(function () {
  var rec = window.__rec;
  window.__step = "wind/throwing-create";
  class T extends HTMLElement { constructor() { super(); throw new TypeError("nope-create"); } }
  rec("defineT", function () { customElements.define("w-t1", T); return "ok"; });
  rec("createT", function () {
    var e = document.createElement("w-t1");
    return [e.tagName, typeof e.made].join(",");
  });
  window.__step = "wind/throwing-new";
  rec("newT", function () { var e = new T(); return e.tagName; });
  window.__step = "wind/throwing-v8create";
  rec("v8createT", function () { return window.__v8create("w-t1"); });
  rec("v8newT", function () { return window.__v8newRaw("w-t1"); });
  window.__step = "wind/throwing-upgrade";
  var host = document.createElement("div");
  host.innerHTML = "<w-t2 data-y='1'></w-t2>";
  var parsed = host.firstChild;
  document.body.appendChild(host);
  class U extends HTMLElement { constructor() { super(); throw new RangeError("nope-upgrade"); } }
  rec("defineU", function () { customElements.define("w-t2", U); return "ok"; });
  rec("upgradeU", function () { return [parsed.tagName, parsed instanceof U].join(","); });
  window.__step = "wind/ok";
  class Ok extends HTMLElement { constructor() { super(); this.made = "ok"; } }
  rec("defineOk", function () { customElements.define("w-ok", Ok); return "ok"; });
  rec("createOk", function () { var e = document.createElement("w-ok"); return [e.tagName, e.made, e instanceof Ok].join(","); });
  rec("newOk", function () { var e = new Ok(); return [e.tagName, e.made, e instanceof Ok].join(","); });
  rec("v8createOk", function () { return window.__v8create("w-ok"); });
  rec("v8newOk", function () { return window.__v8newRaw("w-ok"); });
  window.__step = "wind/v8throwing";
  class V8T extends HTMLElement { constructor() { super(); throw new Error("v8-nope"); } }
  rec("v8defineInWind", function () { customElements.define("w-v8t", V8T); return "ok"; });
  rec("v8createInWind", function () { return window.__v8create("w-v8t"); });
  window.__step = "wind/nonerror";
  class Num extends HTMLElement { constructor() { super(); throw 1; } }
  rec("defineNum", function () { customElements.define("w-num", Num); return "ok"; });
  var windNum = "none";
  try { new Num(); } catch (e) { windNum = e === 1 ? "one:" + typeof e : "other:" + typeof e; }
  rec("v8newNum", function () { return window.__v8newRaw("w-num"); });
  rec("v8createNum", function () { return window.__v8create("w-num"); });
  class Undef extends HTMLElement { constructor() { super(); throw undefined; } }
  rec("defineUndef", function () { customElements.define("w-undef", Undef); return "ok"; });
  var windUndef = "none";
  try { new Undef(); } catch (e) { windUndef = e === undefined ? "undefined" : "other:" + typeof e; }
  rec("v8newUndef", function () { return window.__v8newRaw("w-undef"); });
  rec("v8createUndef", function () { return window.__v8create("w-undef"); });
  class Str extends HTMLElement { constructor() { super(); throw "text"; } }
  rec("defineStr", function () { customElements.define("w-str", Str); return "ok"; });
  var windStr = "none";
  try { new Str(); } catch (e) { windStr = e === "text" ? "text" : "other:" + typeof e; }
  rec("v8newStr", function () { return window.__v8newRaw("w-str"); });
  rec("v8createStr", function () { return window.__v8create("w-str"); });
  window.__windNonError = "num=" + windNum + ",undef=" + windUndef + ",str=" + windStr;
  window.__step = "wind-done";
  window.__ready = true;
})();`;

const HTML = `<!doctype html><html><head><script>
window.__res = {};
window.__errs = [];
window.__step = "init";
window.__v8create = function (tag) {
  var e = document.createElement(tag);
  return [e.tagName, e.made].join(",");
};
window.__v8newRaw = function (tag) {
  var C = customElements.get(tag);
  try { var e = new C(); return "OK:" + e.tagName + "," + e.made; }
  catch (e) {
    if (e === undefined) return "THROW:undefined";
    if (typeof e === "number") return "THROW:number:" + e;
    if (typeof e === "string") return "THROW:string:" + e;
    return "THROW:" + (e && e.name) + ":" + (e && e.message);
  }
};
window.__rec = function (name, fn) {
  try { window.__res[name] = String(fn()); }
  catch (e) { window.__res[name] = "THROW:" + (e && e.name) + ":" + (e && e.message); }
};
window.addEventListener("error", function (e) {
  window.__errs.push({
    name: e.error ? e.error.name : undefined,
    message: e.error ? e.error.message : undefined,
    value: e.error === 1
      ? "number:1"
      : e.error === undefined || e.error === null
        ? "nullish"
        : typeof e.error === "string"
          ? "string:" + e.error
          : null,
    step: window.__step,
  });
});
</script></head><body>
<script id="wind-src" type="text/plain">${WIND_SOURCE}</script>
<script>
var s = document.createElement("script");
s.textContent = document.getElementById("wind-src").textContent;
document.head.appendChild(s);
window.addEventListener("load", function () {
  setTimeout(function () {
    window.__outJson = JSON.stringify({
      res: window.__res,
      errs: window.__errs,
      windNonError: window.__windNonError,
    });
  }, 100);
});
</script>
</body></html>`;

async function readOut(page: Page): Promise<string> {
  const deadline = Date.now() + 15_000;
  for (;;) {
    const value = await page.evaluate("window.__outJson");
    if (typeof value === "string") return value;
    if (Date.now() > deadline) throw new Error("timed out waiting for __outJson");
    await new Promise((resolve) => setTimeout(resolve, 50));
  }
}

test("custom-element constructor errors reach V8 with their own value", async ({ page }) => {
  await setContent(page, HTML);
  const out = JSON.parse(await readOut(page)) as {
    res: Record<string, string>;
    errs: Array<Record<string, unknown>>;
    windNonError: string;
  };
  expect(out.res).toEqual({
    defineT: "ok",
    createT: "W-T1,undefined",
    newT: "THROW:TypeError:nope-create",
    v8createT: "W-T1,",
    v8newT: "THROW:TypeError:nope-create",
    defineU: "ok",
    upgradeU: "W-T2,true",
    defineOk: "ok",
    createOk: "W-OK,ok,true",
    newOk: "W-OK,ok,true",
    v8createOk: "W-OK,ok",
    v8newOk: "OK:W-OK,ok",
    v8defineInWind: "ok",
    v8createInWind: "W-V8T,",
    defineNum: "ok",
    v8newNum: "THROW:number:1",
    v8createNum: "W-NUM,",
    defineUndef: "ok",
    v8newUndef: "THROW:undefined",
    v8createUndef: "W-UNDEF,",
    defineStr: "ok",
    v8newStr: "THROW:string:text",
    v8createStr: "W-STR,",
  });
  expect(out.windNonError).toBe("num=one:number,undef=undefined,str=text");
  expect(out.errs).toEqual([
    { name: "TypeError", message: "nope-create", value: null, step: "wind/throwing-create" },
    { name: "TypeError", message: "nope-create", value: null, step: "wind/throwing-v8create" },
    { name: "RangeError", message: "nope-upgrade", value: null, step: "wind/throwing-upgrade" },
    { name: "Error", message: "v8-nope", value: null, step: "wind/v8throwing" },
    { value: "number:1", step: "wind/nonerror" },
    { value: "nullish", step: "wind/nonerror" },
    { value: "string:text", step: "wind/nonerror" },
  ]);
}, 60_000);

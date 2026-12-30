// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Every CSSStyleDeclaration member reaches its backend on inline, rule and
// computed styles; the prototype's cssText getter rejects a plain object.
import { expect, test } from "./harness";
import { setContent } from "./set-content";
import { readJsonReport } from "./eval-report";

const html = `<style>p { color: red; margin-top: 1px }</style>
<p id="p" style="color: blue; margin-top: 2px">x</p><script>
  (function () {
    function run(f) {
      try { return f(); } catch (e) { return "THREW:" + e.name; }
    }
    function measure(style) {
      var r = {};
      r.cssText = run(function () { return style.cssText; });
      r.length = run(function () { return style.length; });
      r.item0 = run(function () { return style.item(0); });
      r.item1 = run(function () { return style.item(1); });
      r.getPropertyValue = run(function () { return style.getPropertyValue("color"); });
      r.getPropertyPriority = run(function () { return style.getPropertyPriority("color"); });
      r.parentRule = run(function () {
        var p = style.parentRule;
        return p === null ? null : p.constructor.name;
      });
      r.iter = run(function () {
        var a = [];
        for (var k of style) a.push(k);
        return a;
      });
      r.setAndRemove = run(function () {
        style.setProperty("background-color", "rgb(1, 2, 3)");
        var v = style.getPropertyValue("background-color");
        var old = style.removeProperty("background-color");
        return [v, old, style.getPropertyValue("background-color")];
      });
      return r;
    }
    var p = document.getElementById("p");
    globalThis.__styleMembersReport = JSON.stringify({
      inline: measure(p.style),
      rule: measure(document.styleSheets[0].cssRules[0].style),
      computed: measure(getComputedStyle(p)),
      plainGetter: run(function () {
        return Object.getOwnPropertyDescriptor(CSSStyleDeclaration.prototype, "cssText").get.call({});
      }),
    });
  })();
</script>`;

test("style declaration members reach the backend", async ({ page, cdpSession }) => {
  await setContent(page, html, { waitUntil: "domcontentloaded" });
  const report = await readJsonReport(cdpSession, "globalThis.__styleMembersReport");
  expect(report.plainGetter).toBe("THREW:TypeError");
  const declared = {
    cssText: null,
    length: 2,
    item0: "color",
    item1: "margin-top",
    getPropertyValue: null,
    getPropertyPriority: "",
    iter: ["color", "margin-top"],
    setAndRemove: ["rgb(1, 2, 3)", "rgb(1, 2, 3)", ""],
  };
  expect(report.inline).toEqual({
    ...declared,
    cssText: "color: blue; margin-top: 2px;",
    getPropertyValue: "blue",
    parentRule: null,
  });
  expect(report.rule).toEqual({
    ...declared,
    cssText: "color: red; margin-top: 1px;",
    getPropertyValue: "red",
    parentRule: "CSSStyleRule",
  });
  const computed = report.computed as Record<string, unknown>;
  const iter = computed.iter as string[];
  expect(Array.isArray(iter)).toBe(true);
  expect(iter.length).toBeGreaterThan(0);
  expect(iter).toContain("color");
  expect(iter.length).toBe(computed.length);
  expect(computed.item0).toBe(iter[0]);
  expect(computed.getPropertyValue).toBe("rgb(0, 0, 255)");
  expect(computed.getPropertyPriority).toBe("");
  expect(computed.parentRule).toBeNull();
  expect(computed.cssText).toBe("");
  expect(computed.setAndRemove).toBe("THREW:NoModificationAllowedError");
}, 60_000);

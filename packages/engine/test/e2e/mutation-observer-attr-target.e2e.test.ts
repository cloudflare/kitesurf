// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// An Attr is a Node: observing it must not throw and delivers no records.
// Invalid options still throw.
import { expect, test } from "./harness";
import { setContent } from "./set-content";
import { readJsonReport } from "./eval-report";

const html = `<meta name="description" content="hi"><script>
  (function () {
    var out = {};
    var el = document.querySelector('meta[name="description"]');
    var attr = el.getAttributeNode('content');
    var mo = new MutationObserver(function () {});
    try {
      mo.observe(attr, { attributes: true, attributeOldValue: true, characterData: true, childList: true, subtree: true });
      out.observe = "ok";
    } catch (e) { out.observe = String((e && e.message) || e); }
    el.setAttribute("content", "bye");
    attr.value = "third";
    out.take = mo.takeRecords().length;
    var empty = "ok", contradict = "ok", oldOnly = "ok";
    try { new MutationObserver(function(){}).observe(attr, {}); } catch (e) { empty = e.name; }
    try { new MutationObserver(function(){}).observe(attr, { attributes: false, attributeOldValue: true }); } catch (e) { contradict = e.name; }
    try { new MutationObserver(function(){}).observe(attr, { attributeOldValue: true }); } catch (e) { oldOnly = e.name; }
    out.empty = empty; out.contradict = contradict; out.oldOnly = oldOnly;
    globalThis.__attrObserve = JSON.stringify(out);
  })();
</script>`;

test("MutationObserver.observe accepts an Attr node and delivers no records", async ({
  page,
  cdpSession,
}) => {
  await setContent(page, html, { waitUntil: "domcontentloaded" });
  expect(await readJsonReport(cdpSession, "globalThis.__attrObserve")).toEqual({
    observe: "ok",
    take: 0,
    empty: "TypeError",
    contradict: "TypeError",
    oldOnly: "ok",
  });
}, 60_000);

const controlsHtml = `<meta name="description" content="hi"><script>
  (function () {
    var out = {};
    try { new MutationObserver(function () {}).observe({}, { attributes: true }); out.nonNode = "no throw"; }
    catch (e) { out.nonNode = e.name; }
    var el = document.querySelector('meta[name="description"]');
    var mo = new MutationObserver(function (records) {
      out.elementRecords = records.length;
      globalThis.__attrObserveControls = JSON.stringify(out);
    });
    mo.observe(el, { attributes: true });
    el.setAttribute("content", "z");
  })();
</script>`;

test("non-Node targets still throw and element observation still delivers records", async ({
  page,
  cdpSession,
}) => {
  await setContent(page, controlsHtml, { waitUntil: "domcontentloaded" });
  expect(await readJsonReport(cdpSession, "globalThis.__attrObserveControls")).toEqual({
    nonNode: "TypeError",
    elementRecords: 1,
  });
}, 60_000);

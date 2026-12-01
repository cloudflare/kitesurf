// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Document.body replaces the existing body element or inserts one under
// documentElement, rejects a non-body value with HierarchyRequestError, and
// ignores null.
// https://html.spec.whatwg.org/#dom-document-body
import { expect, test } from "./harness";
import { setContent } from "./set-content";
import { readJsonReport } from "./eval-report";

const html = `<script>
  (function () {
    var doc = document.implementation.createHTMLDocument("t");
    var old = doc.body;
    var next = doc.createElement("body");
    next.id = "next";
    doc.body = next;
    var replaced = doc.body === next && old.parentNode === null;

    var threw = false;
    try { doc.body = doc.createElement("div"); } catch (e) {
      threw = e.name === "HierarchyRequestError";
    }

    var nullThrew = false;
    try { doc.body = null; } catch (e) { nullThrew = e.name === "HierarchyRequestError"; }

    var stringThrew = false;
    try { doc.body = "text"; } catch (e) { stringThrew = e instanceof TypeError; }

    var framesetDoc = document.implementation.createHTMLDocument("f");
    var frameset = framesetDoc.createElement("frameset");
    framesetDoc.body = frameset;
    var framesetAccepted = framesetDoc.body === frameset;

    var nestedDoc = document.implementation.createHTMLDocument("n");
    var nestedHtml = nestedDoc.documentElement;
    while (nestedHtml.firstChild) nestedHtml.removeChild(nestedHtml.firstChild);
    var nestedX = nestedDoc.createElement("x");
    nestedX.appendChild(nestedDoc.createElement("body"));
    nestedHtml.appendChild(nestedX);
    var nestedBodyIgnored = nestedDoc.body === null;

    var noBody = document.implementation.createHTMLDocument("u");
    var removed = noBody.body;
    noBody.documentElement.removeChild(removed);
    var added = noBody.createElement("body");
    noBody.body = added;
    var inserted = noBody.body === added && added.parentNode === noBody.documentElement;

    var descriptor = Object.getOwnPropertyDescriptor(Document.prototype, "body");
    globalThis.__bodyReport = JSON.stringify({
      replaced: replaced,
      threw: threw,
      nullThrew: nullThrew,
      stringThrew: stringThrew,
      framesetAccepted: framesetAccepted,
      nestedBodyIgnored: nestedBodyIgnored,
      inserted: inserted,
      hasSetter: !!descriptor && typeof descriptor.set === "function",
    });
  })();
</script>`;

test("Document.body setter replaces or inserts a body element", async ({ page, cdpSession }) => {
  await setContent(page, html, { waitUntil: "domcontentloaded" });
  expect(await readJsonReport(cdpSession, "globalThis.__bodyReport")).toEqual({
    replaced: true,
    threw: true,
    nullThrew: true,
    stringThrew: true,
    framesetAccepted: true,
    nestedBodyIgnored: true,
    inserted: true,
    hasSetter: true,
  });
}, 60_000);

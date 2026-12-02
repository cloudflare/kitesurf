// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Document.prototype owns the ParentNode members plus defaultView, timeline and
// getAnimations, so feature detection through the interface sees them on a
// created document too.
// https://dom.spec.whatwg.org/#interface-document
import { expect, test } from "./harness";
import { setContent } from "./set-content";
import { readJsonReport } from "./eval-report";

const html = `<script>
  (function () {
    var proto = Document.prototype;
    var names = [
      "children",
      "firstElementChild",
      "lastElementChild",
      "childElementCount",
      "defaultView",
      "timeline",
      "getAnimations",
    ];
    var own = names.map(function (n) {
      return Object.prototype.hasOwnProperty.call(proto, n);
    });
    var doc = document.implementation.createHTMLDocument("t");
    var child = doc.createElement("p");
    doc.documentElement.appendChild(child);
    globalThis.__docProtoReport = JSON.stringify({
      own: own,
      children: doc.children.length,
      first: doc.firstElementChild && doc.firstElementChild.localName,
      last: doc.lastElementChild && doc.lastElementChild.localName,
      count: doc.childElementCount,
      view: doc.defaultView,
      timeline: typeof doc.timeline,
      animations: Array.isArray(doc.getAnimations()),
    });
  })();
</script>`;

test("Document.prototype owns its ParentNode and timeline members", async ({
  page,
  cdpSession,
}) => {
  await setContent(page, html, { waitUntil: "domcontentloaded" });
  expect(await readJsonReport(cdpSession, "globalThis.__docProtoReport")).toEqual({
    own: [true, true, true, true, true, true, true],
    children: 1,
    first: "html",
    last: "html",
    count: 1,
    view: null,
    timeline: "object",
    animations: true,
  });
}, 60_000);

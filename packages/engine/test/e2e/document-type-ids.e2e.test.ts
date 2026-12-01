// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// DocumentType.publicId and systemId are prototype accessors, so the values
// survive for every doctype, and cloneNode keeps them.
// https://dom.spec.whatwg.org/#interface-documenttype
import { expect, test } from "./harness";
import { setContent } from "./set-content";
import { readJsonReport } from "./eval-report";

const html = `<script>
  (function () {
    var proto = DocumentType.prototype;
    var pd = Object.getOwnPropertyDescriptor(proto, "publicId");
    var sd = Object.getOwnPropertyDescriptor(proto, "systemId");
    var doc = document.implementation.createHTMLDocument("t");
    var dt = doc.implementation.createDocumentType("html", "pub", "sys");
    var clone = dt.cloneNode();
    globalThis.__doctypeReport = JSON.stringify({
      publicGetter: !!pd && typeof pd.get === "function",
      systemGetter: !!sd && typeof sd.get === "function",
      values: [dt.name, dt.publicId, dt.systemId],
      clone: [clone.name, clone.publicId, clone.systemId],
      tree: [doc.doctype.name, doc.doctype.publicId, doc.doctype.systemId],
    });
  })();
</script>`;

test("DocumentType.publicId and systemId are prototype accessors", async ({ page, cdpSession }) => {
  await setContent(page, html, { waitUntil: "domcontentloaded" });
  expect(await readJsonReport(cdpSession, "globalThis.__doctypeReport")).toEqual({
    publicGetter: true,
    systemGetter: true,
    values: ["html", "pub", "sys"],
    clone: ["html", "pub", "sys"],
    tree: ["html", "", ""],
  });
}, 60_000);

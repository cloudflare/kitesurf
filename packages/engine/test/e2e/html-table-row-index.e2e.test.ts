// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// HTMLTableRowElement.rowIndex counts rows in the table and
// sectionRowIndex counts rows in the parent section; both are -1 when the row
// has no table or section parent.
// https://html.spec.whatwg.org/#the-tr-element
import { expect, test } from "./harness";
import { setContent } from "./set-content";
import { readJsonReport } from "./eval-report";

const html = `<script>
  (function () {
    var table = document.createElement("table");
    var thead = document.createElement("thead");
    var head1 = document.createElement("tr");
    var head2 = document.createElement("tr");
    thead.appendChild(head1);
    thead.appendChild(head2);
    table.appendChild(thead);
    var tbody = document.createElement("tbody");
    var body1 = document.createElement("tr");
    var body2 = document.createElement("tr");
    tbody.appendChild(body1);
    tbody.appendChild(body2);
    table.appendChild(tbody);

    var direct = document.createElement("table");
    var directRow = document.createElement("tr");
    direct.appendChild(directRow);

    var orphan = document.createElement("tr");

    var mixed = document.createElement("table");
    var footRow = mixed.appendChild(document.createElement("tfoot")).appendChild(document.createElement("tr"));
    var bodyRow = mixed.appendChild(document.createElement("tbody")).appendChild(document.createElement("tr"));
    var tableRow = mixed.appendChild(document.createElement("tr"));

    globalThis.__rowReport = JSON.stringify({
      indexes: [head1.rowIndex, head2.rowIndex, body1.rowIndex, body2.rowIndex],
      sections: [head1.sectionRowIndex, head2.sectionRowIndex, body1.sectionRowIndex, body2.sectionRowIndex],
      direct: [directRow.rowIndex, directRow.sectionRowIndex],
      mixedIndexes: [footRow.rowIndex, bodyRow.rowIndex, tableRow.rowIndex],
      mixedSections: [footRow.sectionRowIndex, bodyRow.sectionRowIndex, tableRow.sectionRowIndex],
      orphan: [orphan.rowIndex, orphan.sectionRowIndex],
    });
  })();
</script>`;

test("rowIndex and sectionRowIndex count the table and section rows", async ({
  page,
  cdpSession,
}) => {
  await setContent(page, html, { waitUntil: "domcontentloaded" });
  expect(await readJsonReport(cdpSession, "globalThis.__rowReport")).toEqual({
    indexes: [0, 1, 2, 3],
    sections: [0, 1, 0, 1],
    direct: [0, 0],
    mixedIndexes: [2, 0, 1],
    mixedSections: [0, 0, 1],
    orphan: [-1, -1],
  });
}, 60_000);

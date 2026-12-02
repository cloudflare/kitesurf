// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// HTMLTableElement exposes its caption, head, foot and body sections with the
// HTML insertion rules: caption first, thead before any non-caption,
// non-colgroup child, tfoot and tbody appended, and live tBodies.
// https://html.spec.whatwg.org/#the-table-element
import { expect, test } from "./harness";
import { setContent } from "./set-content";
import { readJsonReport } from "./eval-report";

const html = `<script>
  (function () {
    var table = document.createElement("table");
    var caption = table.createCaption();
    var thead = table.createTHead();
    var tfoot = table.createTFoot();
    var tbody = table.createTBody();
    table.appendChild(document.createElement("tbody"));
    var created = {
      caption: [caption.localName, table.caption === caption],
      thead: [thead.localName, table.tHead === thead],
      tfoot: [tfoot.localName, table.tFoot === tfoot],
      tbody: tbody.localName,
      bodies: table.tBodies.length,
      order: Array.from(table.children).map(function (c) { return c.localName; }),
    };

    var setter = document.createElement("table");
    setter.appendChild(document.createTextNode(" "));
    var first = document.createElement("caption");
    setter.caption = first;
    var second = document.createElement("caption");
    setter.caption = second;
    var replaced =
      setter.caption === second && first.parentNode === null && setter.firstChild === second;

    var threw = false;
    try { setter.caption = document.createElement("div"); } catch (e) {
      threw = e instanceof TypeError;
    }

    var foreignThrew = false;
    try {
      setter.caption = document.createElementNS("http://www.example.com", "caption");
    } catch (e) {
      foreignThrew = e instanceof TypeError;
    }

    var nullNoop = false;
    setter.caption = null;
    nullNoop = setter.caption === null && second.parentNode === null;

    var section = document.createElement("table");
    var head = document.createElement("thead");
    section.tHead = head;
    var head2 = document.createElement("thead");
    section.tHead = head2;
    var headReplaced = section.tHead === head2 && head.parentNode === null;
    section.deleteTHead();
    var headDeleted = section.tHead === null;
    var foot = section.createTFoot();
    section.deleteTFoot();
    var footDeleted = section.tFoot === null && foot.parentNode === null;
    var cap = section.createCaption();
    section.deleteCaption();
    var capDeleted = section.caption === null && cap.parentNode === null;

    var headTypeError = false;
    try { section.tHead = document.createElement("div"); } catch (e) {
      headTypeError = e instanceof TypeError;
    }
    var headHierarchy = false;
    try { section.tHead = document.createElement("tbody"); } catch (e) {
      headHierarchy = e.name === "HierarchyRequestError";
    }

    var orderTable = document.createElement("table");
    orderTable.appendChild(document.createElement("tbody"));
    var afterBody = orderTable.appendChild(document.createElement("thead"));
    orderTable.createTBody();
    var bodyInserted =
      orderTable.children[1].localName === "tbody" && orderTable.children[2] === afterBody;

    var colTable = document.createElement("table");
    colTable.appendChild(document.createElement("caption"));
    colTable.appendChild(document.createElement("colgroup"));
    colTable.appendChild(document.createElement("tbody"));
    colTable.createTHead();
    var colgroupOrder = Array.from(colTable.children).map(function (c) { return c.localName; });

    globalThis.__tableReport = JSON.stringify({
      created: created,
      replaced: replaced,
      threw: threw,
      foreignThrew: foreignThrew,
      nullNoop: nullNoop,
      headReplaced: headReplaced,
      headDeleted: headDeleted,
      footDeleted: footDeleted,
      capDeleted: capDeleted,
      headTypeError: headTypeError,
      headHierarchy: headHierarchy,
      bodyInserted: bodyInserted,
      colgroupOrder: colgroupOrder,
    });
  })();
</script>`;

test("HTMLTableElement exposes live sections with the HTML insertion rules", async ({
  page,
  cdpSession,
}) => {
  await setContent(page, html, { waitUntil: "domcontentloaded" });
  expect(await readJsonReport(cdpSession, "globalThis.__tableReport")).toEqual({
    created: {
      caption: ["caption", true],
      thead: ["thead", true],
      tfoot: ["tfoot", true],
      tbody: "tbody",
      bodies: 2,
      order: ["caption", "thead", "tfoot", "tbody", "tbody"],
    },
    replaced: true,
    threw: true,
    foreignThrew: true,
    nullNoop: true,
    headReplaced: true,
    headDeleted: true,
    footDeleted: true,
    capDeleted: true,
    headTypeError: true,
    headHierarchy: true,
    bodyInserted: true,
    colgroupOrder: ["caption", "colgroup", "thead", "tbody"],
  });
}, 60_000);

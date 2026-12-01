// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// closedBy returns the computed closed-by state: a missing or invalid value reads as "none" for
// a non-modal dialog and "closerequest" for a modal one; known keywords read lowercased, and the
// setter writes its input unchanged.
// https://html.spec.whatwg.org/#dom-dialog-closedby
import { expect, test } from "./harness";
import { setContent } from "./set-content";
import { readJsonReport } from "./eval-report";

const html = `<script>
  (function () {
    var read = function (value) {
      var dialog = document.createElement("dialog");
      dialog.setAttribute("closedby", value);
      return { closedBy: dialog.closedBy, attribute: dialog.getAttribute("closedby") };
    };
    var dialog = document.createElement("dialog");
    dialog.closedBy = "any";

    var modal = document.createElement("dialog");
    document.body.appendChild(modal);
    modal.showModal();
    var modalMissing = modal.closedBy;
    modal.close();

    var modalNone = document.createElement("dialog");
    modalNone.setAttribute("closedby", "none");
    document.body.appendChild(modalNone);
    modalNone.showModal();
    var modalExplicitNone = modalNone.closedBy;
    modalNone.close();

    var nonModal = document.createElement("dialog");
    nonModal.setAttribute("closedby", "any");
    document.body.appendChild(nonModal);
    nonModal.show();
    var nonModalAny = nonModal.closedBy;

    globalThis.__closedByReport = JSON.stringify({
      missing: document.createElement("dialog").closedBy,
      read: ["ANY", "closerequest", "bogus", ""].map(read),
      written: dialog.getAttribute("closedby"),
      computed: { modalMissing: modalMissing, modalExplicitNone: modalExplicitNone, nonModalAny: nonModalAny },
    });
  })();
</script>`;

test("closedBy reflects the closedby enumerated attribute", async ({ page, cdpSession }) => {
  await setContent(page, html, { waitUntil: "domcontentloaded" });
  expect(await readJsonReport(cdpSession, "globalThis.__closedByReport")).toEqual({
    missing: "none",
    read: [
      { closedBy: "any", attribute: "ANY" },
      { closedBy: "closerequest", attribute: "closerequest" },
      { closedBy: "none", attribute: "bogus" },
      { closedBy: "none", attribute: "" },
    ],
    written: "any",
    computed: { modalMissing: "closerequest", modalExplicitNone: "none", nonModalAny: "any" },
  });
}, 60_000);

// Negative control: closedBy must not disturb the open attribute or the dialog
// methods that already track it.
const methodsHtml = `<script>
  (function () {
    var out = {};
    var dialog = document.createElement("dialog");
    document.body.appendChild(dialog);
    out.initialOpen = dialog.open;

    dialog.show();
    out.afterShow = dialog.open;

    try { dialog.showModal(); out.showModalOnOpen = "ok"; }
    catch (e) { out.showModalOnOpen = e.name; }

    dialog.close("kept");
    out.afterClose = dialog.open;
    out.returnValue = dialog.returnValue;

    dialog.requestClose();
    out.requestCloseOnClosed = dialog.open;

    dialog.show();
    dialog.requestClose();
    out.requestCloseOnOpen = dialog.open;

    globalThis.__dialogMethodsReport = JSON.stringify(out);
  })();
</script>`;

test("open and the dialog methods are unchanged", async ({ page, cdpSession }) => {
  await setContent(page, methodsHtml, { waitUntil: "domcontentloaded" });
  expect(await readJsonReport(cdpSession, "globalThis.__dialogMethodsReport")).toEqual({
    initialOpen: false,
    afterShow: true,
    showModalOnOpen: "InvalidStateError",
    afterClose: false,
    returnValue: "kept",
    requestCloseOnClosed: false,
    requestCloseOnOpen: false,
  });
}, 60_000);

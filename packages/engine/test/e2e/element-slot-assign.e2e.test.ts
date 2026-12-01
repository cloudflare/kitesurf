// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Element.slot reflects the slot attribute, and HTMLSlotElement.assign()
// replaces the manually assigned nodes of a manual-assignment shadow root.
// https://dom.spec.whatwg.org/#dom-element-slot
// https://html.spec.whatwg.org/#dom-slot-assign
import { expect, test } from "./harness";
import { setContent } from "./set-content";
import { readJsonReport } from "./eval-report";

const html = `<script>
  (function () {
    var el = document.createElement("div");
    el.slot = "name";
    var reflected = el.getAttribute("slot");
    el.removeAttribute("slot");
    var empty = el.slot;

    var host = document.createElement("div");
    var root = host.attachShadow({ mode: "open", slotAssignment: "manual" });
    var slot = document.createElement("slot");
    root.appendChild(slot);
    var node = document.createElement("span");
    var text = document.createTextNode("t");
    slot.assign(node, node, text);
    var assigned = slot.assignedNodes().map(function (n) { return n.nodeName; });
    var elements = slot.assignedElements().map(function (n) { return n.localName; });

    var typeError = false;
    try { slot.assign(document.createComment("x")); } catch (e) { typeError = e instanceof TypeError; }

    var namedHost = document.createElement("div");
    var namedRoot = namedHost.attachShadow({ mode: "open" });
    var namedSlot = document.createElement("slot");
    namedRoot.appendChild(namedSlot);
    var notAllowed = false;
    try { namedSlot.assign(node); } catch (e) { notAllowed = e.name === "NotAllowedError"; }

    globalThis.__slotReport = JSON.stringify({
      reflected: reflected,
      empty: empty,
      assignment: root.slotAssignment,
      assigned: assigned,
      elements: elements,
      typeError: typeError,
      notAllowed: notAllowed,
      hasAssign: typeof slot.assign === "function",
      assignLength: slot.assign.length,
    });
  })();
</script>`;

test("Element.slot reflects and HTMLSlotElement.assign sets manual nodes", async ({
  page,
  cdpSession,
}) => {
  await setContent(page, html, { waitUntil: "domcontentloaded" });
  expect(await readJsonReport(cdpSession, "globalThis.__slotReport")).toEqual({
    reflected: "name",
    empty: "",
    assignment: "manual",
    assigned: ["SPAN", "#text"],
    elements: ["span"],
    typeError: true,
    notAllowed: true,
    hasAssign: true,
    assignLength: 0,
  });
}, 60_000);

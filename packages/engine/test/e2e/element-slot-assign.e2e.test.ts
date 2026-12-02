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
    // A named-assignment root would put these children in the default slot. A
    // manual root must keep them unassigned until assign() names them.
    host.appendChild(document.createElement("span"));
    var node = document.createElement("span");
    var text = document.createTextNode("t");
    host.appendChild(node);
    host.appendChild(text);
    var beforeAssign = slot.assignedNodes().length;
    var fired = 0;
    slot.addEventListener("slotchange", function () { fired++; });
    slot.assign(node, node, text);
    var assigned = slot.assignedNodes().map(function (n) { return n.nodeName; });
    var elements = slot.assignedElements().map(function (n) { return n.localName; });

    var slot2 = document.createElement("slot");
    root.appendChild(slot2);
    slot2.assign(text);
    var reassigned =
      slot.assignedNodes().length === 1 &&
      slot.assignedNodes()[0] === node &&
      slot2.assignedNodes()[0] === text;

    var typeError = false;
    try { slot.assign(document.createComment("x")); } catch (e) { typeError = e instanceof TypeError; }

    var namedHost = document.createElement("div");
    var namedRoot = namedHost.attachShadow({ mode: "open" });
    var namedSlot = document.createElement("slot");
    namedRoot.appendChild(namedSlot);
    var notAllowed = false;
    try { namedSlot.assign(node); } catch (e) { notAllowed = e.name === "NotAllowedError"; }

    queueMicrotask(function () {
      globalThis.__slotReport = JSON.stringify({
        reflected: reflected,
        empty: empty,
        assignment: root.slotAssignment,
        beforeAssign: beforeAssign,
        assigned: assigned,
        elements: elements,
        reassigned: reassigned,
        slotchange: fired,
        typeError: typeError,
        notAllowed: notAllowed,
        hasAssign: typeof slot.assign === "function",
        assignLength: slot.assign.length,
      });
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
    beforeAssign: 0,
    assigned: ["SPAN", "#text"],
    elements: ["span"],
    reassigned: true,
    slotchange: 1,
    typeError: true,
    notAllowed: true,
    hasAssign: true,
    assignLength: 0,
  });
}, 60_000);

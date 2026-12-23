// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// show() and showModal() run the dialog focusing steps: the autofocus element, else the first
// focusable descendant, else the dialog itself. A negative tabindex is still a focusable area
// (Chrome 159 focuses #negative); a hidden or inert ancestor and a disabled fieldset are not.
// https://html.spec.whatwg.org/multipage/interactive-elements.html#dialog-focusing-steps
import { expect, test } from "./harness";
import { setContent } from "./set-content";
import { readJsonReport } from "./eval-report";

const html = `<!doctype html><html><body>
<button id="opener">open</button>
<dialog id="plain"><button id="first">one</button><input id="second"></dialog>
<dialog id="auto"><button id="before">x</button><input id="picked" autofocus></dialog>
<dialog id="empty">no controls</dialog>
<dialog id="skip"><button id="negative" tabindex="-1">neg</button><button id="next">next</button></dialog>
<dialog id="hidden"><button id="hid" hidden>h</button><div hidden><button id="ancestorHidden">h</button></div><button id="visible">s</button></dialog>
<dialog id="inert"><div inert><button id="inertChild">i</button></div><button id="afterInert">a</button></dialog>
<dialog id="fieldset"><fieldset disabled><legend>label</legend><button id="inDisabled">d</button></fieldset><button id="afterFieldset">a</button></dialog>
<dialog id="legend"><fieldset disabled><legend><button id="inLegend">l</button></legend></fieldset></dialog>
<dialog id="editable"><div id="notEditable" contenteditable="false"></div><button id="editableNext">b</button></dialog>
<dialog id="nonmodal"><button id="showButton">b</button></dialog>
<script>
  globalThis.__focus = JSON.stringify({
    plain: (function () {
      document.getElementById("plain").showModal();
      return document.activeElement.id;
    })(),
    auto: (function () {
      document.getElementById("auto").showModal();
      return document.activeElement.id;
    })(),
    empty: (function () {
      var empty = document.getElementById("empty");
      empty.showModal();
      return document.activeElement === empty ? "dialog" : document.activeElement.id;
    })(),
    skip: (function () {
      document.getElementById("skip").showModal();
      return document.activeElement.id;
    })(),
    hidden: (function () {
      document.getElementById("hidden").showModal();
      return document.activeElement.id;
    })(),
    inert: (function () {
      document.getElementById("inert").showModal();
      return document.activeElement.id;
    })(),
    fieldset: (function () {
      document.getElementById("fieldset").showModal();
      return document.activeElement.id;
    })(),
    legend: (function () {
      document.getElementById("legend").showModal();
      return document.activeElement.id;
    })(),
    editable: (function () {
      document.getElementById("editable").showModal();
      return document.activeElement.id;
    })(),
    nonmodal: (function () {
      // Close open modal dialogs first so the non-modal sibling is not inert.
      document.querySelectorAll("dialog[open]").forEach(function (d) { d.close(); });
      document.getElementById("nonmodal").show();
      return document.activeElement.id;
    })(),
  });
</script></body></html>`;

test("showModal moves focus into the dialog", async ({ page, cdpSession }) => {
  await setContent(page, html, { waitUntil: "domcontentloaded" });
  expect(await readJsonReport(cdpSession, "globalThis.__focus")).toEqual({
    plain: "first",
    auto: "picked",
    empty: "dialog",
    skip: "negative",
    hidden: "visible",
    inert: "afterInert",
    fieldset: "afterFieldset",
    legend: "inLegend",
    editable: "editableNext",
    nonmodal: "showButton",
  });
}, 60_000);

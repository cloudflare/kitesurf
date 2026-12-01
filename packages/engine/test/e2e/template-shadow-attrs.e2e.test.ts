// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// HTMLTemplateElement's declarative shadow attributes reflect their content attributes: the
// enumerated attributes lowercase known keywords (mode falls back to "", slot assignment to
// "named"), and the booleans follow attribute presence.
// https://html.spec.whatwg.org/#htmltemplateelement
import { expect, test } from "./harness";
import { setContent } from "./set-content";
import { readJsonReport } from "./eval-report";

const html = `<script>
  (function () {
    var fresh = document.createElement("template");
    var defaults = {
      mode: fresh.shadowRootMode,
      slotAssignment: fresh.shadowRootSlotAssignment,
      customElementRegistry: fresh.shadowRootCustomElementRegistry,
      delegatesFocus: fresh.shadowRootDelegatesFocus,
      clonable: fresh.shadowRootClonable,
      serializable: fresh.shadowRootSerializable,
    };

    var mode = document.createElement("template");
    mode.shadowRootMode = "open";
    var modeWritten = mode.getAttribute("shadowrootmode");
    mode.setAttribute("shadowrootmode", "OPEN");
    var modeUppercase = mode.shadowRootMode;
    mode.setAttribute("shadowrootmode", "bogus");
    var modeBogus = mode.shadowRootMode;

    var slot = document.createElement("template");
    slot.shadowRootSlotAssignment = "manual";
    var slotManual = slot.shadowRootSlotAssignment;
    slot.setAttribute("shadowrootslotassignment", "bogus");
    var slotBogus = slot.shadowRootSlotAssignment;

    var booleans = document.createElement("template");
    booleans.shadowRootDelegatesFocus = true;
    booleans.shadowRootClonable = true;
    booleans.shadowRootSerializable = true;
    var booleansSet = {
      delegatesFocus: booleans.shadowRootDelegatesFocus,
      clonable: booleans.shadowRootClonable,
      serializable: booleans.shadowRootSerializable,
      attributes: {
        delegatesFocus: booleans.getAttribute("shadowrootdelegatesfocus"),
        clonable: booleans.getAttribute("shadowrootclonable"),
        serializable: booleans.getAttribute("shadowrootserializable"),
      },
    };
    booleans.shadowRootDelegatesFocus = false;
    booleans.shadowRootClonable = false;
    booleans.shadowRootSerializable = false;
    var booleansCleared = {
      delegatesFocus: booleans.shadowRootDelegatesFocus,
      clonable: booleans.shadowRootClonable,
      serializable: booleans.shadowRootSerializable,
      attributes: {
        delegatesFocus: booleans.hasAttribute("shadowrootdelegatesfocus"),
        clonable: booleans.hasAttribute("shadowrootclonable"),
        serializable: booleans.hasAttribute("shadowrootserializable"),
      },
    };

    var registry = document.createElement("template");
    registry.shadowRootCustomElementRegistry = "reg";

    globalThis.__templateShadowAttrsReport = JSON.stringify({
      defaults: defaults,
      mode: { written: modeWritten, uppercase: modeUppercase, bogus: modeBogus },
      slotAssignment: { manual: slotManual, bogus: slotBogus },
      booleans: { set: booleansSet, cleared: booleansCleared },
      customElementRegistry: registry.getAttribute("shadowrootcustomelementregistry"),
    });
  })();
</script>`;

test("declarative shadow attributes reflect their content attributes", async ({
  page,
  cdpSession,
}) => {
  await setContent(page, html, { waitUntil: "domcontentloaded" });
  expect(await readJsonReport(cdpSession, "globalThis.__templateShadowAttrsReport")).toEqual({
    defaults: {
      mode: "",
      slotAssignment: "named",
      customElementRegistry: "",
      delegatesFocus: false,
      clonable: false,
      serializable: false,
    },
    mode: { written: "open", uppercase: "open", bogus: "" },
    slotAssignment: { manual: "manual", bogus: "named" },
    booleans: {
      set: {
        delegatesFocus: true,
        clonable: true,
        serializable: true,
        attributes: { delegatesFocus: "", clonable: "", serializable: "" },
      },
      cleared: {
        delegatesFocus: false,
        clonable: false,
        serializable: false,
        attributes: { delegatesFocus: false, clonable: false, serializable: false },
      },
    },
    customElementRegistry: "reg",
  });
}, 60_000);

// Negative control: the new accessors must not disturb the template's parsed content.
const contentHtml = `<script>
  (function () {
    var template = document.createElement("template");
    template.innerHTML = "<b>from innerHTML</b>";
    globalThis.__templateContentReport = JSON.stringify({
      text: template.content.querySelector("b").textContent,
      ownChildren: template.childNodes.length,
      innerHTML: template.innerHTML,
    });
  })();
</script>`;

test("template.content and innerHTML are unchanged", async ({ page, cdpSession }) => {
  await setContent(page, contentHtml, { waitUntil: "domcontentloaded" });
  expect(await readJsonReport(cdpSession, "globalThis.__templateContentReport")).toEqual({
    text: "from innerHTML",
    ownChildren: 0,
    innerHTML: "<b>from innerHTML</b>",
  });
}, 60_000);

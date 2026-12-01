// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// ARIA element reflection keeps an explicitly set element beside an empty content attribute.
// A page write to the attribute replaces it, and each aria-* list keeps its own elements.
// https://w3c.github.io/aria/#idl-interface-AriaMixin
import { expect, test } from "./harness";
import { setContent } from "./set-content";
import { readJsonReport } from "./eval-report";

const html = `<!doctype html><title>t</title>
<div id="x"></div>
<div id="a">a</div>
<div id="b">b</div>
<div id="c">c</div>
<script>
  (function () {
    var x = document.getElementById("x");
    var a = document.getElementById("a");
    var b = document.getElementById("b");
    var c = document.getElementById("c");

    x.ariaActiveDescendantElement = a;
    var singleExplicit =
      x.ariaActiveDescendantElement === a && x.getAttribute("aria-activedescendant") === "";
    x.setAttribute("aria-activedescendant", "b");
    var singleAfterAttribute = x.ariaActiveDescendantElement === b;
    x.ariaActiveDescendantElement = a;
    x.removeAttribute("aria-activedescendant");
    var singleAfterRemoval = x.ariaActiveDescendantElement === null;

    x.ariaControlsElements = [a];
    x.ariaLabelledByElements = [b];
    var controls = x.ariaControlsElements;
    var labelledBy = x.ariaLabelledByElements;
    x.setAttribute("aria-controls", "c");
    var controlsAfterAttribute = x.ariaControlsElements;

    globalThis.__ariaReport = JSON.stringify({
      singleExplicit: singleExplicit,
      singleAfterAttribute: singleAfterAttribute,
      singleAfterRemoval: singleAfterRemoval,
      controls: controls.length === 1 && controls[0] === a,
      labelledBy: labelledBy.length === 1 && labelledBy[0] === b,
      controlsAfterAttribute: controlsAfterAttribute.length === 1 && controlsAfterAttribute[0] === c,
    });
  })();
</script>`;

test("explicit ARIA element reflection is replaced by an attribute write", async ({
  page,
  cdpSession,
}) => {
  await setContent(page, html, { waitUntil: "domcontentloaded" });
  expect(await readJsonReport(cdpSession, "globalThis.__ariaReport")).toEqual({
    singleExplicit: true,
    singleAfterAttribute: true,
    singleAfterRemoval: true,
    controls: true,
    labelledBy: true,
    controlsAfterAttribute: true,
  });
}, 60_000);

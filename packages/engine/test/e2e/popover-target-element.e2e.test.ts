// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// popoverTargetElement stores an explicitly set element and writes an empty popovertarget
// attribute, so a target without an id, or whose id later changes, still resolves.
// https://html.spec.whatwg.org/multipage/common-dom-interfaces.html
// #reflecting-content-attributes-in-idl-attributes:element
import { expect, test } from "./harness";
import { setContent } from "./set-content";
import { readJsonReport } from "./eval-report";

const html = `<!doctype html><title>t</title>
<button id="opener">open</button>
<div id="target">popover</div>
<div id="other">other</div>
<script>
  (function () {
    var opener = document.getElementById("opener");
    var target = document.getElementById("target");
    var other = document.getElementById("other");

    opener.popoverTargetElement = target;
    var explicit = opener.popoverTargetElement === target;
    var emptyAttribute = opener.getAttribute("popovertarget") === "";

    target.removeAttribute("id");
    var withoutId = opener.popoverTargetElement === target;

    target.setAttribute("id", "renamed");
    var renamed = opener.popoverTargetElement === target;

    opener.setAttribute("popovertarget", "other");
    var afterAttribute = opener.popoverTargetElement === other;

    opener.popoverTargetElement = target;
    opener.removeAttribute("popovertarget");
    var afterRemoval = opener.popoverTargetElement === null;

    globalThis.__popoverTargetReport = JSON.stringify({
      explicit: explicit,
      emptyAttribute: emptyAttribute,
      withoutId: withoutId,
      renamed: renamed,
      afterAttribute: afterAttribute,
      afterRemoval: afterRemoval,
    });
  })();
</script>`;

test("popoverTargetElement keeps an explicitly set target", async ({ page, cdpSession }) => {
  await setContent(page, html, { waitUntil: "domcontentloaded" });
  expect(await readJsonReport(cdpSession, "globalThis.__popoverTargetReport")).toEqual({
    explicit: true,
    emptyAttribute: true,
    withoutId: true,
    renamed: true,
    afterAttribute: true,
    afterRemoval: true,
  });
}, 60_000);

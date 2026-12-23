// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";

const PAGE = "data:text/html,<!doctype html><div id='t'>x</div>";

test("inline style: setProperty priority, flag in value, and the read-only computed block", async ({
  page,
}) => {
  await page.goto(PAGE, { waitUntil: "domcontentloaded" });

  const r = await page.evaluate(() => {
    const t = document.getElementById("t");
    if (!t) throw new Error("#t missing from the fixture page");
    const out: Record<string, string> = {};

    t.style.setProperty("color", "red", "important");
    out.value = t.style.getPropertyValue("color");
    out.priority = t.style.getPropertyPriority("color");
    out.attribute = t.getAttribute("style") ?? "";
    out.removed = t.style.removeProperty("color");

    t.style.cssText = "color: blue";
    // An unrecognized priority leaves the declaration alone.
    t.style.setProperty("color", "red", "urgent");
    out.badPriority = t.style.getPropertyValue("color");
    // `!important` belongs in the priority argument, not in the value.
    t.style.setProperty("color", "red !important");
    out.flagInValue = t.style.getPropertyValue("color");
    t.style.color = "red !important";
    out.flagInProperty = t.style.getPropertyValue("color");
    // The optional priority defaults to "" and matches "important" case-insensitively.
    t.style.setProperty("color", "red");
    out.defaultPriority = t.style.getPropertyPriority("color");
    t.style.setProperty("color", "red", "IMPORTANT");
    out.upperPriority = t.style.getPropertyPriority("color");
    out.computedCssText = getComputedStyle(t).cssText;
    return out;
  });

  expect(r.value).toBe("red");
  expect(r.priority).toBe("important");
  expect(r.attribute).toBe("color: red !important;");
  expect(r.removed).toBe("red");
  expect(r.badPriority).toBe("blue");
  expect(r.flagInValue).toBe("blue");
  expect(r.flagInProperty).toBe("blue");
  expect(r.defaultPriority).toBe("");
  expect(r.upperPriority).toBe("important");
  expect(r.computedCssText).toBe("");
});

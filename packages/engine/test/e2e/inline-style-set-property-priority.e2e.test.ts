// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Element.style.setProperty ignored its priority argument and removeProperty
// returned the raw declaration including " !important", so an inline
// !important declaration lost the cascade to an author !important rule.
import { expect, test } from "./harness";
import { setContent } from "./set-content";

const MARKUP = `<!doctype html><style>
  div { color: rgb(255, 0, 0) !important; --bg: rgb(255, 0, 0) !important; }
</style><div id="t">x</div>`;

test("inline style setProperty honors priority and removeProperty strips it", async ({ page }) => {
  await setContent(page, MARKUP);

  const r = await page.evaluate(() => {
    const t = document.getElementById("t");
    if (!t) throw new Error("#t missing from the fixture page");
    const out: Record<string, string> = {};

    t.style.setProperty("color", "rgb(0, 128, 0)", "important");
    out.colorPriority = t.style.getPropertyPriority("color");
    out.colorValue = t.style.getPropertyValue("color");
    out.colorCssText = t.style.cssText;
    out.colorComputed = getComputedStyle(t).color;

    // The priority keyword is ASCII case-insensitive.
    t.style.setProperty("--bg", "rgb(0, 128, 0)", "IMPORTANT");
    out.bgPriority = t.style.getPropertyPriority("--bg");
    out.bgValue = t.style.getPropertyValue("--bg").trim();
    out.bgCssText = t.style.cssText;
    out.bgComputed = getComputedStyle(t).getPropertyValue("--bg").trim();

    // A normal-priority write replaces the !important declaration.
    t.style.setProperty("color", "blue");
    out.normalPriority = t.style.getPropertyPriority("color");
    out.normalValue = t.style.getPropertyValue("color");

    // removeProperty returns the value without " !important".
    t.style.setProperty("color", "rgb(0, 128, 0)", "important");
    out.removed = t.style.removeProperty("color");
    out.afterRemovePriority = t.style.getPropertyPriority("color");
    out.afterRemoveValue = t.style.getPropertyValue("color");

    // An invalid priority is a no-op.
    t.style.setProperty("color", "rgb(0, 128, 0)", "important");
    t.style.setProperty("color", "blue", "bogus");
    out.invalidPriorityValue = t.style.getPropertyValue("color");
    out.invalidPriorityPrio = t.style.getPropertyPriority("color");
    t.style.setProperty("--bg", "blue", "invalid");
    out.invalidBgValue = t.style.getPropertyValue("--bg").trim();
    out.invalidBgPrio = t.style.getPropertyPriority("--bg");

    // An empty value removes even when the priority is invalid.
    t.style.setProperty("color", "", "bogus");
    out.emptyInvalidValue = t.style.getPropertyValue("color");
    out.emptyInvalidPrio = t.style.getPropertyPriority("color");

    // An invalid value keeps the previous declaration and its priority.
    t.style.setProperty("color", "rgb(0, 128, 0)", "important");
    t.style.setProperty("color", "not-a-color", "important");
    out.invalidValueValue = t.style.getPropertyValue("color");
    out.invalidValuePrio = t.style.getPropertyPriority("color");

    // A value that carries its own !important is rejected: importance comes
    // from the priority argument.
    t.style.setProperty("color", "blue !important");
    out.valueImportantValue = t.style.getPropertyValue("color");
    out.valueImportantPrio = t.style.getPropertyPriority("color");

    // A shorthand is important when all of its longhands are.
    t.style.setProperty("margin", "1px 2px", "important");
    out.marginPriority = t.style.getPropertyPriority("margin");

    // Direct property assignment still writes a normal-priority value.
    t.style.color = "blue";
    out.directValue = t.style.getPropertyValue("color");
    out.directPrio = t.style.getPropertyPriority("color");

    return out;
  });

  expect(r.colorPriority).toBe("important");
  expect(r.colorValue).toBe("rgb(0, 128, 0)");
  expect(r.colorCssText).toContain("color: rgb(0, 128, 0) !important");
  expect(r.colorComputed).toBe("rgb(0, 128, 0)");

  expect(r.bgPriority).toBe("important");
  expect(r.bgValue).toBe("rgb(0, 128, 0)");
  expect(r.bgCssText).toContain("--bg: rgb(0, 128, 0) !important");
  expect(r.bgComputed).toBe("rgb(0, 128, 0)");

  expect(r.normalPriority).toBe("");
  expect(r.normalValue).toBe("blue");

  expect(r.removed).toBe("rgb(0, 128, 0)");
  expect(r.afterRemovePriority).toBe("");
  expect(r.afterRemoveValue).toBe("");

  expect(r.invalidPriorityValue).toBe("rgb(0, 128, 0)");
  expect(r.invalidPriorityPrio).toBe("important");
  expect(r.invalidBgValue).toBe("rgb(0, 128, 0)");
  expect(r.invalidBgPrio).toBe("important");

  expect(r.emptyInvalidValue).toBe("");
  expect(r.emptyInvalidPrio).toBe("");

  expect(r.invalidValueValue).toBe("rgb(0, 128, 0)");
  expect(r.invalidValuePrio).toBe("important");

  expect(r.valueImportantValue).toBe("rgb(0, 128, 0)");
  expect(r.valueImportantPrio).toBe("important");

  expect(r.marginPriority).toBe("important");

  expect(r.directValue).toBe("blue");
  expect(r.directPrio).toBe("");
});

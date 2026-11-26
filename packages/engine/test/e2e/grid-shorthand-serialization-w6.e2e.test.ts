// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Element.style cached the authored `grid` shorthand and kept returning it
// after a longhand override made the value non-roundtrippable. WPT
// css-grid/parsing/grid-shorthand-serialization.html expects an empty string.
import { expect, test } from "./harness";

const PAGE = "data:text/html,<!doctype html><div id='t'>x</div>";

test("grid shorthand serializes only while its longhands roundtrip", async ({ page }) => {
  await page.goto(PAGE, { waitUntil: "domcontentloaded" });

  const r = await page.evaluate(() => {
    const t = document.getElementById("t");
    if (!t) throw new Error("#t missing from the fixture page");
    const out: Record<string, string> = {};

    const reset = () => {
      t.style.cssText = "";
    };

    reset();
    t.style.cssText =
      'grid: auto-flow auto / 100px 100px; grid-template-areas: "one two" "three four"';
    out.cssTextAreas = t.style.grid;

    reset();
    t.style.grid = "auto-flow auto / 100px 100px";
    t.style.gridTemplateAreas = '"one two" "three four"';
    out.propertyAreas = t.style.grid;

    reset();
    t.style.grid = "100px / 200px";
    t.style.gridAutoRows = "50px";
    out.autoRows = t.style.grid;

    reset();
    t.style.cssText = "grid: 30px 40px / 50px 60px";
    t.style.gridAutoFlow = "column";
    out.autoFlow = t.style.grid;

    reset();
    t.style.cssText = "grid: auto-flow 1px / 2px";
    t.style.gridAutoFlow = "inherit";
    out.inherit = t.style.grid;

    reset();
    t.style.cssText = "grid: auto-flow 1px / 2px";
    t.style.gridAutoColumns = "3px";
    out.autoColumns = t.style.grid;

    reset();
    t.style.cssText = "grid: 1px / auto-flow 2px";
    t.style.gridAutoRows = "3px";
    out.autoRowsColumnFlow = t.style.grid;

    reset();
    t.style.cssText = "grid: none / auto-flow 1px";
    t.style.gridTemplateColumns = "3px";
    out.templateColumns = t.style.grid;

    reset();
    t.style.cssText = "grid: auto-flow 1px / none";
    t.style.gridTemplateRows = "3px";
    out.templateRows = t.style.grid;

    reset();
    t.style.cssText = "grid: 100px / 200px";
    t.style.cssText = "grid-template-columns: 100px";
    out.cssTextReplaced = t.style.grid;

    reset();
    t.style.cssText = "grid: 100px / 200px";
    t.style.cssText = "color: red";
    out.cssTextUnrelated = t.style.grid;

    // Negative controls: representable values keep serializing.
    reset();
    t.style.cssText = "grid: 100px / 200px";
    out.templateGrid = t.style.grid;

    reset();
    t.style.cssText = "grid: auto-flow / 10px";
    t.style.gridTemplateRows = "20px";
    out.representableRowsOverride = t.style.grid;

    reset();
    t.style.cssText = "grid: 1px / 2px";
    t.style.gridAutoFlow = "row";
    out.representableFlowOverride = t.style.grid;

    reset();
    t.style.cssText = "grid: auto-flow / 10px";
    t.style.gridTemplateColumns = "repeat(2, 20px)";
    out.representableColumnsOverride = t.style.grid;

    reset();
    t.style.cssText = "margin: 10px";
    out.margin = t.style.margin;

    return out;
  });

  expect(r.cssTextAreas).toBe("");
  expect(r.propertyAreas).toBe("");
  expect(r.autoRows).toBe("");
  expect(r.autoFlow).toBe("");
  expect(r.inherit).toBe("");
  expect(r.autoColumns).toBe("");
  expect(r.autoRowsColumnFlow).toBe("");
  expect(r.templateColumns).toBe("");
  expect(r.templateRows).toBe("");
  expect(r.cssTextReplaced).toBe("");
  expect(r.cssTextUnrelated).toBe("");
  expect(r.templateGrid).toBe("100px / 200px");
  expect(r.representableRowsOverride).toBe("20px / 10px");
  expect(r.representableFlowOverride).toBe("1px / 2px");
  expect(r.representableColumnsOverride).toBe("none / repeat(2, 20px)");
  expect(r.margin).toBe("10px");
});

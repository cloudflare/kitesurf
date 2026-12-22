// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";

// A paragraph with the same font and width as a field says where the letters of the field are, as
// no range can select text inside a field.
const PAGE = `<!doctype html><style>
  body { margin: 0 }
  input, textarea, p { position: absolute; left: 20px; width: 160px; margin: 0; padding: 0;
    border: 0; font: 20px/30px sans-serif; white-space: pre-wrap; overflow-wrap: break-word }
  input { top: 10px; height: 30px }
  textarea { top: 60px; height: 90px }
  p { top: 200px }
</style><input id="input"><textarea id="textarea"></textarea><p id="letters"></p>`;

test("text typed after a click goes between the clicked letters", async ({ page }) => {
  await setContent(page, PAGE);
  const cases: Array<["input" | "textarea", string, number]> = [
    ["input", "Will iii mmm", 2],
    ["input", "Will iii mmm", 7],
    ["input", "Will iii mmm", 10],
    ["textarea", "Will the milliner limit it", 1],
    ["textarea", "Will the milliner limit it", 12],
    ["textarea", "Will the milliner limit it", 23],
  ];
  for (const [id, value, offset] of cases) {
    const point = await page.evaluate(
      (fieldId, text, start) => {
        const field = document.getElementById(fieldId) as HTMLInputElement;
        const letters = document.getElementById("letters")!;
        field.value = text;
        letters.textContent = text;
        const range = document.createRange();
        range.setStart(letters.firstChild!, start);
        range.setEnd(letters.firstChild!, start + 1);
        const letter = range.getBoundingClientRect();
        const down = field.getBoundingClientRect().top - letters.getBoundingClientRect().top;
        return { x: letter.left + 1, y: letter.top + letter.height / 2 + down };
      },
      id,
      value,
      offset,
    );
    await page.mouse.click(point.x, point.y);
    await page.keyboard.type("|");
    const typed = await page.$eval(`#${id}`, (field) => (field as HTMLInputElement).value);
    expect(typed, `${id} at ${offset}`).toBe(`${value.slice(0, offset)}|${value.slice(offset)}`);
  }
}, 120_000);

test("a field scrolls to the typed end and back to its start on blur", async ({ page }) => {
  await setContent(page, PAGE);
  const value = "Will the milliner limit immense illumination";
  await page.click("#input");
  await page.keyboard.type(value);
  const scrollLeft = () => page.$eval("#input", (field) => field.scrollLeft);
  expect(await scrollLeft()).toBeGreaterThan(0);

  await page.mouse.click(178, 25);
  await page.keyboard.type("|");
  expect(await page.$eval("#input", (field) => (field as HTMLInputElement).value)).toBe(
    `${value}|`,
  );

  await page.evaluate(() => document.getElementById("input")!.blur());
  expect(await scrollLeft()).toBe(0);
}, 120_000);

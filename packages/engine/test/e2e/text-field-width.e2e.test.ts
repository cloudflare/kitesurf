// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";

// The width counts average character advances of the default sans face at 13.3333px, and one
// character is as wide as the widest of the face. Padding and border add 4px per side.
test("a text field with no width is as wide as its size attribute", async ({ page }) => {
  await setContent(
    page,
    `<style>
      body { margin: 0; font: 16px sans-serif; }
    </style>
    <div><input id="default"></div>
    <div><input id="ten" size="10"></div>
    <div><input id="zero" size="0"></div>
    <div><input id="search" type="search" size=" +10px"></div>`,
  );

  await expect(
    page.evaluate(() =>
      Object.fromEntries(
        ["default", "ten", "zero", "search"].map((id) => [
          id,
          document.getElementById(id)!.getBoundingClientRect().width,
        ]),
      ),
    ),
  ).resolves.toEqual({ default: 156, ten: 86, zero: 156, search: 86 });
}, 120_000);

test("a size set after the first layout resizes the field", async ({ page }) => {
  await setContent(
    page,
    `<style>
      body { margin: 0; font: 16px sans-serif; }
    </style>
    <div><input id="late"></div>
    <div><input id="early" size="5"></div>
    <div style="width: 200px"><input id="boxed" size="60"></div>`,
  );

  await expect(
    page.evaluate(() => {
      const late = document.getElementById("late") as HTMLInputElement;
      const width = (id: string): number =>
        document.getElementById(id)!.getBoundingClientRect().width;
      const before = width("late");
      late.size = 5;
      const resized = width("late");
      late.removeAttribute("size");
      return { before, resized, early: width("early"), restored: width("late") };
    }),
  ).resolves.toEqual({ before: 156, resized: 51, early: 51, restored: 156 });

  // A narrow container does not shrink a field: it is as wide as one with room.
  const [boxed, free] = await page.evaluate(() => {
    const late = document.getElementById("late") as HTMLInputElement;
    late.size = 60;
    const width = (id: string): number =>
      document.getElementById(id)!.getBoundingClientRect().width;
    return [width("boxed"), width("late")];
  });
  expect(boxed).toBeGreaterThan(200);
  expect(boxed).toBe(free);
}, 120_000);

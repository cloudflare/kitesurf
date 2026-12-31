// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "../harness";
import { decodePng, sample, near } from "./png";

test("iframe-bitmap-paint", async ({ page }) => {
  const response = await page.goto("http://localhost:8787/__fixtures/iframe-bitmap.html", {
    waitUntil: "load",
    timeout: 30000,
  });
  expect(response?.status(), "the host document loaded").toBe(200);
  const box = await page.evaluate(() => {
    const el = document.querySelector("iframe#tgt");
    if (!el) return null;
    const rect = el.getBoundingClientRect();
    return { x: rect.x, y: rect.y, width: rect.width, height: rect.height };
  });
  expect(box, "the iframe is laid out at its box").toEqual({
    x: 20,
    y: 20,
    width: 200,
    height: 150,
  });

  const shot = new Uint8Array(await page.screenshot({ type: "png" }));
  const png = decodePng(shot);

  const cases: Array<[string, number, number, [number, number, number]]> = [
    ["iframe center red", 120, 95, [255, 0, 0]],
    ["iframe top-left red", 25, 25, [255, 0, 0]],
    ["iframe bottom-right red", 215, 165, [255, 0, 0]],
    ["outside iframe (right) white", 300, 95, [255, 255, 255]],
    ["outside iframe (below) white", 120, 200, [255, 255, 255]],
  ];
  for (const [label, x, y, want] of cases) {
    const got = sample(png, x, y);
    expect(
      near(got, want),
      `${label} @(${x},${y}): got rgb(${got.join(",")}) want rgb(${want.join(",")})`,
    ).toBe(true);
  }
});

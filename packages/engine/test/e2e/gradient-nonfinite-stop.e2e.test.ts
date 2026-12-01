// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// An out-of-range stop such as color(srgb 1e20 0 0) becomes NaN in Oklab. The
// colour-space solver only stops once its error is under a tolerance, so the
// renderer looped forever and the isolate was killed. The ramp must stay finite.
import { expect, test } from "./harness";
import { setContent } from "./set-content";
import { bbox, decodePng } from "./png";

const HTML = `<!doctype html>
<style>
  body { margin: 0; background: #fff }
  .g { width: 100px; height: 100px; background: linear-gradient(red, color(srgb 1e20 0 0)) }
</style>
<div class="g"></div>`;

test("a non-finite gradient stop still paints", async ({ page }) => {
  await page.setViewport({ width: 100, height: 100 });
  await setContent(page, HTML, { waitUntil: "domcontentloaded" });

  const png = await decodePng(new Uint8Array((await page.screenshot()) as Uint8Array));
  // The gradient spans red to black, so the whole 100px box is non-white when it paints.
  const painted = bbox(png, 0, 100, (r, g, b) => r < 250 || g < 250 || b < 250);
  if (!painted) throw new Error("the gradient painted nothing");
  expect(painted.w).toBeGreaterThan(90);
  expect(painted.h).toBeGreaterThan(90);
}, 60_000);

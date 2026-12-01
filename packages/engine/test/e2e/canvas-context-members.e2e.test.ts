// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// CanvasRenderingContext2D's shadow, filter and lang state, plus reset(), isContextLost() and
// getContextAttributes(). Libraries feature-detect these before drawing with shadows or filters.

import { expect, test } from "./harness";
import { setContent } from "./set-content";

// TypeScript's lib.dom predates CanvasTextDrawingStyles.lang.
type Canvas2DWithLang = CanvasRenderingContext2D & { lang: string };

test("shadow, filter and lang state round-trips with spec defaults", async ({ page }) => {
  await setContent(page, "<canvas id=c width=16 height=16></canvas>");
  const result = await page.evaluate(() => {
    const ctx = (document.getElementById("c") as HTMLCanvasElement).getContext(
      "2d",
    ) as Canvas2DWithLang;
    const defaults = {
      shadowBlur: ctx.shadowBlur,
      shadowColor: ctx.shadowColor,
      shadowOffsetX: ctx.shadowOffsetX,
      shadowOffsetY: ctx.shadowOffsetY,
      filter: ctx.filter,
      lang: ctx.lang,
    };
    ctx.shadowBlur = 4;
    ctx.shadowColor = "#ff0000";
    ctx.shadowOffsetX = 3;
    ctx.shadowOffsetY = -2;
    ctx.filter = "blur(2px)";
    ctx.lang = "fr";
    const assigned = {
      shadowBlur: ctx.shadowBlur,
      shadowColor: ctx.shadowColor,
      shadowOffsetX: ctx.shadowOffsetX,
      shadowOffsetY: ctx.shadowOffsetY,
      filter: ctx.filter,
      lang: ctx.lang,
    };
    ctx.shadowBlur = -1;
    ctx.filter = "";
    return { defaults, assigned, afterInvalid: { shadowBlur: ctx.shadowBlur, filter: ctx.filter } };
  });
  expect(result).toEqual({
    defaults: {
      shadowBlur: 0,
      shadowColor: "rgba(0, 0, 0, 0)",
      shadowOffsetX: 0,
      shadowOffsetY: 0,
      filter: "none",
      lang: "inherit",
    },
    assigned: {
      shadowBlur: 4,
      shadowColor: "#ff0000",
      shadowOffsetX: 3,
      shadowOffsetY: -2,
      filter: "blur(2px)",
      lang: "fr",
    },
    afterInvalid: { shadowBlur: 4, filter: "blur(2px)" },
  });
});

test("isContextLost() is false and getContextAttributes() reports the defaults", async ({
  page,
}) => {
  await setContent(page, "<canvas id=c width=16 height=16></canvas>");
  const result = await page.evaluate(() => {
    const ctx = (document.getElementById("c") as HTMLCanvasElement).getContext(
      "2d",
    ) as Canvas2DWithLang;
    return { lost: ctx.isContextLost(), attributes: ctx.getContextAttributes() };
  });
  expect(result).toEqual({
    lost: false,
    attributes: {
      alpha: true,
      desynchronized: false,
      colorSpace: "srgb",
      willReadFrequently: false,
    },
  });
});

test("reset() restores the default state and clears the drawing buffer", async ({ page }) => {
  await setContent(page, "<canvas id=c width=16 height=16></canvas>");
  const result = await page.evaluate(() => {
    const ctx = (document.getElementById("c") as HTMLCanvasElement).getContext(
      "2d",
    ) as Canvas2DWithLang;
    ctx.fillStyle = "#ff0000";
    ctx.fillRect(0, 0, 16, 16);
    ctx.shadowBlur = 8;
    ctx.translate(4, 4);
    const before = Array.from(ctx.getImageData(0, 0, 1, 1).data);
    ctx.reset();
    const after = Array.from(ctx.getImageData(0, 0, 1, 1).data);
    return {
      beforeAlpha: before[3],
      afterAlpha: after[3],
      shadowBlur: ctx.shadowBlur,
      transform: ctx.getTransform().isIdentity,
    };
  });
  expect(result).toEqual({ beforeAlpha: 255, afterAlpha: 0, shadowBlur: 0, transform: true });
});

// Negative control: an unrelated canvas keeps its own state and pixels, so reset() only touches
// the context it was called on.
test("reset() leaves another canvas untouched", async ({ page }) => {
  await setContent(
    page,
    "<canvas id=a width=8 height=8></canvas><canvas id=b width=8 height=8></canvas>",
  );
  const result = await page.evaluate(() => {
    const a = (document.getElementById("a") as HTMLCanvasElement).getContext(
      "2d",
    ) as Canvas2DWithLang;
    const b = (document.getElementById("b") as HTMLCanvasElement).getContext(
      "2d",
    ) as Canvas2DWithLang;
    b.fillStyle = "#00ff00";
    b.fillRect(0, 0, 8, 8);
    b.shadowBlur = 6;
    a.reset();
    return {
      bAlpha: Array.from(b.getImageData(0, 0, 1, 1).data)[3],
      bShadowBlur: b.shadowBlur,
    };
  });
  expect(result).toEqual({ bAlpha: 255, bShadowBlur: 6 });
});

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// structuredClone drops the page ImageData prototype, and a video or SVG <image> is a
// CanvasImageSource the renderer cannot sample. Neither is an error in Chrome, so the
// canvas methods must accept both.
import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("putImageData and createImageData accept a cloned ImageData", async ({ page }) => {
  await setContent(page, `<canvas id=c width=4 height=4></canvas>`);
  const result = await page.evaluate(() => {
    const canvas = document.getElementById("c") as HTMLCanvasElement;
    const ctx = canvas.getContext("2d")!;
    ctx.fillStyle = "rgb(10, 20, 30)";
    ctx.fillRect(0, 0, 4, 4);
    const clone = structuredClone(ctx.getImageData(0, 0, 4, 4));
    const outcomes: Record<string, unknown> = {};
    try {
      ctx.putImageData(clone, 0, 0);
      outcomes.put = "ok";
    } catch (error) {
      outcomes.put = String(error);
    }
    try {
      const created = ctx.createImageData(clone);
      outcomes.created = [created.width, created.height];
    } catch (error) {
      outcomes.created = String(error);
    }
    outcomes.pixel = Array.from(ctx.getImageData(0, 0, 1, 1).data);
    return outcomes;
  });
  expect(result).toEqual({
    put: "ok",
    created: [4, 4],
    pixel: [10, 20, 30, 255],
  });
});

test("drawImage and createPattern accept a video with no frame", async ({ page }) => {
  await setContent(page, `<canvas id=c width=4 height=4></canvas>`);
  const result = await page.evaluate(() => {
    const ctx = (document.getElementById("c") as HTMLCanvasElement).getContext("2d")!;
    const video = document.createElement("video");
    const div = document.createElement("div");
    const outcomes: Record<string, unknown> = {};
    try {
      ctx.drawImage(video, 0, 0);
      outcomes.drawVideo = "ok";
    } catch (error) {
      outcomes.drawVideo = (error as Error).name;
    }
    try {
      outcomes.patternVideo = ctx.createPattern(video, "repeat") === null ? "null" : "pattern";
    } catch (error) {
      outcomes.patternVideo = (error as Error).name;
    }
    // A non-source element is still a TypeError, so the early return is not a blanket pass.
    try {
      Reflect.apply(ctx.drawImage, ctx, [div, 0, 0]);
      outcomes.drawDiv = "ok";
    } catch (error) {
      outcomes.drawDiv = (error as Error).name;
    }
    try {
      Reflect.apply(ctx.createPattern, ctx, [div, "repeat"]);
      outcomes.patternDiv = "ok";
    } catch (error) {
      outcomes.patternDiv = (error as Error).name;
    }
    return outcomes;
  });
  expect(result).toEqual({
    drawVideo: "ok",
    patternVideo: "null",
    drawDiv: "TypeError",
    patternDiv: "TypeError",
  });
});

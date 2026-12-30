// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Regression tests for issue #263: late font registration (CJK demand faces or
// FontFace.load()) calls fonts_upgraded(), which must preserve decoded
// <img src="*.svg"> elements (inline <svg> rebuilds are covered in core tests).
import type { CDPSession, Page } from "@cloudflare/puppeteer";
import { expect, test } from "./harness";
import { decodePng } from "./png";
import { setContent } from "./set-content";

const GREEN_SVG =
  "data:image/svg+xml,%3Csvg%20xmlns%3D'http%3A%2F%2Fwww.w3.org%2F2000%2Fsvg'%20width%3D'32'%20height%3D'32'%3E%3Crect%20width%3D'32'%20height%3D'32'%20fill%3D'%2316a34a'%2F%3E%3C%2Fsvg%3E";

interface ImageState {
  id: string;
  complete: boolean;
  w: number;
  h: number;
}

const EXPECTED_IMAGES: ImageState[] = [
  { id: "data-svg", complete: true, w: 32, h: 32 },
  { id: "net-svg", complete: true, w: 300, h: 150 },
];

const isRecord = (v: unknown): v is Record<string, unknown> => typeof v === "object" && v !== null;

async function fontFamilies(cdp: CDPSession): Promise<string[]> {
  const dump = await cdp.send("Kitesurf.getFontFaces");
  const targets = "byTarget" in dump ? Object.values(dump.byTarget) : [];
  return targets.flatMap((entry) => {
    if (typeof entry?.json !== "string") return [];
    const faces: unknown = JSON.parse(entry.json);
    if (!Array.isArray(faces)) return [];
    return faces.flatMap((face) =>
      isRecord(face) && typeof face.family === "string" ? [face.family] : [],
    );
  });
}

async function imageStates(page: Page): Promise<ImageState[]> {
  return page.evaluate(() =>
    Array.from(document.images).map((img) => ({
      id: img.id,
      complete: img.complete,
      w: img.naturalWidth,
      h: img.naturalHeight,
    })),
  );
}

function pixelRgb(
  png: { width: number; data: Uint8Array },
  x: number,
  y: number,
): [number, number, number] {
  const i = (y * png.width + x) * 4;
  return [png.data[i] ?? 0, png.data[i + 1] ?? 0, png.data[i + 2] ?? 0];
}

function isNearRgb(got: [number, number, number], want: [number, number, number]): boolean {
  return Math.abs(got[0] - want[0]) + Math.abs(got[1] - want[1]) + Math.abs(got[2] - want[2]) < 40;
}

function expectPaintedIcons(png: { width: number; height: number; data: Uint8Array }): void {
  expect(png.width).toBe(320);
  expect(png.height).toBe(120);
  const dataPx = pixelRgb(png, 26, 26);
  const netPx = pixelRgb(png, 80, 20);
  expect(isNearRgb(dataPx, [22, 163, 74]), `data-svg rgb(${dataPx})`).toBe(true);
  expect(isNearRgb(netPx, [128, 0, 128]), `net-svg rgb(${netPx})`).toBe(true);
}

test("SVG <img> elements stay decoded and painted after late CJK text triggers font registration", async ({
  page,
  cdpSession,
}) => {
  await page.setViewport({ width: 320, height: 120 });
  // Keep initial markup strictly ASCII so source-scan does not preload CJK.
  await setContent(
    page,
    `<!doctype html><meta charset="utf-8">
      <style>
        body { margin: 0; background: #fff; }
        #data-svg { position: absolute; left: 10px; top: 10px; width: 32px; height: 32px; }
        #net-svg { position: absolute; left: 60px; top: 10px; width: 40px; height: 20px; }
        #isl { position: absolute; left: 10px; top: 60px; }
      </style>
      <img id="data-svg" src="${GREEN_SVG}">
      <img id="net-svg" src="https://ks.invalid/__fixtures/svg-document.svg?case=viewbox">
      <div id="isl"></div>`,
  );

  await expect.poll(() => imageStates(page), { timeout: 15_000 }).toEqual(EXPECTED_IMAGES);

  const beforeFonts = await fontFamilies(cdpSession);
  expect(beforeFonts.some((f) => f.startsWith("Noto Sans CJK"))).toBe(false);

  // Insert CJK text via innerHTML without putting non-ASCII in static markup.
  await page.evaluate(() => {
    const isl = document.getElementById("isl");
    if (isl) isl.innerHTML = "<b>" + String.fromCharCode(0x7f57) + "</b>";
  });

  // Capturing drains pending demand fonts, calling fonts_upgraded() before paint.
  const png = await decodePng(new Uint8Array(await page.screenshot({ type: "png" })));

  const afterFonts = await fontFamilies(cdpSession);
  expect(afterFonts.some((f) => f.startsWith("Noto Sans CJK"))).toBe(true);
  expect(await imageStates(page)).toEqual(EXPECTED_IMAGES);
  expectPaintedIcons(png);
}, 60_000);

test("SVG <img> elements stay decoded and painted after FontFace.load()", async ({
  page,
  cdpSession,
}) => {
  await page.setViewport({ width: 320, height: 120 });
  // Use a fixtures origin so relative /__fixtures/ URLs load same-origin.
  await page.goto("https://ks.invalid/__fixtures/inline-box-model.html", {
    waitUntil: "load",
  });
  await page.evaluate((greenSvg: string) => {
    document.body.style.cssText = "margin:0;background:#fff";
    document.body.innerHTML =
      `<img id="data-svg" src="${greenSvg}" style="position:absolute;left:10px;top:10px;width:32px;height:32px">` +
      `<img id="net-svg" src="/__fixtures/svg-document.svg?case=viewbox" style="position:absolute;left:60px;top:10px;width:40px;height:20px">`;
  }, GREEN_SVG);

  await expect.poll(() => imageStates(page), { timeout: 15_000 }).toEqual(EXPECTED_IMAGES);

  const status = await page.evaluate(async () => {
    const face = new FontFace("KsSvgImgFace", 'url("/__fixtures/bungee.woff2?v=svgimg")');
    document.fonts.add(face);
    await face.load();
    return face.status;
  });
  expect(status).toBe("loaded");

  const loadedFonts = await fontFamilies(cdpSession);
  expect(loadedFonts).toContain("KsSvgImgFace");

  const png = await decodePng(new Uint8Array(await page.screenshot({ type: "png" })));
  expect(await imageStates(page)).toEqual(EXPECTED_IMAGES);
  expectPaintedIcons(png);
}, 60_000);

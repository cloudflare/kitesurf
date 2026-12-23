// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { createHash } from "node:crypto";

import { expect, test } from "./harness";
import { decodePng, type DecodedPng } from "./png";
import { setContent } from "./set-content";

// SHA-256 values captured from the unbanded renderer (PNG hashes reflect the fast PNG encoder).
const UNBANDED_RENDERER_HASHES = {
  viewportPng: "499821361b21e10aec05665d4db4fad50cb63587a18e84fee99b638869938676",
  viewportJpeg: "a4ace3c850737d3dc488c26d8de2d356fb1414f6ba8d313a55582a9033d4f663",
  tallClipPng: "3bb506b989a16d35964bfc0d4aeab4ed183b25fff033ab33f50bdd652bad5e4e",
} as const;

const VIEWPORT = { width: 1280, height: 720 };
const UNSUPPORTED_CLIP_SCALES = [0, -1, 2, Number.NaN];
const OVERSIZED_IMAGE_SIDE = 2100;

function pngDimensions(data: string): number[] {
  const bytes = Uint8Array.from(atob(data.slice(0, 32)), (byte) => byte.charCodeAt(0));
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  return [view.getUint32(16), view.getUint32(20)];
}

const tallPage = (height: number) =>
  `<body style="margin:0"><div style="width:1280px;height:${height}px;` +
  `background:linear-gradient(red,blue)"></div></body>`;

const GRADIENT_POINTS: [number, number, [number, number, number]][] = [
  [0, 0, [11, 16, 38]],
  [1200, 100, [27, 44, 107]],
  [100, 700, [21, 33, 80]],
  [640, 690, [28, 44, 108]],
];
const IMAGE_POINTS: [number, number, [number, number, number]][] = [
  [140, 550, [41, 67, 163]],
  [85, 515, [254, 251, 247]],
];
const near = (got: number[], want: number[], tolerance = 8) =>
  got.slice(0, 3).every((v, i) => Math.abs(v - (want[i] ?? 0)) <= tolerance);

function jpegSize(bytes: Uint8Array): [number, number] {
  for (let i = 2; i + 9 < bytes.length;) {
    if (bytes[i] !== 0xff) {
      i++;
      continue;
    }
    const marker = bytes[i + 1] ?? 0;
    if (marker >= 0xc0 && marker <= 0xc3)
      return [
        ((bytes[i + 7] ?? 0) << 8) | (bytes[i + 8] ?? 0),
        ((bytes[i + 5] ?? 0) << 8) | (bytes[i + 6] ?? 0),
      ];
    i += 2 + (((bytes[i + 2] ?? 0) << 8) | (bytes[i + 3] ?? 0));
  }
  throw new Error("no JPEG SOF marker");
}

test("screenshot encodings match the unbanded renderer", async ({ page, cdpSession }) => {
  await page.setViewport(VIEWPORT);
  const svg = Buffer.from(
    '<svg xmlns="http://www.w3.org/2000/svg" width="120" height="80"><defs><linearGradient id="g"><stop stop-color="#fff"/><stop offset="1" stop-color="#f0a058"/></linearGradient></defs><rect width="120" height="80" fill="url(#g)"/><circle cx="60" cy="40" r="24" fill="#2943a3"/></svg>',
  ).toString("base64");
  await setContent(
    page,
    `<!doctype html><html><head><style>
      html,body{margin:0;width:1280px;height:3000px}body{font:28px Arial,sans-serif;color:#fff;
      background:linear-gradient(135deg,#0b1026 0%,#2943a3 55%,#f0a058 100%)}
      .card{position:absolute;left:133px;top:79px;width:710px;height:360px;padding:32px;
      transform:translate(17px,11px) rotate(-2deg);border-radius:24px;
      background:linear-gradient(110deg,rgba(255,255,255,.24),rgba(10,16,38,.72))}
      img{position:absolute;left:80px;top:510px;width:120px;height:80px}
    </style></head><body><section class="card"><h1>Kitesurf screenshot identity</h1>
      <p>Text over layered gradients, a transformed card, and an embedded image.</p></section>
      <img src="data:image/svg+xml;base64,${svg}" alt="gradient image"></body></html>`,
  );
  await page.waitForFunction(`document.querySelector("img")?.naturalWidth === 120`, {
    timeout: 30_000,
  });

  const png = await cdpSession.send("Page.captureScreenshot", { format: "png" });
  const pngBytes = Buffer.from(png.data, "base64");
  expect(createHash("sha256").update(pngBytes).digest("hex"), "viewportPng SHA-256").toBe(
    UNBANDED_RENDERER_HASHES.viewportPng,
  );
  const decoded = await decodePng(Uint8Array.from(pngBytes));
  expect([decoded.width, decoded.height]).toEqual([1280, 720]);
  for (const [x, y, want] of GRADIENT_POINTS)
    expect(near(pixel(decoded, x, y), want), `gradient at ${x},${y}`).toBe(true);
  for (const [x, y, want] of IMAGE_POINTS)
    expect(near(pixel(decoded, x, y), want), `image at ${x},${y}`).toBe(true);
  // The card is painted: its interior differs from the gradient behind it.
  expect(near(pixel(decoded, 900, 300), [21, 30, 64], 12)).toBe(true);

  const jpeg = await cdpSession.send("Page.captureScreenshot", { format: "jpeg", quality: 80 });
  const jpegBytes = Buffer.from(jpeg.data, "base64");
  expect(createHash("sha256").update(jpegBytes).digest("hex"), "viewportJpeg SHA-256").toBe(
    UNBANDED_RENDERER_HASHES.viewportJpeg,
  );
  expect(jpegSize(Uint8Array.from(jpegBytes))).toEqual([1280, 720]);

  const clip = await cdpSession.send("Page.captureScreenshot", {
    format: "png",
    clip: { x: 0, y: 0, width: 1280, height: 2560, scale: 1 },
  });
  const clipBytes = Buffer.from(clip.data, "base64");
  expect(createHash("sha256").update(clipBytes).digest("hex"), "tallClipPng SHA-256").toBe(
    UNBANDED_RENDERER_HASHES.tallClipPng,
  );
  const tall = await decodePng(Uint8Array.from(clipBytes));
  expect([tall.width, tall.height]).toEqual([1280, 2560]);
  // The clip is the same render as the viewport, extended downward.
  expect(near(pixel(tall, 1200, 100), [27, 44, 107])).toBe(true);
  expect(near(pixel(tall, 1200, 2500), [180, 132, 111], 12)).toBe(true);
}, 120_000);

test("captures full content and tall clips without changing the viewport", async ({
  page,
  cdpSession,
}) => {
  await page.setViewport(VIEWPORT);
  await setContent(page, tallPage(15_000));

  const full = await cdpSession.send("Page.captureScreenshot", { captureBeyondViewport: true });
  expect(pngDimensions(full.data)).toEqual([1280, 15_000]);

  const viewport = await cdpSession.send("Page.captureScreenshot", {});
  expect(pngDimensions(viewport.data)).toEqual([1280, 720]);
  const clip = await cdpSession.send("Page.captureScreenshot", {
    clip: { x: 0, y: 0, width: 1280, height: 6000, scale: 1 },
  });
  expect(pngDimensions(clip.data)).toEqual([1280, 6000]);
}, 120_000);

test("rejects clip scales other than 1", async ({ page, cdpSession }) => {
  await page.setViewport(VIEWPORT);
  await setContent(page, tallPage(15_000));

  for (const scale of UNSUPPORTED_CLIP_SCALES) {
    await expect(
      cdpSession.send("Page.captureScreenshot", {
        clip: { x: 0, y: 0, width: 1280, height: 100, scale },
      }),
    ).rejects.toThrow("clip.scale other than 1 is not supported");
  }
}, 120_000);

test("rejects clips past the raster and WebP limits", async ({ page, cdpSession }) => {
  await page.setViewport(VIEWPORT);
  await setContent(page, tallPage(15_000));

  await expect(
    cdpSession.send("Page.captureScreenshot", {
      clip: { x: 0, y: 0, width: 65536, height: 1, scale: 1 },
    }),
  ).rejects.toThrow("exceeds the 65535 px per-side raster limit");
  await expect(
    cdpSession.send("Page.captureScreenshot", {
      format: "webp",
      clip: { x: 0, y: 0, width: 2561, height: 2560, scale: 1 },
    }),
  ).rejects.toThrow("WebP limits of 4096 px per side and 6553600 px total");
  await expect(
    cdpSession.send("Page.captureScreenshot", {
      format: "webp",
      clip: { x: 0, y: 0, width: 5000, height: 1000, scale: 1 },
    }),
  ).rejects.toThrow("requested 5000x1000 px exceeds WebP limits of 4096 px per side");
}, 120_000);

test("accepts the clip scale Playwright sends for a css-scale screenshot", async ({
  page,
  cdpSession,
}) => {
  await page.setViewport(VIEWPORT);
  await setContent(page, tallPage(3000));
  await cdpSession.send("Emulation.setDeviceMetricsOverride", {
    width: 1280,
    height: 720,
    deviceScaleFactor: 2,
    mobile: false,
  });

  // Playwright divides the clip scale by deviceScaleFactor for scale: "css",
  // so a 2x emulated device sends 0.5 and expects CSS-pixel output.
  const cssScale = await cdpSession.send("Page.captureScreenshot", {
    clip: { x: 0, y: 0, width: 200, height: 100, scale: 0.5 },
  });
  expect(pngDimensions(cssScale.data)).toEqual([200, 100]);

  // A scale that does not cancel the emulated ratio stays unsupported.
  await expect(
    cdpSession.send("Page.captureScreenshot", {
      clip: { x: 0, y: 0, width: 200, height: 100, scale: 0.25 },
    }),
  ).rejects.toThrow("clip.scale other than 1 is not supported");
  await cdpSession.send("Emulation.setDeviceMetricsOverride", {
    width: 1280,
    height: 720,
    deviceScaleFactor: 1,
    mobile: false,
  });
}, 120_000);

test("rejects oversized encoded output and keeps the renderer usable", async ({
  page,
  cdpSession,
}) => {
  await page.setViewport(VIEWPORT);
  await page.goto("https://ks.invalid/__fixtures/oversized-image.html", {
    waitUntil: "load",
    timeout: 300_000,
  });
  await page.waitForFunction(`document.querySelector("img")?.complete === true`, {
    timeout: 30_000,
  });

  const image = await page.evaluate(() => {
    const img = document.querySelector("img");
    return { complete: img?.complete, width: img?.naturalWidth, height: img?.naturalHeight };
  });
  expect(image).toEqual({
    complete: true,
    width: OVERSIZED_IMAGE_SIDE,
    height: OVERSIZED_IMAGE_SIDE,
  });

  await expect(
    cdpSession.send("Page.captureScreenshot", {
      format: "png",
      clip: {
        x: 0,
        y: 0,
        width: OVERSIZED_IMAGE_SIDE,
        height: OVERSIZED_IMAGE_SIDE,
        scale: 1,
      },
    }),
  ).rejects.toThrow(/exceeds 16777216 bytes/);

  const recovery = await cdpSession.send("Page.captureScreenshot", {
    format: "jpeg",
    clip: { x: 0, y: 0, width: 100, height: 100, scale: 1 },
  });
  expect(recovery.data.length).toBeGreaterThan(0);
}, 300_000);

const TALL = `<!doctype html><style>html,body{margin:0}div{height:100px}</style>
  <div style="background:#ff0000"></div><div style="background:#0000ff"></div>`;

const pixel = (png: DecodedPng, x: number, y: number) => {
  const i = (y * png.width + x) * 4;
  return [...png.data.slice(i, i + 4)];
};

// Puppeteer's fullPage sends captureBeyondViewport with no clip and expects the
// whole document, as Chrome captures it (cdp/page.ts, Page.captureScreenshot).
test("captureBeyondViewport without a clip captures the whole document", async ({ page }) => {
  await page.setViewport({ width: 64, height: 64 });
  await setContent(page, TALL);
  const full = await decodePng(new Uint8Array(await page.screenshot({ fullPage: true })));
  expect([full.width, full.height]).toEqual([64, 200]);
  expect(pixel(full, 32, 10)).toEqual([255, 0, 0, 255]);
  expect(pixel(full, 32, 190)).toEqual([0, 0, 255, 255]);

  await page.evaluate(() => window.scrollTo(0, 120));
  const scrolled = await decodePng(new Uint8Array(await page.screenshot({ fullPage: true })));
  expect([scrolled.width, scrolled.height]).toEqual([64, 200]);
  expect(pixel(scrolled, 32, 10)).toEqual([255, 0, 0, 255]);

  const viewport = await decodePng(new Uint8Array(await page.screenshot()));
  expect([viewport.width, viewport.height]).toEqual([64, 64]);
  expect(pixel(viewport, 32, 10)).toEqual([0, 0, 255, 255]);
}, 120_000);

// Chrome paints a beyond-viewport capture at scroll 0, so a fixed header sits at the top.
test("a full-page capture of a scrolled page paints fixed boxes at the top", async ({ page }) => {
  await page.setViewport({ width: 64, height: 64 });
  await setContent(
    page,
    `<!doctype html><style>html,body{margin:0}div{height:100px}</style>
    <header style="position:fixed;top:0;left:0;width:64px;height:20px;background:#00ff00"></header>
    <div style="background:#ff0000"></div><div style="background:#0000ff"></div>`,
  );
  await page.evaluate(() => window.scrollTo(0, 120));
  const full = await decodePng(new Uint8Array(await page.screenshot({ fullPage: true })));
  expect([full.width, full.height]).toEqual([64, 200]);
  expect(pixel(full, 32, 10)).toEqual([0, 255, 0, 255]);
  expect(pixel(full, 32, 130)).toEqual([0, 0, 255, 255]);
}, 120_000);

// The pre-render drain lands the image, which grows the document from 64 to 104 px.
test("a full-page capture measures the document after the resource drain", async ({ page }) => {
  await page.setViewport({ width: 64, height: 64 });
  await page.goto("http://127.0.0.1:8787/__fixtures/xhr-boot.html", {
    waitUntil: "domcontentloaded",
  });
  await page.evaluate(() => {
    document.body.innerHTML =
      '<style>html,body{margin:0}</style><div style="height:40px;background:#0000ff"></div>' +
      '<img style="display:block;width:64px" src="/__fixtures/slow-headers-red.png?ms=1500">';
  });
  const full = await decodePng(new Uint8Array(await page.screenshot({ fullPage: true })));
  expect([full.width, full.height]).toEqual([64, 104]);
  expect(pixel(full, 32, 100)).toEqual([255, 0, 0, 255]);
}, 120_000);

// The unloaded image has no height and starts at the measured document bottom.
test("a full-page capture waits for an image at the document bottom", async ({ page }) => {
  await page.setViewport({ width: 64, height: 64 });
  await page.goto("http://127.0.0.1:8787/__fixtures/xhr-boot.html", {
    waitUntil: "domcontentloaded",
  });
  await page.evaluate(() => {
    document.body.innerHTML =
      '<style>html,body{margin:0}</style><div style="height:100px;background:#0000ff"></div>' +
      '<img style="display:block;width:64px" src="/__fixtures/slow-headers-red.png?ms=1500">';
  });
  const full = await decodePng(new Uint8Array(await page.screenshot({ fullPage: true })));
  expect([full.width, full.height]).toEqual([64, 164]);
  expect(pixel(full, 32, 150)).toEqual([255, 0, 0, 255]);
}, 120_000);

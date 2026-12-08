// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { deflateSync } from "node:zlib";
import { expect, test } from "./harness";
import { bbox, decodePng } from "./png";

const PNG_SIG = new Uint8Array([137, 80, 78, 71, 13, 10, 26, 10]);
const CRC_TABLE = Array.from({ length: 256 }, (_, byte) => {
  let c = byte;
  for (let bit = 0; bit < 8; bit++) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
  return c >>> 0;
});

function crc32(bytes: Uint8Array): number {
  let c = 0xffffffff;
  for (const b of bytes) c = (CRC_TABLE[(c ^ b) & 0xff] ?? 0) ^ (c >>> 8);
  return (c ^ 0xffffffff) >>> 0;
}

function pngChunk(type: string, data: Uint8Array): Uint8Array {
  const out = new Uint8Array(12 + data.length);
  const view = new DataView(out.buffer);
  view.setUint32(0, data.length);
  for (let i = 0; i < 4; i++) out[4 + i] = type.charCodeAt(i);
  out.set(data, 8);
  view.setUint32(8 + data.length, crc32(out.subarray(4, 8 + data.length)));
  return out;
}

function buildPng(width: number, height: number, colorType: number, idat: Uint8Array): Buffer {
  const ihdr = new Uint8Array(13);
  const view = new DataView(ihdr.buffer);
  view.setUint32(0, width);
  view.setUint32(4, height);
  ihdr[8] = 8;
  ihdr[9] = colorType;
  return Buffer.concat([
    PNG_SIG,
    pngChunk("IHDR", ihdr),
    pngChunk("IDAT", idat),
    pngChunk("IEND", new Uint8Array(0)),
  ]);
}

function grayBlackPng(width: number, height: number): Buffer {
  // Grayscale color type 0: filter byte 0 + width zero bytes per scanline.
  const raw = new Uint8Array(height * (1 + width));
  return buildPng(width, height, 0, deflateSync(raw));
}

function solidRgbPng(width: number, height: number, r: number, g: number, b: number): Buffer {
  const stride = 1 + width * 3;
  const raw = new Uint8Array(height * stride);
  for (let y = 0; y < height; y++) {
    for (let x = 0; x < width; x++) {
      const i = y * stride + 1 + x * 3;
      raw[i] = r;
      raw[i + 1] = g;
      raw[i + 2] = b;
    }
  }
  return buildPng(width, height, 2, deflateSync(raw));
}

const isBlack = (r: number, g: number, b: number) => r < 30 && g < 30 && b < 30;
const isGreen = (r: number, g: number, b: number) => g > 180 && r < 40 && b < 40;
const isNonWhite = (r: number, g: number, b: number) => r < 245 || g < 245 || b < 245;

test("SVG <image> rejects corrupt rasters and bounds oversized rasters", async ({ page }) => {
  const brokenPng = buildPng(100, 100, 0, new Uint8Array([0xde, 0xad, 0xbe, 0xef]));
  const hugePng = grayBlackPng(6000, 4000);
  const smallPng = solidRgbPng(16, 16, 0, 200, 0);

  await page.setViewport({ width: 400, height: 200 });
  await page.setRequestInterception(true);
  page.on("request", (req) => {
    const url = req.url();
    if (url.endsWith("/page-broken.html")) {
      void req.respond({
        status: 200,
        contentType: "text/html",
        body: '<style>body{margin:0;background:#fff}</style><svg width="400" height="200"><image href="/broken.png" width="200" height="200" /></svg>',
      });
    } else if (url.endsWith("/broken.png")) {
      void req.respond({ status: 200, contentType: "image/png", body: brokenPng });
    } else if (url.endsWith("/page-huge.html")) {
      void req.respond({
        status: 200,
        contentType: "text/html",
        body: '<style>body{margin:0;background:#fff}</style><svg width="400" height="200"><image href="/huge.png" width="200" height="200" /><image href="/small.png" x="200" width="100" height="100" /></svg>',
      });
    } else if (url.endsWith("/huge.png")) {
      void req.respond({ status: 200, contentType: "image/png", body: hugePng });
    } else if (url.endsWith("/small.png")) {
      void req.respond({ status: 200, contentType: "image/png", body: smallPng });
    } else {
      void req.continue();
    }
  });

  // Corrupt IDAT must drop the image instead of painting usvg's red fallback box.
  await page.goto("https://ks.invalid/page-broken.html", { waitUntil: "load" });
  const brokenShot = await decodePng(new Uint8Array(await page.screenshot({ type: "png" })));
  expect(bbox(brokenShot, 0, 200, isNonWhite)).toBeNull();

  // Large 6000x4000 raster paints downscaled and keeps page and renderer wasm under 128 MiB.
  await page.goto("https://ks.invalid/page-huge.html", { waitUntil: "load" });
  const hugeShot = await decodePng(new Uint8Array(await page.screenshot({ type: "png" })));
  const blackBox = bbox(hugeShot, 0, 200, isBlack);
  expect(blackBox).not.toBeNull();
  expect(blackBox!.w).toBeGreaterThan(150);

  // Negative control: small valid raster still paints normally via keep_encoded.
  const greenBox = bbox(hugeShot, 0, 200, isGreen);
  expect(greenBox).not.toBeNull();
  expect(greenBox!.w).toBeGreaterThan(80);

  const cdp = await page.createCDPSession();
  const mem = await cdp.send("Kitesurf.getMemoryStats", {});
  const targetMem = Object.values(mem.byTarget ?? {}).find((t) => (t?.wasmBytes ?? 0) > 0);
  const MIB = 1024 * 1024;
  expect(targetMem?.wasmBytes ?? 0, "page wasm stays under 128 MiB").toBeLessThan(128 * MIB);
  expect(mem.renderer?.wasmBytes ?? 0, "renderer wasm stays under 64 MiB").toBeLessThan(64 * MIB);
}, 120_000);

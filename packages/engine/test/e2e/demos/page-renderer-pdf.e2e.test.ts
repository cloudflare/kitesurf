// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import type { Page } from "@cloudflare/puppeteer";
import { createHash } from "node:crypto";

import { expect, test } from "../harness";
import { pdfPages } from "../pdf-structure";

const FIXTURE = "https://ks.invalid/__fixtures/image-heavy.html?n=8&side=512";
// The unbanded renderer's bytes, pinned so a streaming change shows up as a diff.
// Updated when Noto Serif became eagerly registered (serif_on_demand = false), so the fixture's
// unstyled <h1> renders in Noto Serif per CSS initial font-family instead of falling back to Sans.
const EXPECTED_PDF_SHA256 = "f82ae1e56f5db27376afda06850b950caf76197e848796009f354e49ce48c048";

async function pdfFor(
  page: Page,
  url: string,
): Promise<{
  bytes: Uint8Array;
  psDeltaBytes: number;
}> {
  await page.goto(url, { waitUntil: "domcontentloaded" });
  await new Promise((r) => setTimeout(r, 500));
  const cdp = await page.createCDPSession();
  const reply = await cdp.send("Page.printToPDF", {
    printBackground: true,
    marginTop: 0,
    marginRight: 0,
    marginBottom: 0,
    marginLeft: 0,
  });
  expect(reply.error, "printToPDF error").toBeUndefined();
  const bytes = Uint8Array.from(atob(reply.data), (c) => c.charCodeAt(0));
  const mem = await cdp.send("Kitesurf.getMemoryStats", {});
  const t = Object.values(mem.byTarget ?? {}).find(
    (v) => v && typeof v.wasmDeltaBytes === "number",
  );
  return { bytes, psDeltaBytes: t?.wasmDeltaBytes ?? 0 };
}

test("printToPDF renders via the pageRenderer without inflating pageScript", async ({ page }) => {
  const renderer = await pdfFor(page, FIXTURE);
  expect(createHash("sha256").update(renderer.bytes).digest("hex")).toBe(EXPECTED_PDF_SHA256);
  const pages = pdfPages(renderer.bytes);

  expect(pages).toHaveLength(5);
  for (const p of pages) expect([p.widthPt, p.heightPt]).toEqual([612, 792]);
  // The heading is on page 1 only; the eight 512px images are 520px blocks, so
  // two fit per page after the heading and one on the last page.
  expect(pages[0].text).toContain("image-heavy: 8 unique 512x512 images");
  for (const p of pages.slice(1)) expect(p.text.trim()).toBe("");
  expect(pages.map((p) => p.imageDraws)).toEqual([1, 2, 2, 2, 1]);
  expect(new TextDecoder().decode(renderer.bytes.subarray(0, 5))).toBe("%PDF-");
  expect(renderer.bytes.length).toBeGreaterThan(10_000);
  console.log(`[pdf] pageScript wasm delta: ${renderer.psDeltaBytes}`);
  expect(renderer.psDeltaBytes).toBeLessThan(10_000_000);
}, 120_000);

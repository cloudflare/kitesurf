// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import type { Page } from "@cloudflare/puppeteer";
import { createHash } from "node:crypto";

import { expect, test } from "./harness";
import { pdfPages } from "./pdf-structure";
import { setContent } from "./set-content";

const ZERO_MARGIN = {
  marginTop: 0,
  marginBottom: 0,
  marginLeft: 0,
  marginRight: 0,
  paperWidth: 8.5,
  paperHeight: 11,
};

function countPdfPages(buf: Uint8Array): number {
  const s = Buffer.from(buf).toString("latin1");
  const m = s.match(/\/Type\s*\/Page[^s]/g);
  return m ? m.length : 0;
}

async function printPdf(
  page: Page,
  html: string,
): Promise<{ bytes: Uint8Array; pages: number; hash: string }> {
  await setContent(page, html);
  const cdp = await page.createCDPSession();
  const reply = (await cdp.send("Page.printToPDF", ZERO_MARGIN)) as { data: string };
  const bytes = new Uint8Array(Buffer.from(reply.data, "base64"));
  return {
    bytes,
    pages: countPdfPages(bytes),
    hash: createHash("sha256").update(bytes).digest("hex"),
  };
}

test("break-before:page forces one PDF page per section", async ({ page }) => {
  const printed = await printPdf(
    page,
    `<style>
  body { margin: 0; font: 16px/1.5 sans-serif; }
  section { height: 400px; break-before: page; background: #eee; }
  section:first-of-type { break-before: auto; }
  .keep { height: 300px; break-inside: avoid; background: #cde; }
</style>
<section>one</section>
<section>two</section>
<section>three</section>
<div class="keep">keep-together</div>`,
  );
  const pages = pdfPages(printed.bytes);

  expect(printed.hash, "printToPDF bytes").toBe(
    "687d30a05c2fb1628274d579337fb9dc6aeef06b8ea5e60f5e4ed643a8cdf25a",
  );
  expect(printed.pages).toBe(3);
  expect(pages).toHaveLength(3);
  for (const p of pages) expect([p.widthPt, p.heightPt]).toEqual([612, 792]);
  // Section one starts at the top of page 1; a forced break separates the sections.
  expect(pages[0]?.firstText).toEqual({ x: 0, y: 18 });
  expect(pages[0]?.text).toContain("one");
  expect(pages[0]?.text).not.toContain("two");
  expect(pages[0]?.text).not.toContain("three");
  expect(pages[0]?.text).not.toContain("keep-together");
  expect(pages[1]?.text).toContain("two");
  expect(pages[1]?.text).not.toContain("one");
  expect(pages[1]?.text).not.toContain("three");
  expect(pages[1]?.text).not.toContain("keep-together");
  expect(pages[2]?.text).toContain("three");
  expect(pages[2]?.text).toContain("keep-together");
  expect(pages[2]?.text).not.toContain("one");
  expect(pages[2]?.text).not.toContain("two");
  // break-inside:avoid kept the 300px block whole at the top of its own page area.
  expect(pages[2]?.firstText).toEqual({ x: 0, y: 18 });
}, 120_000);

test("break-inside:avoid moves blocks the heuristic would cut", async ({ page }) => {
  const printed = await printPdf(
    page,
    `<style>
  body { margin: 0; font: 16px/1.5 sans-serif; }
  .filler { height: 500px; background: #eee; }
  .keep { height: 600px; break-inside: avoid; background: #cde; }
  .keep + .keep { background: #dec; }
</style>
<div class="filler">pad</div>
<div class="keep">keep-one</div>
<div class="keep">keep-two</div>`,
  );
  const pages = pdfPages(printed.bytes);

  expect(printed.hash, "printToPDF bytes").toBe(
    "4d8a489535ef2a415632a86355b3d0c8372fac4287b3e72b6011ae91110bc9b2",
  );
  expect(printed.pages).toBe(3);
  expect(pages).toHaveLength(3);
  for (const p of pages) expect([p.widthPt, p.heightPt]).toEqual([612, 792]);
  expect(pages[0]?.text).toContain("pad");
  expect(pages[0]?.text).not.toContain("keep-one");
  expect(pages[0]?.text).not.toContain("keep-two");
  expect(pages[1]?.text).toContain("keep-one");
  expect(pages[1]?.text).not.toContain("keep-two");
  expect(pages[2]?.text).toContain("keep-two");
  // Each keep block starts at the top of its own page, 18px to the first baseline.
  expect(pages[1]?.firstText).toEqual({ x: 0, y: 18 });
  expect(pages[2]?.firstText).toEqual({ x: 0, y: 18 });
}, 120_000);

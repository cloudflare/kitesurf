// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import type { Browser } from "@cloudflare/puppeteer";
import { createHash } from "node:crypto";
import { pdfPages } from "./pdf-structure";

const sha256 = (bytes: Uint8Array) => createHash("sha256").update(bytes).digest("hex");

function doc(pageRule: string): string {
  const blocks = Array.from(
    { length: 40 },
    (_, i) => `<p style="height:100px;margin:0">block ${i}</p>`,
  ).join("");
  return (
    "data:text/html;base64," +
    Buffer.from(
      `<!doctype html><html><head><style>${pageRule}
       body { margin: 0; font: 16px sans-serif }</style></head>
       <body>${blocks}</body></html>`,
    ).toString("base64")
  );
}

function countPages(bytes: Buffer): number {
  const s = bytes.toString("latin1");
  return (s.match(/\/Type\s*\/Page(?![s\w])/g) ?? []).length;
}

async function printPdf(
  browser: Browser,
  pageRule: string,
): Promise<{ bytes: Uint8Array; pages: number; hash: string }> {
  const page = await browser.newPage();
  try {
    const session = await page.createCDPSession();
    await page.goto(doc(pageRule), {
      timeout: 30000,
      waitUntil: "domcontentloaded",
    });
    const reply = (await session.send("Page.printToPDF", {
      paperWidth: 8.5,
      paperHeight: 11,
    })) as { data?: string; error?: string };
    expect(reply.error, "printToPDF error").toBeUndefined();
    expect(typeof reply.data).toBe("string");
    const bytes = Buffer.from(reply.data as string, "base64");
    const pages = countPages(bytes);
    expect(pages, "parsed a page count").toBeGreaterThan(0);
    return { bytes: new Uint8Array(bytes), pages, hash: sha256(bytes) };
  } finally {
    await page.close();
  }
}

const PAGE_MARGIN_CASES = [
  {
    pageRule: "",
    label: "no @page margin",
    pages: [
      [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10],
      [11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21],
      [22, 23, 24, 25, 26, 27, 28, 29, 30, 31],
      [32, 33, 34, 35, 36, 37, 38, 39],
    ],
    textX: 0,
    firstY: 14,
    secondY: 58,
    hash: "2eb932d3b42ff105a572a1dda789cba09481f96f92abc890be902f956e2cd675",
  },
  {
    pageRule: "@page { margin: 2in }",
    label: "@page { margin: 2in }",
    pages: [
      [0, 1, 2, 3, 4, 5, 6],
      [7, 8, 9, 10, 11, 12, 13],
      [14, 15, 16, 17, 18, 19],
      [20, 21, 22, 23, 24, 25, 26],
      [27, 28, 29, 30, 31, 32, 33],
      [34, 35, 36, 37, 38, 39],
    ],
    textX: 192,
    firstY: 206,
    secondY: 234,
    hash: "2908b30d07f47f1c70d2ff52e52accf654a0b5f898e9e83def595e520ed381b3",
  },
];

test("@page margins shrink the content box and add pages", async ({ browser }) => {
  for (const {
    pageRule,
    label,
    pages: expected,
    textX,
    firstY,
    secondY,
    hash,
  } of PAGE_MARGIN_CASES) {
    const printed = await printPdf(browser, pageRule);
    const pages = pdfPages(printed.bytes);

    expect(printed.hash, `${label} document bytes`).toBe(hash);
    expect(printed.pages, label).toBe(expected.length);
    expect(pages, label).toHaveLength(expected.length);
    for (const p of pages) expect([p.widthPt, p.heightPt], label).toEqual([612, 792]);
    expect(
      pages.map((p) => [...p.text.matchAll(/block\s*(\d+)/g)].map((m) => Number(m[1]))),
      label,
    ).toEqual(expected);
    for (const [i, p] of pages.entries()) {
      const first = p.firstText;
      expect(first, `${label} page ${i + 1} first text`).not.toBeNull();
      if (!first) continue;
      expect(Math.round(first.x), `${label} page ${i + 1} content x`).toBe(textX);
    }
    const pageOne = pages[0]?.firstText ?? null;
    const pageTwo = pages[1]?.firstText ?? null;
    expect(pageOne, `${label} page 1 first text`).not.toBeNull();
    expect(pageTwo, `${label} page 2 first text`).not.toBeNull();
    if (pageOne) expect(Math.round(pageOne.y), `${label} page 1 baseline`).toBe(firstY);
    if (pageTwo) expect(Math.round(pageTwo.y), `${label} page 2 baseline`).toBe(secondY);
  }
}, 120_000);

test("@page :first, :left and :right set the margins of their pages", async ({ browser }) => {
  const cases = [
    { pageRule: "@page{margin:50px} @page :first{margin:0}", textX: [0, 50, 50, 50, 50] },
    {
      pageRule: "@page{margin:50px} @page :left{margin:100px} @page :right{margin:0}",
      textX: [0, 100, 0],
    },
  ];
  for (const { pageRule, textX } of cases) {
    const { bytes } = await printPdf(browser, pageRule);
    const shown = pdfPages(bytes).map((page) => Math.round(page.firstText?.x ?? -1));
    expect(shown.slice(0, textX.length), pageRule).toEqual(textX);
  }
}, 120_000);

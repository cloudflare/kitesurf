// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import type { CDPSession, Page } from "@cloudflare/puppeteer";
import { createHash } from "node:crypto";

import { readChildFrameCount, readRendererInfo } from "./cdp-read";
import type { BrowserFactory } from "./harness";
import { expect, test } from "./harness";

const HOST_FIXTURE = "http://localhost:8787/__fixtures/oopif-host.html";
const CHILD_ORIGIN = "http://127.0.0.1:8787";
const SKIP_SPECULATIVE_RASTER_HEADER = "x-kitesurf-skip-raster";

function sha256Hex(bytes: Uint8Array): string {
  return createHash("sha256").update(bytes).digest("hex");
}

async function loadHostAndAwaitChildContext(page: Page, cdpSession: CDPSession): Promise<number> {
  let childContextId: number | undefined;
  cdpSession.on("Runtime.executionContextCreated", ({ context }) => {
    if (context.origin === CHILD_ORIGIN) {
      childContextId = context.id;
    }
  });
  await cdpSession.send("Runtime.enable");
  await page.goto(HOST_FIXTURE, { waitUntil: "load", timeout: 60_000 });
  await expect.poll(() => childContextId, { timeout: 15_000 }).toBeDefined();
  if (childContextId === undefined) {
    throw new Error("out-of-process iframe execution context missing");
  }
  return childContextId;
}

async function printPdfBytes(cdpSession: CDPSession): Promise<Uint8Array> {
  const reply = await cdpSession.send("Page.printToPDF", { printBackground: true });
  expect(reply.error, "printToPDF error").toBeUndefined();
  expect(typeof reply.data, "printToPDF returned base64 data").toBe("string");
  const bytes = Buffer.from(reply.data, "base64");
  expect(bytes.length, "PDF is non-empty").toBeGreaterThan(0);
  expect(bytes.subarray(0, 5).toString("ascii")).toBe("%PDF-");
  return new Uint8Array(bytes);
}

async function loadWithHeaders(
  browserFactory: BrowserFactory,
  headers: Record<string, string>,
): Promise<{ page: Page; session: CDPSession }> {
  const browser = await browserFactory({ headers });
  const page = await browser.newPage();
  const session = await page.createCDPSession();
  await loadHostAndAwaitChildContext(page, session);
  return { page, session };
}

test("Page.printToPDF refreshes a repainted out-of-process iframe", async ({
  page,
  cdpSession,
}) => {
  const childContextId = await loadHostAndAwaitChildContext(page, cdpSession);

  const initialHash = sha256Hex(await printPdfBytes(cdpSession));
  const unchangedHash = sha256Hex(await printPdfBytes(cdpSession));
  expect(unchangedHash, "repeated PDF without child changes matches").toBe(initialHash);

  const mutated = await cdpSession.send("Runtime.evaluate", {
    contextId: childContextId,
    expression:
      'document.body.style.background = "#00ff00";' +
      'const box = document.querySelector("div");' +
      'if (box) box.style.background = "#00ff00";' +
      "document.body.style.background",
    returnByValue: true,
  });
  expect(mutated.exceptionDetails, "child repaint threw").toBeUndefined();

  const repaintedHash = sha256Hex(await printPdfBytes(cdpSession));
  expect(repaintedHash, "PDF reflects the repainted child iframe").not.toBe(initialHash);
});

test("Page.printToPDF composites an out-of-process iframe when speculative raster is skipped", async ({
  browserFactory,
}) => {
  const baseline = await loadWithHeaders(browserFactory, {});
  let baselineHash: string;
  try {
    baselineHash = sha256Hex(await printPdfBytes(baseline.session));
  } finally {
    await baseline.page.close();
  }

  const skipped = await loadWithHeaders(browserFactory, {
    [SKIP_SPECULATIVE_RASTER_HEADER]: "1",
  });
  try {
    expect(
      await readChildFrameCount(skipped.session),
      "cross-origin child frame attached",
    ).toBeGreaterThanOrEqual(1);

    const beforePrint = await readRendererInfo(skipped.session);
    expect(beforePrint.active, "no renderer before printToPDF").toBe(false);
    expect(beforePrint.framesRendered, "no frames rasterized before printToPDF").toBe(0);

    const skippedHash = sha256Hex(await printPdfBytes(skipped.session));
    expect(skippedHash, "on-demand PDF matches speculative-raster PDF").toBe(baselineHash);

    const afterPrint = await readRendererInfo(skipped.session);
    expect(afterPrint.active, "renderer active after printToPDF").toBe(true);
    expect(afterPrint.framesRendered, "child iframe and PDF rendered").toBeGreaterThanOrEqual(2);
  } finally {
    await skipped.page.close();
  }
});

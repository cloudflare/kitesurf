// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// matches and children over 2,000 elements must agree with the DOM and use the fast path.
import { expect, test } from "./harness";
import { setContent } from "./set-content";
import type { Page } from "@cloudflare/puppeteer";
import { targetIdForSession } from "./connect";

interface FastpathStats {
  fastHits: number;
  fallbacks: number;
  hitsByOp: number[];
}

const MATCHES_OP = 19;

async function fastpathStats(page: Page): Promise<FastpathStats> {
  const session = await page.createCDPSession();
  const targetId = await targetIdForSession(session);
  const stats = await session.send("Kitesurf.getMemoryStats", { targetId });
  await session.detach().catch(() => {});
  const fp = stats.domFastpath;
  if (!fp) throw new Error(`no domFastpath in ${JSON.stringify(stats).slice(0, 200)}`);
  return fp;
}

test("matches twice and a children walk over 2,000 elements agree with the DOM", async ({
  page,
}) => {
  const items = Array.from(
    { length: 2000 },
    (_, i) => `<div class="item" data-i="${i}">${i}</div>`,
  ).join("");
  await setContent(page, `<!doctype html><html><body>${items}</body></html>`);
  const before = await fastpathStats(page);
  const result = (await page.evaluate(() => {
    const start = Date.now();
    let visited = 0;
    let first = 0;
    let second = 0;
    const visit = (element: Element) => {
      visited++;
      if (element.matches("div.item")) first++;
      if (element.matches("span")) second++;
      const children = Array.from(element.children);
      for (let i = 0; i < children.length; i++) visit(children[i]);
    };
    const top = Array.from(document.body.children);
    for (let i = 0; i < top.length; i++) visit(top[i]);
    return {
      visited,
      first,
      second,
      top: top.length,
      ms: Date.now() - start,
    };
  })) as { visited: number; first: number; second: number; top: number; ms: number };
  const after = await fastpathStats(page);
  expect(result).toMatchObject({ visited: 2000, first: 2000, second: 0, top: 2000 });
  expect(typeof result.ms).toBe("number");
  expect(after.hitsByOp[MATCHES_OP] - before.hitsByOp[MATCHES_OP]).toBe(4000);
  expect(after.fallbacks - before.fallbacks).toBe(0);
}, 60_000);

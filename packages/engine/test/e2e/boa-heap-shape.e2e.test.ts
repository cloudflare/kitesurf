// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";
import type { Page } from "@cloudflare/puppeteer";
import { targetIdForSession } from "./connect";

async function stats(page: Page) {
  const session = await page.createCDPSession();
  const targetId = await targetIdForSession(session);
  const s = await session.send("Kitesurf.getMemoryStats", { targetId });
  await session.detach().catch(() => {});
  return s;
}

async function forceCollect(page: Page): Promise<void> {
  const session = await page.createCDPSession();
  const targetId = await targetIdForSession(session);
  await session.send("Kitesurf.boaForceCollect", { targetId });
  await session.detach().catch(() => {});
}

test("fragmentation fixture: interleaved churn stays under the high-water bound", async ({
  page,
}) => {
  await setContent(page, "<p>heap-shape</p>");
  const kept = await page.evaluate(() => {
    const keep: unknown[] = [];
    let big: number[] = [];
    for (let round = 0; round < 200; round++) {
      for (let i = 0; i < 2000; i++) {
        const o = { a: i, b: "s" + i, c: round };
        if (i % 37 === 0) keep.push(o);
      }
      for (let i = 0; i < 200; i++) big.push(round * 1000 + i);
    }
    (globalThis as { __keep?: unknown }).__keep = { keep, big };
    return keep.length;
  });
  expect(kept).toBeGreaterThan(10000);
  const s = await stats(page);
  if (s.wasmDeltaBytes === undefined) throw new Error("wasmDeltaBytes missing from getMemoryStats");
  const deltaMiB = s.wasmDeltaBytes / 1048576;
  expect(deltaMiB, `wasm high-water ${deltaMiB.toFixed(1)} MiB`).toBeLessThan(16);
});

test("gc accounting parity: threshold keeps the live/0.7 shape", async ({ page }) => {
  await setContent(page, "<p>gc-parity</p>");
  await page.evaluate(() => {
    const keep: unknown[] = [];
    for (let i = 0; i < 100000; i++) keep.push({ x: i, s: "p" + i });
    return keep.length;
  });
  const held = await stats(page);
  if (!held.bridge) throw new Error("bridge gauges missing from getMemoryStats");
  const heap = held.bridge.boaHeapBytes;
  const threshold = held.bridge.boaGcThreshold;
  expect(heap, "burst is resident on the boa heap").toBeGreaterThan(2 * 1048576);
  expect(threshold, "threshold never drops below boa's 1 MiB floor").toBeGreaterThanOrEqual(
    1048576,
  );
  expect(threshold, "threshold keeps the ~live/0.7 shape (loose upper bound)").toBeLessThan(
    Math.max(heap * 3, 8 * 1048576),
  );

  await forceCollect(page);
  const dropped = await stats(page);
  if (!dropped.bridge) throw new Error("bridge gauges missing from getMemoryStats");
  expect(dropped.bridge.boaHeapBytes, "collect returns most of the burst").toBeLessThan(heap / 2);
});

test("large heap moves once and grows in place while live objects stay intact", async ({
  page,
}) => {
  await setContent(page, "<p id='out'>start</p>");
  const result = await page.evaluate(() => {
    const count = 110000;
    const make = (i: number) => ({ k: (i * 7) & 31 });
    const node = (i: number) => ({
      id: i,
      v: i ^ 0x55,
      next: null as unknown,
      p0: i + 1,
      p1: i + 2,
      p2: i + 3,
      p3: i + 4,
      p4: i + 5,
      p5: i + 6,
      p6: i + 7,
    });
    const step = (prev: { v: number }, i: number) => {
      prev.v = (prev.v + i) | 0;
      return prev;
    };
    let head: ReturnType<typeof node> | null = null;
    let prev: ReturnType<typeof node> | null = null;
    const nodes: ReturnType<typeof node>[] = [];
    for (let i = 0; i < count; i++) {
      const n = node(i);
      nodes.push(n);
      if (prev) {
        step(prev, i);
        prev.next = n;
      } else {
        head = n;
      }
      prev = n;
      prev.v = (prev.v + make(i).k + (nodes[i >> 1]!.id & 7)) | 0;
      prev.p6 = (prev.p6 + (nodes[i >> 1]!.p0 & 3)) | 0;
    }
    const expectedV = (i: number) => {
      const v1 = ((i ^ 0x55) + ((i * 7) & 31) + ((i >> 1) & 7)) | 0;
      return i + 1 < count ? (v1 + i + 1) | 0 : v1;
    };
    const expectedP6 = (i: number) => (i + 7 + (((i >> 1) + 1) & 3)) | 0;
    let walked = 0;
    let checksum = 0;
    let cur = head;
    while (cur) {
      const next = walked + 1 < count ? nodes[walked + 1] : null;
      if (
        cur.id !== walked ||
        cur.v !== expectedV(walked) ||
        cur.p6 !== expectedP6(walked) ||
        cur.next !== next
      ) {
        throw new Error(`node ${walked} mismatch`);
      }
      checksum = (checksum + cur.v + cur.p6) | 0;
      walked++;
      cur = cur.next as ReturnType<typeof node> | null;
    }
    return { count: walked, checksum };
  });
  expect(result.count).toBe(110000);
  expect(result.checksum).not.toBe(0);
  const s = await stats(page);
  if (!s.bridge) throw new Error("bridge gauges missing from getMemoryStats");
  expect(s.bridge.boaHeapBytes).toBeGreaterThan(12 * 1048576);
  await page.evaluate(() => {
    document.getElementById("out")!.textContent = "ok";
  });
  const text = await page.evaluate(() => document.getElementById("out")!.textContent);
  expect(text).toBe("ok");
  await forceCollect(page);
});

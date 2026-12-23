// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Verifies that issuing >500 requests (past the retained-request cap) while an early request
// remains in flight never leaks in-flight accounting or stalls networkIdle for the 5s deadline.

import { readEngineMemory, readFixtureProgress } from "./cdp-read";
import { expect, test } from "./harness";

const HIGH_VOLUME_COUNT = 520;
const MAX_RETAINED_REQUESTS = 500;
const NETWORK_IDLE_NO_STALL_MS = 3_500;

interface RequestPaused {
  requestId: string;
  request: { url: string };
}

test("networkIdle settles without hitting the 5s stall after >500 local requests", async ({
  page,
  cdpSession,
}) => {
  let pausedEarlyId: string | null = null;
  let sawEarly = false;
  let sawLast = false;

  await cdpSession.send("Fetch.enable", {
    patterns: [{ urlPattern: "*seed=0" }, { urlPattern: `*seed=${HIGH_VOLUME_COUNT - 1}` }],
  });

  cdpSession.on("Fetch.requestPaused", (event) => {
    const { requestId, request } = event as RequestPaused;
    if (request.url.endsWith("seed=0")) {
      sawEarly = true;
      if (sawLast) {
        void cdpSession.send("Fetch.continueRequest", { requestId }).catch(() => {});
      } else {
        pausedEarlyId = requestId;
      }
      return;
    }
    if (request.url.endsWith(`seed=${HIGH_VOLUME_COUNT - 1}`)) {
      sawLast = true;
      const held = pausedEarlyId;
      pausedEarlyId = null;
      if (held !== null) {
        void cdpSession.send("Fetch.continueRequest", { requestId: held }).catch(() => {});
      }
    }
    void cdpSession.send("Fetch.continueRequest", { requestId }).catch(() => {});
  });

  await page.goto(
    `https://ks.invalid/__fixtures/chatty-xhr.html?n=${HIGH_VOLUME_COUNT}&bytes=64&conc=16`,
    { waitUntil: "networkidle0", timeout: 120_000 },
  );

  await page.waitForFunction("!!window.__done", { timeout: 120_000 });
  await cdpSession.send("Fetch.disable");

  const progress = await readFixtureProgress(page, "__fetched");
  expect(progress).toEqual({ done: true, count: HIGH_VOLUME_COUNT });
  expect(sawEarly).toBe(true);
  expect(sawLast).toBe(true);

  const mem = await readEngineMemory(cdpSession);
  expect(mem.retainedRequestCount).toBeLessThanOrEqual(MAX_RETAINED_REQUESTS);

  // If the evicted early request had leaked in-flight count, any subsequent navigation on this
  // connection would stall for the full 5s networkIdle deadline instead of settling in ~500ms.
  const followUpStart = Date.now();
  await page.goto("https://ks.invalid/__fixtures/lifecycle.html", {
    waitUntil: "networkidle0",
    timeout: 30_000,
  });
  const followUpMs = Date.now() - followUpStart;
  expect(followUpMs).toBeLessThan(NETWORK_IDLE_NO_STALL_MS);
}, 120_000);

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// WebSocketStream exposes the existing facade as promise-gated readable/writable streams. The
// fixture echoes text and binary frames and closes with code 4001. It runs on the loopback
// fixture origin, which may reach the engine's own WebSocket route.
import type { CDPSession, Page } from "@cloudflare/puppeteer";
import { expect, test } from "./harness";
import { readJsonReport } from "./eval-report";

const FIXTURE = "http://127.0.0.1:8787/__fixtures/ws-stream.html";
const WS_URL = "ws://127.0.0.1:8787/__fixtures/ws-echo";
const FAIL_URL = "ws://127.0.0.1:8787/__fixtures/no-such-socket";
const PROTOCOL_URL = "ws://127.0.0.1:8787/__fixtures/ws-protocol";

async function waitReport(page: Page, cdpSession: CDPSession): Promise<Record<string, unknown>> {
  await page.waitForFunction(
    () => typeof (globalThis as { __wssReport?: unknown }).__wssReport === "string",
    { timeout: 30_000 },
  );
  return readJsonReport(cdpSession, "globalThis.__wssReport");
}

test("WebSocketStream roundtrips text and binary frames and reports close", async ({
  page,
  cdpSession,
}) => {
  await page.goto(FIXTURE, { waitUntil: "domcontentloaded" });
  expect(await waitReport(page, cdpSession)).toEqual({
    url: WS_URL,
    opened: true,
    protocol: "",
    echo: "echo:hello",
    binary: [1, 2, 3],
    code: 4001,
    reason: "bye",
  });
}, 120_000);

test("WebSocketStream.opened rejects when the upgrade fails", async ({ page, cdpSession }) => {
  await page.goto(`${FIXTURE}?fail=1`, { waitUntil: "domcontentloaded" });
  expect(await waitReport(page, cdpSession)).toEqual({ url: FAIL_URL, error: "Error" });
}, 120_000);

test("WebSocketStream reads protocols from its options object", async ({ page, cdpSession }) => {
  await page.goto(`${FIXTURE}?protocol=1`, { waitUntil: "domcontentloaded" });
  expect(await waitReport(page, cdpSession)).toEqual({
    url: PROTOCOL_URL,
    protocol: "chat",
    requested: "chat",
  });
}, 120_000);

test("WebSocketStream keeps the bare protocol sequence form", async ({ page, cdpSession }) => {
  await page.goto(`${FIXTURE}?sequence=1`, { waitUntil: "domcontentloaded" });
  expect(await waitReport(page, cdpSession)).toEqual({
    url: PROTOCOL_URL,
    protocol: "chat",
    requested: "chat",
  });
}, 120_000);

test("WebSocketStream closes before the handshake when its signal aborts", async ({
  page,
  cdpSession,
}) => {
  await page.goto(`${FIXTURE}?abort=1`, { waitUntil: "domcontentloaded" });
  expect(await waitReport(page, cdpSession)).toEqual({ url: WS_URL, error: "Error" });
}, 120_000);

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// window.isSecureContext follows the committed document origin, so loopback http and https are
// secure, a non-localhost http origin is not, and an opaque data: origin is not.

import type { CDPSession, Page } from "@cloudflare/puppeteer";
import { expect, test } from "./harness";
import { setContent } from "./set-content";

// The fixture worker serves by pathname, so the hostname only selects the origin.
const FIXTURE_PATH = "/__fixtures/entity-parse.html";

function readIsSecureContext(page: Page): Promise<boolean> {
  return page.evaluate(() => window.isSecureContext);
}

async function readSandboxedChildSecureContext(
  page: Page,
  cdpSession: CDPSession,
  parentOrigin: string,
): Promise<{ origin: string; isSecureContext: boolean }> {
  const childContexts = new Map<string, number>();
  cdpSession.on("Runtime.executionContextCreated", (event) => {
    const aux = event.context.auxData as { frameId?: string; isDefault?: boolean } | undefined;
    if (aux?.frameId && aux.isDefault !== false) {
      childContexts.set(aux.frameId, event.context.id);
    }
  });
  await cdpSession.send("Page.enable");
  await cdpSession.send("Runtime.enable");
  await page.goto(`${parentOrigin}${FIXTURE_PATH}`, { waitUntil: "load" });
  await page.evaluate((src: string) => {
    const iframe = document.createElement("iframe");
    iframe.setAttribute("sandbox", "allow-scripts");
    iframe.setAttribute("src", src);
    document.body.appendChild(iframe);
  }, `https://ks.invalid${FIXTURE_PATH}`);
  let childFrameId = "";
  await expect
    .poll(
      async () => {
        const tree = await cdpSession.send("Page.getFrameTree");
        childFrameId = tree.frameTree.childFrames?.[0]?.frame.id ?? "";
        return childFrameId;
      },
      { timeout: 20_000 },
    )
    .not.toBe("");
  await expect.poll(() => childContexts.get(childFrameId), { timeout: 20_000 }).toBeTruthy();
  const contextId = childContexts.get(childFrameId);
  const evalResult = await cdpSession.send("Runtime.evaluate", {
    contextId,
    expression:
      "JSON.stringify({ origin: window.origin, isSecureContext: window.isSecureContext })",
    returnByValue: true,
  });
  return JSON.parse(String(evalResult.result.value)) as {
    origin: string;
    isSecureContext: boolean;
  };
}

test("loopback http is a secure context", async ({ page }) => {
  await page.goto(`http://127.0.0.1:8787${FIXTURE_PATH}`, { waitUntil: "load" });
  expect(await readIsSecureContext(page)).toBe(true);
}, 120_000);

test("https is a secure context", async ({ page }) => {
  await page.goto(`https://ks.invalid${FIXTURE_PATH}`, { waitUntil: "load" });
  expect(await readIsSecureContext(page)).toBe(true);
}, 120_000);

test("a non-localhost http origin is not a secure context", async ({ page }) => {
  await page.goto(`http://example.test${FIXTURE_PATH}`, { waitUntil: "load" });
  expect(await readIsSecureContext(page)).toBe(false);
}, 120_000);

// A domain whose name starts with "127." is not an address in 127.0.0.0/8.
test("a domain host that starts with 127. is not a secure context", async ({ page }) => {
  await page.goto(`http://127.example.test:8787${FIXTURE_PATH}`, { waitUntil: "load" });
  expect(await readIsSecureContext(page)).toBe(false);
}, 120_000);

test("a data: page is not a secure context", async ({ page }) => {
  await setContent(page, "<p>x</p>");
  expect(await readIsSecureContext(page)).toBe(false);
}, 120_000);

test("isSecureContext is a readonly enumerable accessor", async ({ page }) => {
  await setContent(page, "<p>x</p>");
  const descriptor = await page.evaluate(() => {
    const own = Object.getOwnPropertyDescriptor(window, "isSecureContext");
    if (own === undefined) return null;
    return {
      hasGetter: typeof own.get === "function",
      hasSetter: typeof own.set === "function",
      hasValue: "value" in own,
      enumerable: own.enumerable,
      configurable: own.configurable,
    };
  });
  expect(descriptor).toEqual({
    hasGetter: true,
    hasSetter: false,
    hasValue: false,
    enumerable: true,
    configurable: true,
  });
}, 120_000);

// Negative control: an insecure context must not disable SubtleCrypto.
test("crypto.subtle stays available on a data: page", async ({ page }) => {
  await setContent(page, "<p>x</p>");
  expect(await page.evaluate(() => typeof crypto.subtle)).toBe("object");
}, 120_000);

// Secure Contexts §3.2: a sandboxed https: iframe has an opaque origin but a trustworthy URL, so
// it stays a secure context when its ancestors are trustworthy and drops to false otherwise.
test("sandboxed https iframe stays secure under https parent", async ({ page, cdpSession }) => {
  const result = await readSandboxedChildSecureContext(page, cdpSession, "https://ks.invalid");
  expect(result).toEqual({ origin: "null", isSecureContext: true });
}, 120_000);

test("sandboxed https iframe is insecure under http parent", async ({ page, cdpSession }) => {
  const result = await readSandboxedChildSecureContext(page, cdpSession, "http://example.test");
  expect(result).toEqual({ origin: "null", isSecureContext: false });
}, 120_000);

test("protocol handler methods are exposed only in secure contexts", async ({ page }) => {
  await page.goto(`https://ks.invalid${FIXTURE_PATH}`, { waitUntil: "load" });
  const secure = await page.evaluate(() => ({
    register: "registerProtocolHandler" in navigator,
    unregister: "unregisterProtocolHandler" in navigator,
  }));
  expect(secure).toEqual({ register: true, unregister: true });

  await page.goto(`http://example.test${FIXTURE_PATH}`, { waitUntil: "load" });
  const insecure = await page.evaluate(() => ({
    register: "registerProtocolHandler" in navigator,
    unregister: "unregisterProtocolHandler" in navigator,
  }));
  expect(insecure).toEqual({ register: false, unregister: false });
}, 120_000);

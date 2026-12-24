// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Security and isolation contract for Batch 4 web-platform APIs:
// navigator.locks, navigator.clipboard, navigator.permissions,
// navigator.sendBeacon, SecurityPolicyViolationEvent, and Trusted Types gating.
import { expect, test } from "./harness";

const ORIGIN_A = "https://origin-a.test";
const ORIGIN_B = "https://origin-b.test";

async function loadPageOnOrigin(
  page: import("@cloudflare/puppeteer").Page,
  origin: string,
  body = "<!doctype html><title>iso</title><p>ok</p>",
): Promise<void> {
  await page.setRequestInterception(true);
  const handler = (req: import("@cloudflare/puppeteer").HTTPRequest) => {
    if (req.url().startsWith(origin)) {
      void req.respond({
        status: 200,
        contentType: "text/html; charset=utf-8",
        body,
      });
    } else {
      void req.abort();
    }
  };
  page.on("request", handler);
  try {
    await page.goto(`${origin}/index.html`, { waitUntil: "load" });
  } finally {
    page.off("request", handler);
    await page.setRequestInterception(false);
  }
}

test("Batch 4 security gates fail closed by default", async ({ page }) => {
  await loadPageOnOrigin(page, ORIGIN_A);

  const report = await page.evaluate(async () => {
    const errName = async (run: () => unknown): Promise<string> => {
      try {
        await run();
        return "ok";
      } catch (error) {
        return error instanceof Error ? error.name : String(error);
      }
    };

    const bigPayload = "x".repeat(65 * 1024);
    const spv = new SecurityPolicyViolationEvent("securitypolicyviolation", {
      effectiveDirective: "script-src",
      violatedDirective: "script-src",
      blockedURI: "inline",
      disposition: "enforce",
    });

    return {
      // Trusted Types must stay unadvertised until CSP + DOM sink enforcement is wired.
      trustedTypesInWindow: "trustedTypes" in window,
      trustedTypesFactoryInWindow: "TrustedTypePolicyFactory" in window,
      // Clipboard fails closed in default "prompt" permission state without user activation.
      clipboardReadText: await errName(() => navigator.clipboard.readText()),
      clipboardRead: await errName(() => navigator.clipboard.read()),
      clipboardWriteTextNoActivation: await errName(() => navigator.clipboard.writeText("secret")),
      // sendBeacon enforces the 64 KiB cap and rejects non-HTTP(S) schemes.
      sendBeaconOverCap: navigator.sendBeacon(`${location.origin}/beacon`, bigPayload),
      sendBeaconNonHttp: await errName(() => navigator.sendBeacon("javascript:alert(1)", "x")),
      // SecurityPolicyViolationEvent is exposed globally.
      spvDirective: spv.effectiveDirective,
      spvDisposition: spv.disposition,
    };
  });

  expect(report).toEqual({
    trustedTypesInWindow: false,
    trustedTypesFactoryInWindow: false,
    clipboardReadText: "NotAllowedError",
    clipboardRead: "NotAllowedError",
    clipboardWriteTextNoActivation: "NotAllowedError",
    sendBeaconOverCap: false,
    sendBeaconNonHttp: "TypeError",
    spvDirective: "script-src",
    spvDisposition: "enforce",
  });
}, 60_000);

test("Batch 4 lock API isolates cross-origin and cross-navigation state", async ({ page }) => {
  await loadPageOnOrigin(page, ORIGIN_A);

  const aResult = await page.evaluate(async () => {
    // Hold a lock that never resolves — navigation teardown must release it cleanly,
    // and unrelated awaited work in the page must not deadlock while it is held.
    let acquired = false;
    void navigator.locks.request("nav-lock", () => {
      acquired = true;
      return new Promise(() => {});
    });
    await new Promise<void>((r) => {
      setTimeout(r, 10);
    });
    return { acquired };
  });
  expect(aResult).toEqual({ acquired: true });

  // Navigate to a different origin: locks from ORIGIN_A must not leak.
  await loadPageOnOrigin(page, ORIGIN_B);
  const bResult = await page.evaluate(async () => {
    const lockAcquiredImmediately = await navigator.locks.request(
      "nav-lock",
      { ifAvailable: true },
      (lock) => lock !== null,
    );
    return { lockAcquiredImmediately };
  });
  expect(bResult).toEqual({ lockAcquiredImmediately: true });

  // Navigate back to ORIGIN_A: the held lock from the previous document must have been released.
  await loadPageOnOrigin(page, ORIGIN_A);
  const aAfterNav = await page.evaluate(async () => {
    const lockAcquiredImmediately = await navigator.locks.request(
      "nav-lock",
      { ifAvailable: true },
      (lock) => lock !== null,
    );
    return { lockAcquiredImmediately };
  });
  expect(aAfterNav).toEqual({ lockAcquiredImmediately: true });
}, 60_000);

test("Batch 4 APIs reject opaque origins (about:blank / sandboxed data URLs)", async ({ page }) => {
  await page.goto("data:text/html,<!doctype html><p>opaque</p>", { waitUntil: "load" });
  const opaque = await page.evaluate(async () => {
    const errName = async (run: () => unknown): Promise<string> => {
      try {
        await run();
        return "ok";
      } catch (error) {
        return error instanceof Error ? error.name : String(error);
      }
    };
    return {
      isSecureContext: window.isSecureContext,
      origin: window.origin,
      // On insecure opaque origins, SecureContext-only APIs must not be exposed at all.
      hasLocks: "locks" in navigator,
      hasClipboard: "clipboard" in navigator,
      errCheck: await errName(() => Promise.resolve()),
    };
  });
  expect(opaque).toEqual({
    isSecureContext: false,
    origin: "null",
    hasLocks: false,
    hasClipboard: false,
    errCheck: "ok",
  });
}, 60_000);

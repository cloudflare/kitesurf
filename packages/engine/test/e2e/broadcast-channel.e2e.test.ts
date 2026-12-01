// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// BroadcastChannel is a page EventTarget with real onmessage/onmessageerror attributes and
// same-document delivery. workerd's native channel is replaced because it is not the page's
// EventTarget and has no event handler attributes.

import type { Page } from "@cloudflare/puppeteer";
import { expect, test } from "./harness";
import { setContent } from "./set-content";

// A real origin, so the delivered MessageEvent.origin is not the opaque "null".
const FIXTURE_URL = "http://127.0.0.1:8787/__fixtures/accessibility.html";

async function openFixture(page: Page): Promise<void> {
  await page.goto(FIXTURE_URL, { waitUntil: "load" });
}

declare global {
  interface Window {
    __ksBroadcast?: {
      isEventTarget: boolean;
      isChannel: boolean;
      tag: string;
      name: string;
      onmessageIsAccessor: boolean;
      received: unknown[];
    };
  }
}

test("a channel delivers a cloned message to other channels of the same name only", async ({
  page,
}) => {
  await setContent(page, "<p>channels</p>");
  const result = await page.evaluate(async () => {
    const source = new BroadcastChannel("probe");
    const peer = new BroadcastChannel("probe");
    const otherName = new BroadcastChannel("other");
    const received: unknown[] = [];
    const otherReceived: unknown[] = [];
    let selfReceived = false;
    peer.onmessage = (event) => received.push(event.data);
    otherName.onmessage = (event) => otherReceived.push(event.data);
    source.onmessage = () => {
      selfReceived = true;
    };
    const payload = { n: 1 };
    source.postMessage(payload);
    payload.n = 2;
    await new Promise((resolve) => setTimeout(resolve, 50));
    source.close();
    peer.close();
    otherName.close();
    return { received, otherReceived, selfReceived };
  });
  expect(result).toEqual({ received: [{ n: 1 }], otherReceived: [], selfReceived: false });
});

test("a delivered message carries the sender's origin", async ({ page }) => {
  await openFixture(page);
  const result = await page.evaluate(async () => {
    const source = new BroadcastChannel("origin-probe");
    const peer = new BroadcastChannel("origin-probe");
    const origin = await new Promise<string>((resolve) => {
      peer.onmessage = (event) => resolve(event.origin);
      source.postMessage("origin");
      setTimeout(() => resolve("timeout"), 1000);
    });
    source.close();
    peer.close();
    return { origin, pageOrigin: location.origin, hrefOrigin: new URL(location.href).origin };
  });
  expect(result.origin).toBe(result.pageOrigin);
  expect(result.origin).toBe(result.hrefOrigin);
  expect(result.origin).toBe("http://127.0.0.1:8787");
}, 120_000);

test("the channel is an EventTarget with IDL handler attributes", async ({ page }) => {
  await setContent(page, "<p>channels</p>");
  const result = await page.evaluate(() => {
    const channel = new BroadcastChannel("probe");
    const onmessage = Object.getOwnPropertyDescriptor(BroadcastChannel.prototype, "onmessage");
    const onmessageerror = Object.getOwnPropertyDescriptor(
      BroadcastChannel.prototype,
      "onmessageerror",
    );
    const out = {
      isEventTarget: channel instanceof EventTarget,
      isChannel: channel instanceof BroadcastChannel,
      tag: Object.prototype.toString.call(channel),
      name: channel.name,
      onmessageIsAccessor: !!onmessage?.get && !!onmessage?.set,
      onmessageerrorIsAccessor: !!onmessageerror?.get && !!onmessageerror?.set,
      initialOnmessage: channel.onmessage,
    };
    channel.close();
    return out;
  });
  expect(result).toEqual({
    isEventTarget: true,
    isChannel: true,
    tag: "[object BroadcastChannel]",
    name: "probe",
    onmessageIsAccessor: true,
    onmessageerrorIsAccessor: true,
    initialOnmessage: null,
  });
});

test("postMessage after close throws InvalidStateError and close stops delivery", async ({
  page,
}) => {
  await setContent(page, "<p>channels</p>");
  const result = await page.evaluate(async () => {
    const source = new BroadcastChannel("probe");
    const closedPeer = new BroadcastChannel("probe");
    const received: unknown[] = [];
    closedPeer.onmessage = (event) => received.push(event.data);
    closedPeer.close();
    source.postMessage("after-close");
    await new Promise((resolve) => setTimeout(resolve, 50));
    source.close();
    let closeError = "";
    try {
      source.postMessage("again");
    } catch (error) {
      closeError = (error as Error).name;
    }
    return { received, closeError };
  });
  expect(result).toEqual({ received: [], closeError: "InvalidStateError" });
});

// Negative control: a page <script> (V8) gets the same interface and delivery, so the fix is not
// specific to Runtime.evaluate.
test("a page script sees the same channel interface", async ({ page }) => {
  await setContent(
    page,
    `<script>
      const source = new BroadcastChannel("probe");
      const peer = new BroadcastChannel("probe");
      const received = [];
      peer.onmessage = (event) => received.push(event.data);
      source.postMessage("v8");
      const onmessage = Object.getOwnPropertyDescriptor(BroadcastChannel.prototype, "onmessage");
      window.__ksBroadcast = {
        isEventTarget: source instanceof EventTarget,
        isChannel: source instanceof BroadcastChannel,
        tag: Object.prototype.toString.call(source),
        name: source.name,
        onmessageIsAccessor: !!onmessage.get && !!onmessage.set,
        received,
      };
      setTimeout(() => {
        source.close();
        peer.close();
      }, 50);
    </script>`,
    { waitUntil: "domcontentloaded" },
  );
  await page.waitForFunction(() => (window.__ksBroadcast?.received.length ?? 0) > 0);
  const result = await page.evaluate(() => window.__ksBroadcast);
  expect(result).toEqual({
    isEventTarget: true,
    isChannel: true,
    tag: "[object BroadcastChannel]",
    name: "probe",
    onmessageIsAccessor: true,
    received: ["v8"],
  });
});

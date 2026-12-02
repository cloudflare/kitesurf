// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// CloseWatcher is an EventTarget with requestClose/close/destroy and oncancel/onclose. Frameworks
// use it to intercept Escape before a dialog closes.

import { expect, test } from "./harness";
import { setContent } from "./set-content";

declare global {
  interface CloseWatcher extends EventTarget {
    requestClose(): void;
    close(): void;
    destroy(): void;
    oncancel: ((event: Event) => void) | null;
    onclose: ((event: Event) => void) | null;
  }
  var CloseWatcher: {
    prototype: CloseWatcher;
    new (options?: { signal?: AbortSignal }): CloseWatcher;
  };
  interface Window {
    __ksCloseWatcher?: {
      isEventTarget: boolean;
      isWatcher: boolean;
      tag: string;
      cancelIsAccessor: boolean;
      closeIsAccessor: boolean;
    };
  }
}

test("CloseWatcher is an EventTarget with IDL handler attributes", async ({ page }) => {
  await setContent(page, "<p>watcher</p>");
  const result = await page.evaluate(() => {
    const watcher = new CloseWatcher();
    const oncancel = Object.getOwnPropertyDescriptor(CloseWatcher.prototype, "oncancel");
    const onclose = Object.getOwnPropertyDescriptor(CloseWatcher.prototype, "onclose");
    const out = {
      isEventTarget: watcher instanceof EventTarget,
      isWatcher: watcher instanceof CloseWatcher,
      tag: Object.prototype.toString.call(watcher),
      constructorName: CloseWatcher.name,
      constructorLength: CloseWatcher.length,
      cancelIsAccessor: !!oncancel?.get && !!oncancel?.set,
      closeIsAccessor: !!onclose?.get && !!onclose?.set,
      initialOncancel: watcher.oncancel,
    };
    watcher.destroy();
    return out;
  });
  expect(result).toEqual({
    isEventTarget: true,
    isWatcher: true,
    tag: "[object CloseWatcher]",
    constructorName: "CloseWatcher",
    constructorLength: 0,
    cancelIsAccessor: true,
    closeIsAccessor: true,
    initialOncancel: null,
  });
});

test("requestClose fires cancel then close, and a prevented cancel stops close", async ({
  page,
}) => {
  await setContent(page, "<p>watcher</p>");
  const result = await page.evaluate(() => {
    const order: string[] = [];
    const plain = new CloseWatcher();
    plain.oncancel = () => order.push("cancel");
    plain.onclose = () => order.push("close");
    plain.requestClose();
    plain.requestClose();

    const preventedOrder: string[] = [];
    const prevented = new CloseWatcher();
    prevented.oncancel = (event) => {
      preventedOrder.push("cancel");
      event.preventDefault();
    };
    prevented.onclose = () => preventedOrder.push("close");
    prevented.requestClose();
    prevented.requestClose();
    return { order, preventedOrder };
  });
  expect(result).toEqual({
    // The second requestClose is a no-op: the first closed the watcher.
    order: ["cancel", "close"],
    preventedOrder: ["cancel", "cancel"],
  });
});

test("close() fires only close and destroy() fires nothing", async ({ page }) => {
  await setContent(page, "<p>watcher</p>");
  const result = await page.evaluate(() => {
    const closedOrder: string[] = [];
    const closed = new CloseWatcher();
    closed.oncancel = () => closedOrder.push("cancel");
    closed.onclose = () => closedOrder.push("close");
    closed.close();
    closed.requestClose();

    const destroyedOrder: string[] = [];
    const destroyed = new CloseWatcher();
    destroyed.oncancel = () => destroyedOrder.push("cancel");
    destroyed.onclose = () => destroyedOrder.push("close");
    destroyed.destroy();
    destroyed.requestClose();
    destroyed.close();
    return { closedOrder, destroyedOrder };
  });
  expect(result).toEqual({ closedOrder: ["close"], destroyedOrder: [] });
});

test("handlers that re-enter close() and requestClose() do not recurse", async ({ page }) => {
  await setContent(page, "<p>watcher</p>");
  const result = await page.evaluate(() => {
    const closeReentry: string[] = [];
    const closing = new CloseWatcher();
    closing.onclose = () => {
      closeReentry.push("close");
      closing.close();
      closing.requestClose();
    };
    closing.close();

    const cancelReentry: string[] = [];
    const cancelling = new CloseWatcher();
    cancelling.oncancel = () => {
      cancelReentry.push("cancel");
      cancelling.requestClose();
    };
    cancelling.onclose = () => cancelReentry.push("close");
    cancelling.requestClose();

    const destroyed: string[] = [];
    const destroyedWatcher = new CloseWatcher();
    destroyedWatcher.oncancel = () => destroyed.push("cancel");
    destroyedWatcher.onclose = () => destroyed.push("close");
    destroyedWatcher.destroy();
    destroyedWatcher.requestClose();
    destroyedWatcher.close();
    return { closeReentry, cancelReentry, destroyed };
  });
  expect(result).toEqual({
    // close() deactivates before firing, so the handler's close() and requestClose() return.
    closeReentry: ["close"],
    // requestClose() returns early while the cancel action runs, then closes once.
    cancelReentry: ["cancel", "close"],
    destroyed: [],
  });
});

test("an AbortSignal destroys the watcher", async ({ page }) => {
  await setContent(page, "<p>watcher</p>");
  const result = await page.evaluate(() => {
    const controller = new AbortController();
    const events: string[] = [];
    const watcher = new CloseWatcher({ signal: controller.signal });
    watcher.oncancel = () => events.push("cancel");
    watcher.onclose = () => events.push("close");
    controller.abort();
    watcher.requestClose();

    const preAborted = new AbortController();
    preAborted.abort();
    const alreadyAborted = new CloseWatcher({ signal: preAborted.signal });
    alreadyAborted.oncancel = () => events.push("pre-cancel");
    alreadyAborted.requestClose();
    return events;
  });
  expect(result).toEqual([]);
});

// Negative control: a page <script> (V8) gets the same interface and event order.
test("a page script sees the same close watcher", async ({ page }) => {
  await setContent(
    page,
    `<script>
      const order = [];
      const watcher = new CloseWatcher();
      watcher.oncancel = () => order.push("cancel");
      watcher.onclose = () => order.push("close");
      watcher.requestClose();
      const oncancel = Object.getOwnPropertyDescriptor(CloseWatcher.prototype, "oncancel");
      window.__ksCloseWatcher = {
        isEventTarget: watcher instanceof EventTarget,
        isWatcher: watcher instanceof CloseWatcher,
        tag: Object.prototype.toString.call(watcher),
        cancelIsAccessor: !!oncancel.get && !!oncancel.set,
        closeIsAccessor: !!Object.getOwnPropertyDescriptor(CloseWatcher.prototype, "onclose").set,
        order,
      };
    </script>`,
    { waitUntil: "domcontentloaded" },
  );
  const result = await page.evaluate(() => window.__ksCloseWatcher);
  expect(result).toEqual({
    isEventTarget: true,
    isWatcher: true,
    tag: "[object CloseWatcher]",
    cancelIsAccessor: true,
    closeIsAccessor: true,
    order: ["cancel", "close"],
  });
});

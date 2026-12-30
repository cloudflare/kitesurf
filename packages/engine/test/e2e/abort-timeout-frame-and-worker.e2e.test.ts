// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// A timeout belongs to the realm that created it: it stops when the frame detaches, and it
// keeps a dedicated worker alive until it fires.
import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("AbortSignal.timeout from a detached iframe does not abort", async ({ page }) => {
  await setContent(page, `<iframe id="frame"></iframe>`);
  const result = await page.evaluate(async () => {
    const frame = document.getElementById("frame") as HTMLIFrameElement;
    const frameWindow = frame.contentWindow as Window & typeof globalThis;
    const signal = frameWindow.AbortSignal.timeout(5);
    let fired = false;
    signal.addEventListener("abort", () => {
      fired = true;
    });
    frame.remove();
    await new Promise((resolve) => setTimeout(resolve, 30));
    return { fired, aborted: signal.aborted };
  });
  expect(result).toEqual({ fired: false, aborted: false });
}, 60_000);

test("a dedicated worker stays alive for AbortSignal.timeout", async ({ page }) => {
  await setContent(page, "<p>x</p>");
  const reply = await page.evaluate(async () => {
    const source = `
      const signal = AbortSignal.timeout(5);
      signal.onabort = () => postMessage({ aborted: signal.aborted, name: signal.reason.name });`;
    const url = URL.createObjectURL(new Blob([source], { type: "text/javascript" }));
    const worker = new Worker(url);
    const reply = await new Promise((resolve) => {
      worker.onmessage = (event) => resolve(event.data);
    });
    worker.terminate();
    return reply;
  });
  expect(reply).toEqual({ aborted: true, name: "TimeoutError" });
}, 60_000);

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// ProgressEvent is a real Event subclass and FileReader/XHR dispatch it.
import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("ProgressEvent carries its init members", async ({ page }) => {
  await setContent(page, "<div></div>", { waitUntil: "domcontentloaded" });
  const result = await page.evaluate(() => {
    const event = new ProgressEvent("progress", {
      lengthComputable: true,
      loaded: 3,
      total: 5,
    });
    return {
      isEvent: event instanceof Event,
      isProgressEvent: event instanceof ProgressEvent,
      type: event.type,
      lengthComputable: event.lengthComputable,
      loaded: event.loaded,
      total: event.total,
      defaults: new ProgressEvent("progress").lengthComputable,
    };
  });
  expect(result).toEqual({
    isEvent: true,
    isProgressEvent: true,
    type: "progress",
    lengthComputable: true,
    loaded: 3,
    total: 5,
    defaults: false,
  });
}, 60_000);

test("FileReader and XMLHttpRequest dispatch ProgressEvent", async ({ page }) => {
  await setContent(page, "<div></div>", { waitUntil: "domcontentloaded" });
  const result = await page.evaluate(async () => {
    const readFile = await new Promise<Record<string, unknown>>((resolve) => {
      const reader = new FileReader();
      reader.onprogress = (event) => {
        resolve({
          isProgressEvent: event instanceof ProgressEvent,
          lengthComputable: event.lengthComputable,
          loaded: event.loaded,
          total: event.total,
        });
      };
      reader.onerror = () => resolve({ error: true });
      reader.readAsText(new Blob(["hello"]));
    });
    const request = await new Promise<Record<string, unknown>>((resolve) => {
      const url = URL.createObjectURL(new Blob(["hello"]));
      const xhr = new XMLHttpRequest();
      xhr.onprogress = (event) => {
        resolve({
          isProgressEvent: event instanceof ProgressEvent,
          lengthComputable: event.lengthComputable,
          loaded: event.loaded,
          total: event.total,
          text: xhr.responseText,
        });
      };
      xhr.onerror = () => resolve({ error: true });
      xhr.open("GET", url);
      xhr.send();
    });
    return { readFile, request };
  });
  expect(result.readFile).toEqual({
    isProgressEvent: true,
    lengthComputable: true,
    loaded: 5,
    total: 5,
  });
  expect(result.request).toEqual({
    isProgressEvent: true,
    lengthComputable: true,
    loaded: 5,
    total: 5,
    text: "hello",
  });
}, 60_000);

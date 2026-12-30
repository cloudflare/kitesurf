// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";

const PAGE = "https://ks.invalid/__fixtures/policy-doc.html";

test("revoked blob URLs stop working for fetch, img and Worker", async ({ page }) => {
  await page.goto(PAGE, { waitUntil: "load" });
  const actual = await page.evaluate(async () => {
    const svg = '<svg xmlns="http://www.w3.org/2000/svg" width="1" height="1"/>';
    const url = (type: string, body: BlobPart) => URL.createObjectURL(new Blob([body], { type }));
    const revoke = (u: string) => (URL.revokeObjectURL(u), u);
    const img = (src: string) =>
      new Promise<string>((resolve) => {
        const el = new Image();
        el.onload = () => resolve("load");
        el.onerror = () => resolve("error");
        document.body.append(el);
        el.src = src;
      });
    const worker = (u: string) =>
      new Promise<string>((resolve) => {
        try {
          const w = new Worker(u);
          w.onmessage = () => (w.terminate(), resolve("message"));
          w.onerror = () => resolve("error");
        } catch (error) {
          resolve("throw:" + (error as Error).name);
        }
      });
    const deadImg = await img(revoke(url("image/svg+xml", svg)));
    const deadWorker = await worker(revoke(url("text/javascript", "postMessage(1)")));
    const fetchUrl = url("text/plain", "x");
    const liveFetch = await (await fetch(fetchUrl)).text();
    const deadFetch = await fetch(revoke(fetchUrl)).then(
      () => "ok",
      (e: Error) => e.name,
    );
    return [deadImg, deadWorker, liveFetch, deadFetch];
  });
  expect(actual).toEqual(["error", "throw:SecurityError", "x", "TypeError"]);
}, 60_000);
test("Cache API resolves relative URLs and Requests against the document base", async ({
  page,
}) => {
  await page.goto(PAGE, { waitUntil: "load" });
  const actual = await page.evaluate(async () => {
    const cache = await caches.open("relative-urls");
    const resolved = new URL("polls", document.baseURI).pathname;
    await cache.put("polls", new Response("put"));
    const put = await (await cache.match("polls"))?.text();
    const fromStorage = await (await caches.match("polls"))?.text();
    const fromRequest = await (await cache.match(new Request("polls")))?.text();
    const added = await cache.add("policy-doc.html").then(Boolean, () => false);
    const invalid = await cache.match("http://[bad").catch((e: Error) => e.name);
    await caches.delete("relative-urls");
    return [resolved, put, fromStorage, fromRequest, added, invalid];
  });
  expect(actual).toEqual(["/__fixtures/polls", "put", "put", "put", true, "TypeError"]);
}, 60_000);
test("navigator exposes Chrome's vendor and product fields on Navigator.prototype", async ({
  page,
}) => {
  await setContent(page, "<!doctype html><body></body>");
  const actual = await page.evaluate(() => {
    const names = ["vendor", "vendorSub", "product", "productSub", "appCodeName"];
    const proto = Object.getPrototypeOf(navigator);
    const values = names.map((name) => (navigator as unknown as Record<string, string>)[name]);
    const d = Object.getOwnPropertyDescriptor(proto, "vendor");
    const readonly =
      typeof d?.get === "function" && d.enumerable && !Object.hasOwn(navigator, "vendor");
    return [values, proto === Navigator.prototype, readonly, d?.set === undefined];
  });
  expect(actual).toEqual([["Google Inc.", "", "Gecko", "20030107", "Mozilla"], true, true, true]);
}, 60_000);

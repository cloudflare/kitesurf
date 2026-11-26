// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// XMLHttpRequest.responseXML (XHR §4.7.6): a document response parses the body only when its
// final MIME type is HTML (responseType "document" only) or XML, and `response` returns the same
// cached document. Every other responseType throws InvalidStateError on access.

import { expect, test } from "./harness";

const PAGE = "https://ks.invalid/__fixtures/echo-headers.html";
const XML = "<root><item>ok</item></root>";

test("responseType=document parses an XML body into responseXML and response", async ({ page }) => {
  await page.goto(PAGE, { waitUntil: "domcontentloaded" });
  const result = (await page.evaluate(
    (xml: string) =>
      new Promise((resolve, reject) => {
        const url = URL.createObjectURL(new Blob([xml], { type: "application/xml" }));
        const xhr = new XMLHttpRequest();
        xhr.open("GET", url);
        xhr.responseType = "document";
        xhr.onload = () => {
          const doc = xhr.responseXML;
          resolve({
            readyState: xhr.readyState,
            nonNull: doc !== null,
            sameAsResponse: xhr.response === doc,
            contentType: doc?.contentType ?? null,
            rootTagName: doc?.documentElement?.tagName ?? null,
            text: doc?.documentElement?.textContent ?? null,
          });
        };
        xhr.onerror = () => reject(new Error("xhr failed"));
        xhr.send();
      }),
    XML,
  )) as {
    readyState: number;
    nonNull: boolean;
    sameAsResponse: boolean;
    contentType: string | null;
    rootTagName: string | null;
    text: string | null;
  };

  expect(result).toEqual({
    readyState: 4,
    nonNull: true,
    sameAsResponse: true,
    contentType: "application/xml",
    rootTagName: "root",
    text: "ok",
  });
}, 120_000);

test("responseXML throws InvalidStateError for a non-document responseType", async ({ page }) => {
  await page.goto(PAGE, { waitUntil: "domcontentloaded" });
  const result = (await page.evaluate(
    (xml: string) =>
      new Promise((resolve, reject) => {
        const url = URL.createObjectURL(new Blob([xml], { type: "application/xml" }));
        const xhr = new XMLHttpRequest();
        xhr.open("GET", url);
        xhr.responseType = "text";
        xhr.onload = () => {
          try {
            void xhr.responseXML;
            resolve({ threw: false, name: null, isDomException: false });
          } catch (err) {
            resolve({
              threw: true,
              name: (err as DOMException).name,
              isDomException: err instanceof DOMException,
            });
          }
        };
        xhr.onerror = () => reject(new Error("xhr failed"));
        xhr.send();
      }),
    XML,
  )) as { threw: boolean; name: string | null; isDomException: boolean };

  expect(result).toEqual({ threw: true, name: "InvalidStateError", isDomException: true });
}, 120_000);

test("responseXML is null for a text/html body with the default responseType", async ({ page }) => {
  await page.goto(PAGE, { waitUntil: "domcontentloaded" });
  const result = (await page.evaluate(
    () =>
      new Promise((resolve, reject) => {
        const url = URL.createObjectURL(new Blob(["<p>hi</p>"], { type: "text/html" }));
        const xhr = new XMLHttpRequest();
        xhr.open("GET", url);
        xhr.onload = () => {
          resolve({
            responseType: xhr.responseType,
            responseXML: xhr.responseXML,
            responseText: xhr.responseText,
          });
        };
        xhr.onerror = () => reject(new Error("xhr failed"));
        xhr.send();
      }),
  )) as { responseType: string; responseXML: Document | null; responseText: string };

  expect(result.responseType).toBe("");
  expect(result.responseXML).toBeNull();
  expect(result.responseText).toBe("<p>hi</p>");
}, 120_000);

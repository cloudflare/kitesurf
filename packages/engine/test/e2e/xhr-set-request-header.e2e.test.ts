// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// XMLHttpRequest.setRequestHeader validates the name as an HTTP token and the value as Fetch's
// header value (trimmed HTTP whitespace, no NUL/LF/CR), throwing SyntaxError instead of letting
// send() drop the header silently.

import { expect, test } from "./harness";

const PAGE = "https://ks.invalid/__fixtures/echo-headers.html";
const ECHO = "https://ks.invalid/__fixtures/echo-headers.json";

// Sends one GET with these headers applied in order and resolves the header map the server saw.
function sendWithHeaders(headers: Array<[string, string]>): string {
  return `
    new Promise((resolve, reject) => {
      const xhr = new XMLHttpRequest();
      xhr.open("GET", ${JSON.stringify(ECHO)});
      for (const [name, value] of ${JSON.stringify(headers)}) xhr.setRequestHeader(name, value);
      xhr.onload = () => resolve(JSON.parse(xhr.responseText));
      xhr.onerror = () => reject(new Error("xhr failed"));
      xhr.send();
    })
  `;
}

test("setRequestHeader strips HTTP whitespace and keeps other bytes", async ({ page }) => {
  await page.goto(PAGE, { waitUntil: "domcontentloaded" });
  const seen = (await page.evaluate(
    sendWithHeaders([
      ["X-Test", "  value\t"],
      ["X-Empty", "\n"],
      ["X-Ctl", "\u000b"],
      ["X-Ctl2", "\u0001"],
      ["X-Test", "more"],
    ]),
  )) as Record<string, string>;

  expect(seen["x-test"]).toBe("value, more");
  expect(seen["x-empty"]).toBe("");
  expect(seen["x-ctl"]).toBe("\u000b");
  expect(seen["x-ctl2"]).toBe("\u0001");
}, 120_000);

test("setRequestHeader rejects an invalid name or value with SyntaxError", async ({ page }) => {
  await page.goto(PAGE, { waitUntil: "domcontentloaded" });
  const invalid: Array<[string, string]> = [
    ["X-Bad", "a\u0000b"],
    ["X-Bad", "a\r\nb"],
    ["X-Bad", "a\nb"],
    ["Bad Name", "v"],
    ["Bad:Name", "v"],
    ["", "v"],
    ["Bad(Name)", "v"],
  ];
  const result = (await page.evaluate(`
    (() => {
      const xhr = new XMLHttpRequest();
      xhr.open("GET", ${JSON.stringify(ECHO)});
      const errors = ${JSON.stringify(invalid)}.map(([name, value]) => {
        try {
          xhr.setRequestHeader(name, value);
          return "accepted";
        } catch (err) {
          return { name: err.name, isDomException: err instanceof DOMException };
        }
      });
      // A rejected call must leave the header list usable for the next valid one.
      xhr.setRequestHeader("X-Ok", "1");
      return new Promise((resolve, reject) => {
        xhr.onload = () => resolve({ errors, seen: JSON.parse(xhr.responseText) });
        xhr.onerror = () => reject(new Error("xhr failed"));
        xhr.send();
      });
    })()
  `)) as {
    errors: unknown[];
    seen: Record<string, string>;
  };

  expect(result.errors).toEqual(invalid.map(() => ({ name: "SyntaxError", isDomException: true })));
  expect(result.seen["x-bad"]).toBeUndefined();
  expect(result.seen["x-ok"]).toBe("1");
}, 120_000);

test("setRequestHeader checks state first and ignores forbidden headers", async ({ page }) => {
  await page.goto(PAGE, { waitUntil: "domcontentloaded" });
  const result = (await page.evaluate(`
    (() => {
      const xhr = new XMLHttpRequest();
      const beforeOpen = [["X-Test", "v"], ["Bad Name", "v"]].map(([name, value]) => {
        try {
          xhr.setRequestHeader(name, value);
          return "accepted";
        } catch (err) {
          return err.name;
        }
      });
      xhr.open("GET", ${JSON.stringify(ECHO)});
      let forbiddenThrew = false;
      try {
        xhr.setRequestHeader("Cookie", "a=1");
      } catch {
        forbiddenThrew = true;
      }
      return new Promise((resolve, reject) => {
        xhr.onload = () => resolve({ beforeOpen, forbiddenThrew, seen: JSON.parse(xhr.responseText) });
        xhr.onerror = () => reject(new Error("xhr failed"));
        xhr.send();
      });
    })()
  `)) as {
    beforeOpen: string[];
    forbiddenThrew: boolean;
    seen: Record<string, string>;
  };

  expect(result.beforeOpen).toEqual(["InvalidStateError", "InvalidStateError"]);
  expect(result.forbiddenThrew).toBe(false);
  expect(result.seen.cookie).toBeUndefined();
}, 120_000);

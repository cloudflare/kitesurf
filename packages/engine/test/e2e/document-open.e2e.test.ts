// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("document.open() removes the old document before the next write", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><html class="old"><head><style>p { color: red }</style></head><body class="old"><p>orig</p></body></html>`,
  );
  const r = await page.evaluate(() => {
    const oldRoot = document.documentElement;
    document.open();
    const childrenAfterOpen = document.childNodes.length;
    document.write("<!doctype html><p>one</p>");
    document.write("<p>two</p>");
    document.close();
    return {
      childrenAfterOpen,
      oldRootConnected: oldRoot.isConnected,
      text: [...document.querySelectorAll("p")].map((p) => p.textContent),
      color: getComputedStyle(document.querySelector("p")!).color,
      classes: [document.documentElement.className, document.body.className],
      root: [...document.documentElement.children].map((e) => e.localName),
    };
  });
  expect(r).toEqual({
    childrenAfterOpen: 0,
    oldRootConnected: false,
    text: ["one", "two"],
    color: "rgb(0, 0, 0)",
    classes: ["", ""],
    root: ["head", "body"],
  });
});

test("document.open() and close() without a write leave an empty page", async ({ page }) => {
  await setContent(page, `<!doctype html><p>orig</p>`);
  const html = await page.evaluate(() => {
    document.open();
    document.close();
    return document.documentElement.outerHTML;
  });
  expect(html).toBe("<html><head></head><body></body></html>");
});

test("document.open() from a script the parser is running keeps the page", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><p>before</p><script>document.open(); document.write("<p>written</p>"); document.close();</script><p>after</p>`,
  );
  const text = await page.evaluate(() =>
    [...document.querySelectorAll("p")].map((p) => p.textContent),
  );
  expect(text).toEqual(["before", "written", "after"]);
});

const paragraphs = () => [...document.querySelectorAll("p")].map((p) => p.textContent);

test("document.open() from a written script keeps the markup around it", async ({ page }) => {
  await setContent(page, `<!doctype html><p>orig</p>`);
  await page.evaluate(() => {
    document.open();
    document.write(
      `<p>before</p><script>document.open(); document.write("<p>written</p>"); document.close();</script><p>after</p>`,
    );
    document.close();
  });
  expect(await page.evaluate(paragraphs)).toEqual(["before", "written", "after"]);
});

test("adopted style sheets still apply after document.open()", async ({ page }) => {
  await setContent(page, `<!doctype html><p>orig</p>`);
  const color = await page.evaluate(() => {
    const sheet = new CSSStyleSheet();
    sheet.replaceSync("p { color: rgb(0, 128, 0) }");
    document.adoptedStyleSheets = [sheet];
    document.open();
    document.write("<p>new</p>");
    document.close();
    return getComputedStyle(document.querySelector("p")!).color;
  });
  expect(color).toBe("rgb(0, 128, 0)");
});

test("document.open() with three arguments opens a window and keeps the page", async ({ page }) => {
  await setContent(page, `<!doctype html><p>orig</p>`);
  await page.evaluate(() => void document.open("about:blank", "w", "width=100"));
  expect(await page.evaluate(paragraphs)).toEqual(["orig"]);
});

test("document.open() throws in an XHTML document and keeps it", async ({ page }) => {
  await page.goto(
    `data:application/xhtml+xml,${encodeURIComponent(`<html xmlns="http://www.w3.org/1999/xhtml"><body><p>orig</p></body></html>`)}`,
  );
  const error = await page.evaluate(() => {
    try {
      document.open();
    } catch (e) {
      return (e as DOMException).name;
    }
    return "none";
  });
  expect(error).toBe("InvalidStateError");
  expect(await page.evaluate(paragraphs)).toEqual(["orig"]);
});

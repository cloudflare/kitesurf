// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// navigator.clipboard implements the same-document, in-memory clipboard: writeText/readText
// roundtrip the last string, and write/read roundtrip ClipboardItems. The system clipboard,
// other pages, and permission prompts are out of scope.

import type { Page } from "@cloudflare/puppeteer";
import { expect, test } from "./harness";

const FIXTURE_URL = "http://127.0.0.1:8787/__fixtures/accessibility.html";

async function openFixture(page: Page): Promise<void> {
  await page.goto(FIXTURE_URL, { waitUntil: "load" });
}

test("writeText and write share one clipboard state", async ({ page }) => {
  await openFixture(page);
  const result = await page.evaluate(async () => {
    const item = new ClipboardItem({ "text/plain": new Blob(["y"], { type: "text/plain" }) });
    await navigator.clipboard.writeText("hello");
    const afterTextRead = await navigator.clipboard.read();
    const first = afterTextRead.at(0);
    const afterTextItemText = first ? await (await first.getType("text/plain")).text() : "";
    const afterTextReadText = await navigator.clipboard.readText();
    await navigator.clipboard.write([item]);
    const afterWriteReadText = await navigator.clipboard.readText();
    let symbolError = "";
    try {
      await Reflect.apply(navigator.clipboard.writeText, navigator.clipboard, [Symbol("x")]);
    } catch (error) {
      symbolError = (error as Error).name;
    }
    return {
      afterTextTypes: afterTextRead.map((entry) => entry.types),
      afterTextReadText,
      afterTextItemText,
      afterWriteReadText,
      symbolError,
    };
  });
  expect(result).toEqual({
    afterTextTypes: [["text/plain"]],
    afterTextReadText: "hello",
    afterTextItemText: "hello",
    afterWriteReadText: "y",
    symbolError: "TypeError",
  });
}, 120_000);

test("navigator.clipboard is a Clipboard", async ({ page }) => {
  await openFixture(page);
  const result = await page.evaluate(() => navigator.clipboard instanceof Clipboard);
  expect(result).toBe(true);
}, 120_000);

test("writeText and readText roundtrip the last string", async ({ page }) => {
  await openFixture(page);
  const result = await page.evaluate(async () => {
    await navigator.clipboard.writeText("first");
    await navigator.clipboard.writeText("hi");
    return navigator.clipboard.readText();
  });
  expect(result).toBe("hi");
}, 120_000);

test("ClipboardItem exposes its types and the stored Blob", async ({ page }) => {
  await openFixture(page);
  const result = await page.evaluate(async () => {
    const item = new ClipboardItem({ "text/plain": new Blob(["x"], { type: "text/plain" }) });
    const blob = await item.getType("text/plain");
    const missing = await item.getType("image/png").then(
      () => "resolved",
      (error: Error) => error.name,
    );
    return {
      types: item.types,
      isBlob: blob instanceof Blob,
      text: await blob.text(),
      missing,
    };
  });
  expect(result).toEqual({
    types: ["text/plain"],
    isBlob: true,
    text: "x",
    missing: "NotFoundError",
  });
}, 120_000);

test("write and read roundtrip ClipboardItems", async ({ page }) => {
  await openFixture(page);
  const result = await page.evaluate(async () => {
    const item = new ClipboardItem({ "text/plain": new Blob(["y"], { type: "text/plain" }) });
    await navigator.clipboard.write([item]);
    const items = await navigator.clipboard.read();
    const first = items[0];
    return {
      count: items.length,
      types: items.map((entry) => entry.types),
      text: first === undefined ? null : await (await first.getType("text/plain")).text(),
    };
  });
  expect(result.count).toBe(1);
  expect(result.types).toEqual([["text/plain"]]);
  expect(result.text).toBe("y");
}, 120_000);

test("ClipboardItem.supports accepts text/plain and text/html only", async ({ page }) => {
  await openFixture(page);
  const result = await page.evaluate(() => ({
    plain: ClipboardItem.supports("text/plain"),
    html: ClipboardItem.supports("text/html"),
    png: ClipboardItem.supports("image/png"),
  }));
  expect(result).toEqual({ plain: true, html: true, png: false });
}, 120_000);

test("ClipboardItem requires a non-empty record of Blobs", async ({ page }) => {
  await openFixture(page);
  const result = await page.evaluate(() => {
    const outcome = (construct: () => unknown) => {
      try {
        construct();
        return "did-not-throw";
      } catch (error) {
        return error instanceof TypeError ? "TypeError" : String(error);
      }
    };
    return {
      empty: outcome(() => new ClipboardItem({})),
      array: outcome(() => Reflect.construct(ClipboardItem, [[]])),
      string: outcome(() => new ClipboardItem({ "text/plain": "x" })),
    };
  });
  expect(result).toEqual({ empty: "TypeError", array: "TypeError", string: "TypeError" });
}, 120_000);

test("new Clipboard() throws a TypeError", async ({ page }) => {
  await openFixture(page);
  const outcome = await page.evaluate(() => {
    try {
      new Clipboard();
      return "did-not-throw";
    } catch (error) {
      return error instanceof TypeError ? "TypeError" : String(error);
    }
  });
  expect(outcome).toBe("TypeError");
}, 120_000);

// Negative control: the installed clipboard is readonly, so a page assignment cannot replace it.
// Boa's descriptor trap reports every bridged data property as writable, so assert the effect:
// the assignment is refused and the value is unchanged.
test("navigator.clipboard is not writable", async ({ page }) => {
  await openFixture(page);
  const result = await page.evaluate(() => {
    const before = navigator.clipboard;
    const assigned = Reflect.set(navigator, "clipboard", null);
    return {
      assigned,
      replaced: navigator.clipboard !== before,
      isNull: navigator.clipboard === null,
      stillClipboard: navigator.clipboard instanceof Clipboard,
    };
  });
  expect(result).toEqual({
    assigned: false,
    replaced: false,
    isNull: false,
    stillClipboard: true,
  });
}, 120_000);

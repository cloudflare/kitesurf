// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("document.title strips and collapses ASCII whitespace", async ({ page, cdpSession }) => {
  await setContent(
    page,
    "<!doctype html><head><title>\n   A   B\t C \n</title></head><body></body>",
  );

  const initial = await page.evaluate(() => ({
    title: document.title,
    textContent: document.querySelector("title")?.textContent ?? null,
  }));
  expect(initial).toEqual({
    title: "A B C",
    textContent: "\n   A   B\t C \n",
  });
  expect(await page.title()).toBe("A B C");

  const history = await cdpSession.send("Page.getNavigationHistory");
  expect(history.entries[history.currentIndex]?.title).toBe("A B C");

  const { targetInfos } = await cdpSession.send("Target.getTargets");
  const pageTarget = targetInfos.find((t) => t.type === "page");
  expect(pageTarget?.title).toBe("A B C");

  const afterSet = await page.evaluate(() => {
    document.title = "  two\t\tspaces  ";
    return {
      title: document.title,
      textContent: document.querySelector("title")?.textContent ?? null,
    };
  });
  expect(afterSet).toEqual({
    title: "two spaces",
    textContent: "  two\t\tspaces  ",
  });

  const nbsp = await page.evaluate(() => {
    document.title = " \t a\u00a0b \r\n";
    return {
      title: document.title,
      textContent: document.querySelector("title")?.textContent ?? null,
    };
  });
  expect(nbsp).toEqual({
    title: "a\u00a0b",
    textContent: " \t a\u00a0b \r\n",
  });
}, 60_000);

test("detached and parsed documents match live title normalization", async ({ page }) => {
  await setContent(page, "<!doctype html><title>live</title>");

  const results = await page.evaluate(() => {
    const detached = document.implementation.createHTMLDocument("d");
    const defaultTitle = detached.title;

    detached.title = "\n   A   B\t C \n";
    const detachedCollapsed = detached.title;
    const detachedRaw = detached.querySelector("title")?.textContent ?? null;

    detached.title = "  a\u00a0b  ";
    const detachedNbsp = detached.title;

    const nbspDoc = document.implementation.createHTMLDocument("a\u00a0b");
    const nbspInitial = nbspDoc.title;

    const vtDoc = document.implementation.createHTMLDocument("\u000b\u00a0x\u000b");
    const vtTitle = vtDoc.title;

    const parsed = new DOMParser().parseFromString(
      "<title>\n  Parsed\t\tTitle \r\n</title>",
      "text/html",
    );
    const parsedNbsp = new DOMParser().parseFromString("<title>  a\u00a0b  </title>", "text/html");

    return {
      defaultTitle,
      detachedCollapsed,
      detachedRaw,
      detachedNbsp,
      nbspInitial,
      vtTitle,
      parsedTitle: parsed.title,
      parsedNbspTitle: parsedNbsp.title,
    };
  });

  expect(results).toEqual({
    defaultTitle: "d",
    detachedCollapsed: "A B C",
    detachedRaw: "\n   A   B\t C \n",
    detachedNbsp: "a\u00a0b",
    nbspInitial: "a\u00a0b",
    vtTitle: "\u000b\u00a0x\u000b",
    parsedTitle: "Parsed Title",
    parsedNbspTitle: "a\u00a0b",
  });
}, 60_000);

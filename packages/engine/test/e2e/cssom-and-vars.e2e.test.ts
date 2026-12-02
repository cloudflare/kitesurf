// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("document.styleSheets excludes adopted mirrors and keeps their cascade order", async ({
  page,
}) => {
  await setContent(
    page,
    `<style id="regular">#target { color: rgb(255, 0, 0); }</style><div id="target"></div>`,
  );

  const result = (await page.evaluate(() => {
    const target = document.getElementById("target")!;
    const color = () => getComputedStyle(target).color;
    const green = new CSSStyleSheet();
    green.replaceSync("#target { color: rgb(0, 128, 0); }");
    const blue = new CSSStyleSheet();
    blue.replaceSync("#target { color: rgb(0, 0, 255); }");

    const before = document.styleSheets.length;
    document.adoptedStyleSheets = [green];
    const afterOne = document.styleSheets.length;
    const ownerIds = Array.from(document.styleSheets).map(
      (sheet) => sheet.ownerNode && (sheet.ownerNode as Element).id,
    );
    const adoptedLength = document.adoptedStyleSheets.length;
    const greenColor = color();

    document.adoptedStyleSheets = [green, blue];
    const blueColor = color();
    document.adoptedStyleSheets = [blue, green];
    const greenAgain = color();

    document.adoptedStyleSheets = [];
    const restored = color();
    return {
      before,
      afterOne,
      ownerIds,
      adoptedLength,
      greenColor,
      blueColor,
      greenAgain,
      restored,
    };
  })) as Record<string, unknown>;

  expect(result.before).toBe(1);
  expect(result.afterOne).toBe(1);
  expect(result.ownerIds).toEqual(["regular"]);
  expect(result.adoptedLength).toBe(1);
  expect(result.greenColor).toBe("rgb(0, 128, 0)");
  expect(result.blueColor).toBe("rgb(0, 0, 255)");
  expect(result.greenAgain).toBe("rgb(0, 128, 0)");
  expect(result.restored).toBe("rgb(255, 0, 0)");
}, 120_000);

test("adoptedStyleSheets in-place mutators return the observable array", async ({ page }) => {
  await setContent(page, `<div id="target">probe</div>`);

  const result = (await page.evaluate(() => {
    const green = new CSSStyleSheet();
    green.replaceSync("#target { color: rgb(0, 128, 0); }");
    document.adoptedStyleSheets = [green];
    const list = document.adoptedStyleSheets;
    const reverseSame = list.reverse() === document.adoptedStyleSheets;
    const sortSame = list.sort() === document.adoptedStyleSheets;
    const fillSame = list.fill(green) === document.adoptedStyleSheets;
    const color = getComputedStyle(document.getElementById("target")!).color;
    document.adoptedStyleSheets = [];
    return { reverseSame, sortSame, fillSame, color };
  })) as Record<string, unknown>;

  expect(result.reverseSame).toBe(true);
  expect(result.sortSame).toBe(true);
  expect(result.fillSame).toBe(true);
  expect(result.color).toBe("rgb(0, 128, 0)");
}, 120_000);

test("CSSStyleSheet init options honour media, disabled, and baseURL", async ({ page }) => {
  await page.goto("https://ks.invalid/__fixtures/link-onload-media.html", { waitUntil: "load" });

  const result = (await page.evaluate(() => {
    const sheet = new CSSStyleSheet({ disabled: true, media: "screen, print" });
    const options = {
      mediaLength: sheet.media.length,
      item0: sheet.media.item(0),
      item1: sheet.media.item(1),
      disabled: sheet.disabled,
      title: sheet.title,
      ownerNode: sheet.ownerNode,
    };
    sheet.disabled = false;
    const enabled = sheet.disabled;

    const source = new CSSStyleSheet({ media: "a, b" }).media;
    const copied = new CSSStyleSheet({ media: source });
    const copiedMedia = copied.media.mediaText;

    let invalidBaseUrl = "";
    try {
      new CSSStyleSheet({ baseURL: "https://test:test/" });
    } catch (error) {
      invalidBaseUrl = (error as Error).name;
    }

    const host = document.createElement("div");
    document.body.appendChild(host);
    const root = host.attachShadow({ mode: "open" });
    const target = document.createElement("div");
    root.appendChild(target);
    const fileName = "example.png";
    const baseURL = "custom/path/";
    const based = new CSSStyleSheet({ baseURL });
    root.adoptedStyleSheets = [based];
    based.replaceSync(`div { background-image: url("${fileName}"); }`);
    const relative = getComputedStyle(target).backgroundImage;
    const fullURL = new URL(baseURL + fileName, location.href).href;
    based.replaceSync(`div { background-image: url("${fullURL}"); }`);
    const absolute = getComputedStyle(target).backgroundImage;
    host.remove();

    return {
      options,
      enabled,
      copiedMedia,
      invalidBaseUrl,
      relative,
      absolute,
      resolvedEqual: relative === absolute,
    };
  })) as Record<string, unknown>;

  expect(result.options).toEqual({
    mediaLength: 2,
    item0: "screen",
    item1: "print",
    disabled: true,
    title: null,
    ownerNode: null,
  });
  expect(result.enabled).toBe(false);
  expect(result.copiedMedia).toBe("a, b");
  expect(result.invalidBaseUrl).toBe("NotAllowedError");
  expect(String(result.relative)).toContain("/__fixtures/custom/path/example.png");
  expect(result.resolvedEqual).toBe(true);
}, 120_000);

test("constructed sheet media gates its adopted rules until it matches", async ({ page }) => {
  await setContent(page, `<div id="target">probe</div>`);

  const result = (await page.evaluate(() => {
    const target = document.getElementById("target")!;
    const color = () => getComputedStyle(target).color;
    const before = color();
    const sheet = new CSSStyleSheet({ media: "print" });
    sheet.replaceSync("#target { color: rgb(0, 128, 0); }");
    document.adoptedStyleSheets = [sheet];
    const gated = color();
    const gatedMedia = sheet.media.mediaText;
    sheet.media.mediaText = "all";
    const applied = color();
    document.adoptedStyleSheets = [];
    return { before, gated, gatedMedia, applied, restored: color() };
  })) as Record<string, unknown>;

  expect(result.gatedMedia).toBe("print");
  expect(result.gated).toBe(result.before);
  expect(result.applied).toBe("rgb(0, 128, 0)");
  expect(result.restored).toBe(result.before);
}, 120_000);

test("link media attribute stays live in the sheet's MediaList", async ({ page }) => {
  await page.goto("https://ks.invalid/__fixtures/link-media.html", { waitUntil: "load" });

  const result = (await page.evaluate(() => {
    const link = document.querySelector("link[media='screen']") as HTMLLinkElement;
    const sheet = link.sheet!;
    const before = sheet.media.mediaText;
    link.setAttribute("media", "print");
    const after = sheet.media.mediaText;
    link.setAttribute("media", "");
    return { before, after, cleared: sheet.media.mediaText };
  })) as Record<string, string>;

  expect(result.before).toBe("screen");
  expect(result.after).toBe("print");
  expect(result.cleared).toBe("");
}, 120_000);

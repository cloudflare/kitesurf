// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Covers the HTTP Default-Style response header and <meta http-equiv="default-style"> pragma
// selecting the preferred stylesheet set (CSSOM 6.2.1 & HTML 4.2.5.3).

import type { Page } from "@cloudflare/puppeteer";
import { expect, test } from "./harness";
import { setContent } from "./set-content";

const RED = "rgb(255, 0, 0)";
const LIME = "rgb(0, 255, 0)";
const BLUE = "rgb(0, 0, 255)";

interface RequestPaused {
  requestId: string;
  request: { url: string };
}

interface FulfillSpec {
  headers: Array<{ name: string; value: string }>;
  html: string;
}

const cssHref = (color: string): string =>
  `data:text/css,${encodeURIComponent(`#t { color: ${color} }`)}`;

const readState = async (
  page: Page,
): Promise<{ color: string | null; sheets: Array<[string | null, boolean]> }> =>
  page.evaluate(() => {
    const target = document.getElementById("t");
    const sheets: Array<[string | null, boolean]> = [...document.styleSheets].map((sheet) => [
      sheet.title,
      sheet.disabled,
    ]);
    return {
      color: target ? getComputedStyle(target).color : null,
      sheets,
    };
  });

test("HTTP Default-Style header picks the preferred set and meta overrides it", async ({
  page,
  cdpSession: cdp,
}) => {
  const routes: Record<string, FulfillSpec> = {
    "/default-style/header": {
      headers: [
        { name: "content-type", value: "text/html; charset=utf-8" },
        { name: "default-style", value: "dark" },
      ],
      html: `<!doctype html>
        <link rel="stylesheet" title="light" href="${cssHref("red")}">
        <link rel="alternate stylesheet" title="dark" href="${cssHref("lime")}">
        <style>#t { font-weight: bold }</style>
        <p id="t">text</p>`,
    },
    "/default-style/meta-wins": {
      headers: [
        { name: "content-type", value: "text/html; charset=utf-8" },
        { name: "default-style", value: "dark" },
      ],
      html: `<!doctype html>
        <meta http-equiv="default-style" content="light">
        <style title="light">#t { color: red }</style>
        <style title="dark">#t { color: lime }</style>
        <p id="t">text</p>`,
    },
    "/default-style/empty-header": {
      headers: [
        { name: "content-type", value: "text/html; charset=utf-8" },
        { name: "default-style", value: "" },
      ],
      html: `<!doctype html>
        <style title="light">#t { color: red }</style>
        <style title="dark">#t { color: lime }</style>
        <p id="t">text</p>`,
    },
  };

  await cdp.send("Fetch.enable", { patterns: [{ urlPattern: "*/default-style/*" }] });
  cdp.on("Fetch.requestPaused", (event) => {
    const { requestId, request } = event as RequestPaused;
    const path = new URL(request.url).pathname;
    const spec = routes[path];
    if (!spec) {
      void cdp.send("Fetch.failRequest", { requestId, errorReason: "Failed" });
      return;
    }
    void cdp.send("Fetch.fulfillRequest", {
      requestId,
      responseCode: 200,
      responseHeaders: spec.headers,
      body: btoa(spec.html),
    });
  });

  await page.goto("https://ks.invalid/default-style/header", { waitUntil: "load" });
  await expect
    .poll(() => readState(page))
    .toEqual({
      color: LIME,
      sheets: [
        ["light", true],
        ["dark", false],
        [null, false],
      ],
    });

  await page.goto("https://ks.invalid/default-style/meta-wins", { waitUntil: "load" });
  expect(await readState(page)).toEqual({
    color: RED,
    sheets: [
      ["light", false],
      ["dark", true],
    ],
  });

  await page.goto("https://ks.invalid/default-style/empty-header", { waitUntil: "load" });
  expect(await readState(page)).toEqual({
    color: RED,
    sheets: [
      ["light", false],
      ["dark", true],
    ],
  });
}, 120_000);

test("meta default-style picks the last non-empty set and switches on insertion", async ({
  page,
}) => {
  await setContent(
    page,
    `<template><meta http-equiv="default-style" content="ignored"></template>
     <meta http-equiv="Default-Style" content="light">
     <meta http-equiv="default-style" content="Dark">
     <meta http-equiv="default-style" content="">
     <style title="light">#t { color: red }</style>
     <style title="dark">#t { color: blue }</style>
     <style title="Dark">#t { color: lime }</style>
     <style title="ignored">#t { color: yellow }</style>
     <p id="t">text</p>`,
  );

  expect(await readState(page)).toEqual({
    color: LIME,
    sheets: [
      ["light", true],
      ["dark", true],
      ["Dark", false],
      ["ignored", true],
    ],
  });

  await page.evaluate(() => {
    const meta = document.createElement("meta");
    meta.setAttribute("http-equiv", "default-style");
    meta.setAttribute("content", "dark");
    document.head.appendChild(meta);
  });

  expect(await readState(page)).toEqual({
    color: BLUE,
    sheets: [
      ["light", true],
      ["dark", false],
      ["Dark", true],
      ["ignored", true],
    ],
  });
});

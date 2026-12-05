// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import type { HTTPRequest, Page } from "@cloudflare/puppeteer";
import { expect, test } from "./harness";
import { setContent } from "./set-content";

const XHTML = `<!DOCTYPE html PUBLIC "-//W3C//DTD XHTML 1.0 Strict//EN" "http://www.w3.org/TR/xhtml1/DTD/xhtml1-strict.dtd">
<html xmlns="http://www.w3.org/1999/xhtml">
 <head>
  <title>CSS Reftest Reference</title>
  <style type="text/css"><![CDATA[
  div
  {
  background-color: green;
  height: 100px;
  width: 100px;
  }
  ]]></style>
 </head>
 <body>
  <p>Test passes if there is a filled green square and <strong>no red</strong>.</p>
  <div></div>
 </body>
</html>`;

test("DOCTYPE-first XHTML keeps the XML parser and its CDATA stylesheet", async ({ page }) => {
  await setContent(page, XHTML);
  const r = await page.evaluate(() => {
    const div = document.querySelector("div")!;
    const rect = div.getBoundingClientRect();
    const cs = getComputedStyle(div);
    return {
      width: rect.width,
      height: rect.height,
      background: cs.backgroundColor,
      styleText: document.querySelector("style")!.textContent ?? "",
      firstChildIsDoctype: document.firstChild === document.doctype,
      childTypes: [...document.childNodes].map((n) => n.nodeType),
    };
  });

  expect(r.width).toBe(100);
  expect(r.height).toBe(100);
  expect(r.background).toBe("rgb(0, 128, 0)");
  expect(r.styleText).not.toContain("CDATA");
  expect(r.firstChildIsDoctype).toBe(true);
  expect(r.childTypes).toEqual([10, 1]);
});

const MINIFIED_HTML =
  `<!DOCTYPE html><html><head><link rel="preconnect" href="https://a.example/">` +
  `<link rel="preconnect" href="https://b.example/"><title>Maps-like</title>` +
  `<script>window.__isXml = document.contentType === "application/xhtml+xml";</script>` +
  `</head><body><p>body text</p></body></html>`;

test("an HTML doctype stays HTML when its line mentions xhtml later on", async ({ page }) => {
  await setContent(page, MINIFIED_HTML);
  const r = await page.evaluate(() => ({
    titleParent: document.querySelector("title")!.parentNode!.nodeName,
    head: [...document.head.children].map((e) => e.nodeName),
    linkChildren: document.querySelector("link")!.childNodes.length,
    ranScript: (window as typeof window & { __isXml?: boolean }).__isXml,
    bodyText: document.body.innerText.trim(),
  }));
  expect(r).toEqual({
    titleParent: "HEAD",
    head: ["LINK", "LINK", "TITLE", "SCRIPT"],
    linkChildren: 0,
    ranScript: false,
    bodyText: "body text",
  });
});

const COMMENTED_XHTML =
  `<!DOCTYPE html><!-- <svg> --><html xmlns="http://www.w3.org/1999/xhtml"><head><title>t</title>` +
  `<style><![CDATA[ div { width: 100px; height: 10px; } ]]></style></head><body><div></div></body></html>`;

test("a tag inside a prolog comment does not end the XHTML sniff", async ({ page }) => {
  await setContent(page, COMMENTED_XHTML);
  const r = await page.evaluate(() => ({
    styleText: document.querySelector("style")?.textContent ?? "",
    width: document.querySelector("div")?.getBoundingClientRect().width,
  }));
  expect(r.styleText).not.toContain("CDATA");
  expect(r.width).toBe(100);
});

const SELF_CLOSED_SCRIPT_HEAD =
  `<head><script type="application/json" id="first" />` +
  `<script type="application/json" id="second">{"ok":true}</script></head><body></body>`;
const FALSE_XHTML_MARKERS = [
  `<!DOCTYPE html><!-- XHTML --><html>${SELF_CLOSED_SCRIPT_HEAD}</html>`,
  `<!DOCTYPE html><htmlish xmlns="http://www.w3.org/1999/xhtml">${SELF_CLOSED_SCRIPT_HEAD}</htmlish>`,
  `<htmlish xmlns="http://www.w3.org/1999/xhtml">${SELF_CLOSED_SCRIPT_HEAD}</htmlish>`,
];

test("XHTML sniff ignores comments and tag-name prefixes", async ({ page }) => {
  for (const html of FALSE_XHTML_MARKERS) {
    await setContent(page, html);
    const result = await page.evaluate(() => ({
      root: document.documentElement.localName,
      scripts: document.querySelectorAll("script").length,
    }));
    expect(result).toEqual({ root: "html", scripts: 1 });
  }
});

test("getOuterHTML restores a source doctype that follows comments", async ({
  page,
  cdpSession,
}) => {
  await setContent(page, `<!-- a -->\n<!----><!doctype html><p>x</p>`);
  const { outerHTML } = await cdpSession.send("DOM.getOuterHTML", {
    nodeId: 0,
    includeDoctype: true,
  });
  expect(outerHTML).toMatch(/^<!-- a -->\n?<!----><!DOCTYPE html><html>/);
  expect(await page.evaluate(() => document.compatMode)).toBe("CSS1Compat");
});

const DOCTYPE_XHTML_WITH_CDATA = `<!DOCTYPE html>
<html xmlns="http://www.w3.org/1999/xhtml">
 <head>
  <title>doctype xhtml cdata</title>
  <style type="text/css"><![CDATA[
  #styled { width: 100px; height: 100px; background-color: rgb(0, 128, 0); }
  ]]></style>
  <script type="text/javascript"><![CDATA[
  window.__xhtmlScriptRan = true;
  ]]></script>
 </head>
 <body><div id="styled"></div></body>
</html>`;

async function loadIntercepted(
  page: Page,
  path: string,
  contentType: string,
  body: string,
): Promise<void> {
  await page.setRequestInterception(true);
  page.on("request", (req: HTTPRequest) => {
    if (!req.url().endsWith(path)) return void req.continue();
    void req.respond({ status: 200, contentType, body });
  });
  await page.goto(`https://ks.invalid${path}`, { waitUntil: "load", timeout: 30_000 });
}

test("an application/xhtml+xml HTML doctype document still gets the XML prolog", async ({
  page,
}) => {
  const pageErrors: string[] = [];
  page.on("pageerror", (error) => pageErrors.push(error.message));
  await loadIntercepted(
    page,
    "/xhtml-doctype-cdata.xhtml",
    "application/xhtml+xml; charset=utf-8",
    DOCTYPE_XHTML_WITH_CDATA,
  );
  const r = await page.evaluate(() => {
    const div = document.querySelector("#styled")!;
    const rect = div.getBoundingClientRect();
    return {
      contentType: document.contentType,
      width: rect.width,
      height: rect.height,
      background: getComputedStyle(div).backgroundColor,
      styleText: document.querySelector("style")!.textContent ?? "",
      scriptRan: (window as typeof window & { __xhtmlScriptRan?: boolean }).__xhtmlScriptRan,
    };
  });
  expect(r.contentType).toBe("application/xhtml+xml");
  expect(r.width).toBe(100);
  expect(r.height).toBe(100);
  expect(r.background).toBe("rgb(0, 128, 0)");
  expect(r.styleText).not.toContain("CDATA");
  expect(r.scriptRan).toBe(true);
  expect(pageErrors.filter((message) => message.includes("SyntaxError"))).toEqual([]);
});

test("the same HTML doctype document served as text/html stays HTML", async ({ page }) => {
  await loadIntercepted(page, "/html-doctype-cdata.html", "text/html", DOCTYPE_XHTML_WITH_CDATA);
  const r = await page.evaluate(() => ({
    contentType: document.contentType,
    scriptRan: (window as typeof window & { __xhtmlScriptRan?: boolean }).__xhtmlScriptRan,
  }));
  expect(r.contentType).toBe("text/html");
  expect(r.scriptRan).toBeUndefined();
});

const PUBLIC_DOCTYPE_XHTML = `<!DOCTYPE html PUBLIC "STAFF" "staffNS.dtd">
<html xmlns="http://www.w3.org/1999/xhtml">
 <head><title>public doctype</title></head>
 <body><p>kept</p></body>
</html>`;

test("an XHTML PUBLIC doctype keeps the doctype as document.firstChild", async ({ page }) => {
  await loadIntercepted(
    page,
    "/xhtml-public-doctype.xhtml",
    "application/xhtml+xml",
    PUBLIC_DOCTYPE_XHTML,
  );
  const r = await page.evaluate(() => {
    const first = document.firstChild;
    return {
      isDoctype: first instanceof DocumentType,
      publicId: first instanceof DocumentType ? first.publicId : null,
      systemId: first instanceof DocumentType ? first.systemId : null,
      bodyText: document.body.textContent?.trim() ?? "",
    };
  });
  expect(r).toEqual({
    isDoctype: true,
    publicId: "STAFF",
    systemId: "staffNS.dtd",
    bodyText: "kept",
  });
});

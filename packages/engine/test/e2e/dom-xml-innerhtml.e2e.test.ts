// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// An XML document parses and serializes innerHTML/outerHTML as an XML
// fragment, keeps createElement's case, and throws on malformed markup instead
// of letting the HTML parser repair it.
// https://w3c.github.io/DOM-Parsing/#xml-fragment-parsing-algorithm
import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("an XML document serializes innerHTML as XML", async ({ page }) => {
  await setContent(page, "<!doctype html><title>t</title>");
  expect(
    await page.evaluate(() => {
      const doc = document.implementation.createDocument(null, "root", null);
      const root = doc.documentElement;
      root.innerHTML = "<b/>";
      return root.innerHTML;
    }),
  ).toBe('<b xmlns="http://www.w3.org/1999/xhtml"></b>');
}, 60_000);

test("an XML document rejects malformed innerHTML", async ({ page }) => {
  await setContent(page, "<!doctype html><title>t</title>");
  expect(
    await page.evaluate(() => {
      const doc = document.implementation.createDocument(null, "root", null);
      const root = doc.documentElement;
      try {
        root.innerHTML = "<b>";
        return "no throw";
      } catch (error) {
        return (error as DOMException).name;
      }
    }),
  ).toBe("SyntaxError");
}, 60_000);

test("a prefixed element round-trips through XML innerHTML and outerHTML", async ({ page }) => {
  await setContent(page, "<!doctype html><title>t</title>");
  expect(
    await page.evaluate(() => {
      const doc = document.implementation.createDocument(null, "root", null);
      const root = doc.documentElement;
      root.innerHTML = "<svg:rect x='1'/>";
      const rect = root.firstElementChild as Element;
      return {
        inner: root.innerHTML,
        outer: root.outerHTML,
        prefix: rect.prefix,
        localName: rect.localName,
      };
    }),
  ).toEqual({
    inner: '<svg:rect x="1"/>',
    outer: '<root><svg:rect x="1"/></root>',
    prefix: "svg",
    localName: "rect",
  });
}, 60_000);

test("outerHTML resolves a replacement's namespace from its parent", async ({ page }) => {
  await setContent(page, "<!doctype html><title>t</title>");
  expect(
    await page.evaluate(() => {
      const SVG = "http://www.w3.org/2000/svg";
      const doc = document.implementation.createDocument(null, "root", null);
      const root = doc.documentElement;
      root.setAttribute("xmlns:svg", SVG);
      // A node created in the XML document carries that owner, so outerHTML
      // takes the XML path.
      const host = doc.createElement("host");
      root.appendChild(host);
      host.outerHTML = "<svg:rect x='2'/>";
      const replacement = root.lastElementChild as Element;
      return {
        namespace: replacement.namespaceURI,
        prefix: replacement.prefix,
        localName: replacement.localName,
        x: replacement.getAttribute("x"),
      };
    }),
  ).toEqual({
    namespace: "http://www.w3.org/2000/svg",
    prefix: "svg",
    localName: "rect",
    x: "2",
  });
}, 60_000);

test("a CDATA section stays inert text in an XML fragment", async ({ page }) => {
  await setContent(page, "<!doctype html><title>t</title>");
  expect(
    await page.evaluate(() => {
      const doc = document.implementation.createDocument(null, "root", null);
      const root = doc.documentElement;
      root.innerHTML = "<![CDATA[a>b<b>c</b>]]>";
      const first = root.firstChild;
      return {
        childCount: root.childNodes.length,
        nodeType: first?.nodeType,
        text: first?.textContent,
        html: root.innerHTML,
      };
    }),
  ).toEqual({
    childCount: 1,
    nodeType: 3,
    text: "a>b<b>c</b>",
    html: "a&gt;b&lt;b&gt;c&lt;/b&gt;",
  });
}, 60_000);

test("createCDATASection throws NotSupportedError for HTML documents", async ({ page }) => {
  await setContent(page, "<!doctype html><title>t</title>");
  expect(
    await page.evaluate(() => {
      const html = document.implementation.createHTMLDocument("t");
      const xml = document.implementation.createDocument(null, "root", null);
      const read = (doc: Document) => {
        try {
          doc.createCDATASection("x");
          return "no throw";
        } catch (error) {
          return (error as DOMException).name;
        }
      };
      return { html: read(html), xml: xml.createCDATASection("x").nodeType };
    }),
  ).toEqual({ html: "NotSupportedError", xml: 4 });
}, 60_000);

test("createElement keeps case in an XML document but not in HTML", async ({ page }) => {
  await setContent(page, "<!doctype html><title>t</title>");
  expect(
    await page.evaluate(() => {
      const xml = document.implementation.createDocument(null, "root", null);
      return {
        xml: xml.createElement("I").localName,
        html: document.createElement("I").localName,
      };
    }),
  ).toEqual({ xml: "I", html: "i" });
}, 60_000);

test("a created Attr reports the document it was created in", async ({ page }) => {
  await setContent(page, "<!doctype html><title>t</title>");
  expect(
    await page.evaluate(() => {
      const xml = document.implementation.createDocument(null, "root", null);
      return {
        live: document.createAttribute("x").ownerDocument === document,
        xml: xml.createAttribute("X").ownerDocument === xml,
      };
    }),
  ).toEqual({ live: true, xml: true });
}, 60_000);

test("the SVG animation timing API exists and stays at zero", async ({ page }) => {
  await setContent(page, "<!doctype html><title>t</title>");
  expect(
    await page.evaluate(() => {
      const svg = document.createElementNS("http://www.w3.org/2000/svg", "svg");
      let notSvg = "no throw";
      const div = document.createElement("div");
      const getCurrentTime: unknown = Reflect.get(SVGSVGElement.prototype, "getCurrentTime");
      try {
        if (typeof getCurrentTime === "function") getCurrentTime.call(div);
      } catch (error) {
        notSvg = (error as TypeError).name;
      }
      return {
        time: svg.getCurrentTime(),
        paused: svg.animationsPaused(),
        notSvg,
      };
    }),
  ).toEqual({ time: 0, paused: false, notSvg: "TypeError" });
}, 60_000);

test("table tHead, tFoot and caption reflect their one child", async ({ page }) => {
  await setContent(page, "<!doctype html><title>t</title>");
  expect(
    await page.evaluate(() => {
      const table = document.createElement("table");
      const head = document.createElement("thead");
      table.tHead = head;
      const foot = document.createElement("tfoot");
      table.tFoot = foot;
      const caption = document.createElement("caption");
      table.caption = caption;
      return {
        head: table.tHead === head,
        foot: table.tFoot === foot,
        caption: table.caption === caption,
        order: Array.from(table.children).map((el) => el.localName),
      };
    }),
  ).toEqual({
    head: true,
    foot: true,
    caption: true,
    order: ["caption", "thead", "tfoot"],
  });
}, 60_000);

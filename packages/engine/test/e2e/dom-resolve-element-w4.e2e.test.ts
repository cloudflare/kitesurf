// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Only HTML and SVG elements get an interface wrapper. MathML and every other
// namespace, including an XML document's createElement, resolve to plain Element.
// https://dom.spec.whatwg.org/#concept-element-interface
import { expect, test } from "./harness";
import { setContent } from "./set-content";

const HTML_NS = "http://www.w3.org/1999/xhtml";
const SVG_NS = "http://www.w3.org/2000/svg";

test("non-HTML namespaces resolve to plain Element", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><title>t</title><script>
      const xml = new Document();
      const created = xml.createElement("a");
      const nullNs = xml.createElementNS(null, "a");
      const foreign = xml.createElementNS("http://example.com/", "div");
      const mathml = xml.createElementNS("http://www.w3.org/1998/Math/MathML", "a");
      const liveNullNs = document.createElementNS(null, "a");
      const liveForeign = document.createElementNS("http://example.com/", "div");
      window.__res = JSON.stringify({
        created: created.constructor === Element,
        createdNotHtml: !(created instanceof HTMLElement),
        createdNotAnchor: !(created instanceof HTMLAnchorElement),
        nullNs: nullNs.constructor === Element,
        foreign: foreign.constructor === Element,
        mathml: mathml.constructor === Element,
        liveNullNs: liveNullNs.constructor === Element,
        liveForeign: liveForeign.constructor === Element,
      });
    </script>`,
  );

  const raw = await page.evaluate("window.__res");

  expect(JSON.parse(String(raw))).toEqual({
    created: true,
    createdNotHtml: true,
    createdNotAnchor: true,
    nullNs: true,
    foreign: true,
    mathml: true,
    liveNullNs: true,
    liveForeign: true,
  });
}, 120_000);

test("HTML and SVG namespaces keep their interface wrapper", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><title>t</title><script>
      const xml = new Document();
      const anchor = document.createElement("a");
      const xmlAnchor = xml.createElementNS(${JSON.stringify(HTML_NS)}, "a");
      const svg = document.createElementNS(${JSON.stringify(SVG_NS)}, "svg");
      window.__res = JSON.stringify({
        htmlAnchor: anchor.constructor === HTMLAnchorElement,
        xmlHtmlNsAnchor: xmlAnchor.constructor === HTMLAnchorElement,
        svgElement: svg instanceof Element,
        svgHtmlWrapper: svg instanceof HTMLElement,
        svgNamespace: svg.namespaceURI,
        svgLocalName: svg.localName,
      });
    </script>`,
  );

  const raw = await page.evaluate("window.__res");

  expect(JSON.parse(String(raw))).toEqual({
    htmlAnchor: true,
    xmlHtmlNsAnchor: true,
    svgElement: true,
    svgHtmlWrapper: true,
    svgNamespace: SVG_NS,
    svgLocalName: "svg",
  });
}, 120_000);

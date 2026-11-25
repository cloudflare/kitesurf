// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// The HTML interface table maps lowercase local names only, so an uppercase name in the HTML
// namespace is HTMLUnknownElement.
// https://dom.spec.whatwg.org/#concept-element-interface
import { expect, test } from "./harness";
import { setContent } from "./set-content";

const HTML_NS = "http://www.w3.org/1999/xhtml";
const SVG_NS = "http://www.w3.org/2000/svg";

test("an uppercase local name in the HTML namespace is HTMLUnknownElement", async ({ page }) => {
  await setContent(page, `<!doctype html><title>t</title>`);
  const raw = await page.evaluate(`JSON.stringify((() => {
    const html = ${JSON.stringify(HTML_NS)};
    const upperSpan = document.createElementNS(html, "SPAN");
    const upperDiv = document.createElementNS(html, "DIV");
    const upperCustom = document.createElementNS(html, "x-Foo");
    const prefixed = document.createElementNS(html, "h:SPAN");
    return {
      spanUnknown: upperSpan instanceof HTMLUnknownElement,
      spanNotSpan: !(upperSpan instanceof HTMLSpanElement),
      spanLocalName: upperSpan.localName,
      spanTagName: upperSpan.tagName,
      divUnknown: upperDiv instanceof HTMLUnknownElement,
      divLocalName: upperDiv.localName,
      upperCustomUnknown: upperCustom instanceof HTMLUnknownElement,
      prefixedUnknown: prefixed instanceof HTMLUnknownElement,
      // createElementNS keeps the local part as given and drops the prefix from localName.
      prefixedLocalName: prefixed.localName,
      prefixedTagName: prefixed.tagName,
    };
  })())`);
  expect(JSON.parse(String(raw))).toEqual({
    spanUnknown: true,
    spanNotSpan: true,
    spanLocalName: "SPAN",
    spanTagName: "SPAN",
    divUnknown: true,
    divLocalName: "DIV",
    upperCustomUnknown: true,
    prefixedUnknown: true,
    prefixedLocalName: "SPAN",
    prefixedTagName: "H:SPAN",
  });
}, 120_000);

test("lowercase and non-HTML element interfaces are unchanged", async ({ page }) => {
  await setContent(page, `<!doctype html><title>t</title><span id="parsed">x</span>`);
  const raw = await page.evaluate(`JSON.stringify((() => {
    const html = ${JSON.stringify(HTML_NS)};
    const svg = ${JSON.stringify(SVG_NS)};
    const lowerNs = document.createElementNS(html, "span");
    const createdLower = document.createElement("span");
    const createdUpper = document.createElement("SPAN");
    const custom = document.createElement("my-widget");
    // A lowercase name with a hyphen is a valid custom element name, not an unknown one.
    const hyphenName = document.createElement("bogus-tag-name");
    const unknown = document.createElement("bogus_tag");
    const gradient = document.createElementNS(svg, "linearGradient");
    return {
      lowerNsSpan: lowerNs instanceof HTMLSpanElement,
      createdLowerSpan: createdLower instanceof HTMLSpanElement,
      createdUpperSpan: createdUpper instanceof HTMLSpanElement,
      customHtml: custom instanceof HTMLElement,
      customNotUnknown: !(custom instanceof HTMLUnknownElement),
      hyphenNameHtml: hyphenName instanceof HTMLElement,
      unknownUnknown: unknown instanceof HTMLUnknownElement,
      svgElement: gradient instanceof Element,
      svgNotUnknown: !(gradient instanceof HTMLUnknownElement),
      svgLocalName: gradient.localName,
      svgNamespace: gradient.namespaceURI,
      parsedSpan: document.getElementById("parsed") instanceof HTMLSpanElement,
    };
  })())`);
  expect(JSON.parse(String(raw))).toEqual({
    lowerNsSpan: true,
    createdLowerSpan: true,
    createdUpperSpan: true,
    customHtml: true,
    customNotUnknown: true,
    hyphenNameHtml: true,
    unknownUnknown: true,
    svgElement: true,
    svgNotUnknown: true,
    svgLocalName: "linearGradient",
    svgNamespace: SVG_NS,
    parsedSpan: true,
  });
}, 120_000);

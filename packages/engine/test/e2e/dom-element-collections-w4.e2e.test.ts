// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Element name casing in XML documents, getElementsByTagName's captured
// document HTML-ness, and Attr.ownerDocument across documents.

import { expect, test } from "./harness";
import { setContent } from "./set-content";

const PAGE = "<!doctype html><html><body></body></html>";

test("tagName keeps its case in an XHTML document and uppercases in HTML", async ({ page }) => {
  await setContent(page, PAGE);
  const r = await page.evaluate(() => {
    const HTML_NS = "http://www.w3.org/1999/xhtml";
    const xhtml = document.implementation.createDocument(HTML_NS, "html");
    // A parser-created element has no elemNs entry; moving it into an XML
    // document must stop the HTML uppercasing too.
    const parserBody = document.body;
    if (!parserBody) throw new Error("missing body");
    const parserBodyInHtml = parserBody.tagName;
    const xmlDoc = document.implementation.createDocument(null, "root");
    xmlDoc.documentElement.appendChild(parserBody);
    const parserBodyInXml = parserBody.tagName;
    return {
      xhtmlContentType: xhtml.contentType,
      liveContentType: document.contentType,
      // An XHTML document (application/xhtml+xml) is XML: case is preserved.
      createdLower: xhtml.createElementNS(HTML_NS, "i").tagName,
      createdUpper: xhtml.createElementNS(HTML_NS, "I").tagName,
      createdPrefix: xhtml.createElementNS(HTML_NS, "x:b").tagName,
      createdLowerNodeName: xhtml.createElementNS(HTML_NS, "i").nodeName,
      factoryLower: xhtml.createElement("i").tagName,
      parserBodyInHtml,
      parserBodyInXml,
      // Negative control: the live HTML document still uppercases.
      liveLower: document.createElementNS(HTML_NS, "i").tagName,
      livePrefix: document.createElementNS(HTML_NS, "x:b").tagName,
      liveSvg: document.createElementNS("http://www.w3.org/2000/svg", "svg").tagName,
    };
  });

  expect(r).toEqual({
    xhtmlContentType: "application/xhtml+xml",
    liveContentType: "text/html",
    createdLower: "i",
    createdUpper: "I",
    createdPrefix: "x:b",
    createdLowerNodeName: "i",
    factoryLower: "i",
    parserBodyInHtml: "BODY",
    parserBodyInXml: "body",
    liveLower: "I",
    livePrefix: "X:B",
    liveSvg: "svg",
  });
});

test("getElementsByTagName keeps the document HTML-ness it was created with", async ({ page }) => {
  await setContent(page, PAGE);
  const r = await page.evaluate(() => {
    const HTML_NS = "http://www.w3.org/1999/xhtml";
    const parent = document.createElement("div");
    const child1 = document.createElementNS(HTML_NS, "a");
    const child2 = document.createElementNS(HTML_NS, "A");
    const child3 = document.createElementNS("", "a");
    const child4 = document.createElementNS("", "A");
    for (const child of [child1, child2, child3, child4]) parent.appendChild(child);

    const names = (list: ArrayLike<Element>) => Array.from(list, (el) => el.textContent);
    child1.textContent = "xhtml:a";
    child2.textContent = "xhtml:A";
    child3.textContent = "a";
    child4.textContent = "A";

    const list = parent.getElementsByTagName("A");
    const inHtmlDoc = names(list);
    // A null namespace is not HTML: only the lower-case "a" matches here.
    const lowercaseInHtmlDoc = names(parent.getElementsByTagName("a"));

    // Move the whole subtree into an XML document. The held list keeps its
    // original rules; a new list uses the XML document's.
    const xmlDoc = document.implementation.createDocument(null, "root");
    xmlDoc.documentElement.appendChild(parent);
    const heldAfterMove = names(list);
    const newAfterMove = names(parent.getElementsByTagName("A"));

    // Reinsert to invalidate any caches; the held list must not change.
    for (const child of [child1, child2, child3, child4]) parent.appendChild(child);
    const heldAfterReinsert = names(list);
    const newAfterReinsert = names(parent.getElementsByTagName("A"));

    return {
      inHtmlDoc,
      lowercaseInHtmlDoc,
      movedContentType: parent.ownerDocument?.contentType ?? null,
      heldAfterMove,
      newAfterMove,
      heldAfterReinsert,
      newAfterReinsert,
    };
  });

  expect(r).toEqual({
    inHtmlDoc: ["xhtml:a", "A"],
    lowercaseInHtmlDoc: ["xhtml:a", "a"],
    movedContentType: "application/xml",
    heldAfterMove: ["xhtml:a", "A"],
    newAfterMove: ["xhtml:A", "A"],
    heldAfterReinsert: ["xhtml:a", "A"],
    newAfterReinsert: ["xhtml:A", "A"],
  });
});

test("Attr.ownerDocument follows its element across documents", async ({ page }) => {
  await setContent(page, PAGE);
  const r = await page.evaluate(() => {
    const element = document.createElement("div");
    element.setAttribute("x", "first");
    const attribute = element.getAttributeNode("x");
    if (!attribute) throw new Error("missing attribute");
    const attachedOwnerIsPage = attribute.ownerDocument === document;

    const otherDocument = new Document();
    const otherElement = otherDocument.createElement("other");
    let inUseName: string | null = null;
    try {
      otherElement.attributes.setNamedItem(attribute);
    } catch (e) {
      inUseName = (e as DOMException).name;
    }

    element.removeAttribute("x");
    const detachedOwnerIsPage = attribute.ownerDocument === document;
    otherElement.attributes.setNamedItem(attribute);
    const movedOwnerIsOther = attribute.ownerDocument === otherDocument;
    const movedValue = otherElement.getAttribute("x");
    // Detaching keeps the document the attr last belonged to.
    otherElement.removeAttributeNode(attribute);
    const detachedOwnerStaysOther = attribute.ownerDocument === otherDocument;

    const replacedElement = document.createElement("div");
    replacedElement.setAttribute("x", "first");
    const replacedAttribute = replacedElement.getAttributeNode("x");
    if (!replacedAttribute) throw new Error("missing replaced attribute");
    replacedElement.removeAttribute("x");
    const replacedDocument = new Document();
    const replacedTarget = replacedDocument.createElement("other");
    replacedTarget.setAttribute("x", "second");
    replacedTarget.attributes.setNamedItem(replacedAttribute);

    // Negative control: an attr that never had an element reports the page.
    const freshOwnerIsPage = document.createAttribute("z").ownerDocument === document;

    return {
      inUseName,
      attachedOwnerIsPage,
      detachedOwnerIsPage,
      movedOwnerIsOther,
      movedValue,
      detachedOwnerStaysOther,
      replacedOwnerIsOther: replacedAttribute.ownerDocument === replacedDocument,
      replacedValue: replacedTarget.getAttribute("x"),
      freshOwnerIsPage,
    };
  });

  expect(r).toEqual({
    inUseName: "InUseAttributeError",
    attachedOwnerIsPage: true,
    detachedOwnerIsPage: true,
    movedOwnerIsOther: true,
    movedValue: "first",
    detachedOwnerStaysOther: true,
    replacedOwnerIsOther: true,
    replacedValue: "first",
    freshOwnerIsPage: true,
  });
});

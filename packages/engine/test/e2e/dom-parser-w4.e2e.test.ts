// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// DOMParser documents: createElementNS names, the XML document element,
// normalize() over non-Text siblings and cloneNode() of a doctype document.
// https://dom.spec.whatwg.org/#dom-document-createelementns
// https://dom.spec.whatwg.org/#concept-node-clone

import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("parsed documents createElementNS keeps the prefix in tagName and nodeName", async ({
  page,
}) => {
  await setContent(page, "<!doctype html><html><body></body></html>");

  const result = await page.evaluate(() => {
    const errorName = (fn: () => unknown): string | null => {
      try {
        fn();
        return null;
      } catch (error) {
        return (error as Error).name;
      }
    };
    const shape = (el: Element) => [
      el.tagName,
      el.nodeName,
      el.localName,
      el.prefix,
      el.namespaceURI,
    ];
    const createNS = (doc: Document, namespace: unknown, qualifiedName: unknown): Element =>
      Reflect.apply(doc.createElementNS, doc, [namespace, qualifiedName]) as Element;
    const HTML_NS = "http://www.w3.org/1999/xhtml";
    const xml = new DOMParser().parseFromString("<root/>", "text/xml");
    const html = new DOMParser().parseFromString("<p></p>", "text/html");

    return {
      xmlPrefixed: shape(xml.createElementNS("http://example.com/", "f:oo")),
      xmlDoubleColon: shape(xml.createElementNS("http://example.com/", "f::oo")),
      xmlNullName: shape(createNS(xml, null, null)),
      xmlUndefinedName: shape(createNS(xml, undefined, undefined)),
      xmlHtmlNamespace: shape(xml.createElementNS(HTML_NS, "html:span")),
      htmlHtmlNamespace: shape(html.createElementNS(HTML_NS, "html:span")),
      htmlOtherNamespace: shape(html.createElementNS("test", "f:oo")),
      // Negative controls: the HTML document's own factories are unchanged.
      htmlCreateElement: html.createElement("div").tagName,
      xmlCreateElement: xml.createElement("div").tagName,
      prefixedNullNamespace: errorName(() => xml.createElementNS(null, "f:o:o")),
      emptyName: errorName(() => xml.createElementNS("", "")),
      xmlnsNamespace: errorName(() => createNS(xml, "http://www.w3.org/2000/xmlns/", null)),
    };
  });

  expect(result).toEqual({
    xmlPrefixed: ["f:oo", "f:oo", "oo", "f", "http://example.com/"],
    xmlDoubleColon: ["f::oo", "f::oo", ":oo", "f", "http://example.com/"],
    xmlNullName: ["null", "null", "null", null, null],
    xmlUndefinedName: ["undefined", "undefined", "undefined", null, null],
    xmlHtmlNamespace: ["html:span", "html:span", "span", "html", "http://www.w3.org/1999/xhtml"],
    htmlHtmlNamespace: ["HTML:SPAN", "HTML:SPAN", "span", "html", "http://www.w3.org/1999/xhtml"],
    htmlOtherNamespace: ["f:oo", "f:oo", "oo", "f", "test"],
    htmlCreateElement: "DIV",
    xmlCreateElement: "div",
    prefixedNullNamespace: "NamespaceError",
    emptyName: "InvalidCharacterError",
    xmlnsNamespace: "NamespaceError",
  });
});

test("an XML parsed document's documentElement is the source root", async ({ page }) => {
  await setContent(page, "<!doctype html><html><body></body></html>");

  const result = await page.evaluate(() => {
    const rootOf = (source: string, type: DOMParserSupportedType = "text/xml") => {
      const doc = new DOMParser().parseFromString(source, type);
      const root = doc.documentElement;
      return root ? [root.tagName, root.localName, root.namespaceURI] : null;
    };
    const xmlel = new DOMParser().parseFromString(
      '<div xmlns="http://www.w3.org/1999/xhtml">Test</div>',
      "text/xml",
    ).documentElement!;
    const htmlel = document.importNode(xmlel, true);

    return {
      bareElement: rootOf("<div/>"),
      nestedRoot: rootOf("<root><item/></root>"),
      xhtmlRoot: rootOf('<div xmlns="http://www.w3.org/1999/xhtml">Test</div>'),
      titleRoot: rootOf("<title>x</title>"),
      declarationRoot: rootOf('<?xml version="1.0"?><root/>'),
      // Negative controls: an <html> source root and an HTML document keep it.
      htmlSourceRoot: rootOf("<html><body>x</body></html>"),
      htmlDocumentRoot: rootOf("<p>hi</p>", "text/html"),
      imported: [htmlel.tagName, htmlel.localName, htmlel.textContent],
    };
  });

  expect(result).toEqual({
    bareElement: ["div", "div", null],
    nestedRoot: ["root", "root", null],
    xhtmlRoot: ["div", "div", "http://www.w3.org/1999/xhtml"],
    titleRoot: ["title", "title", null],
    declarationRoot: ["root", "root", null],
    htmlSourceRoot: ["html", "html", null],
    htmlDocumentRoot: ["HTML", "html", "http://www.w3.org/1999/xhtml"],
    imported: ["DIV", "div", "Test"],
  });
});

test("normalize() on a parsed XML root keeps non-Text siblings and their identity", async ({
  page,
}) => {
  await setContent(page, "<!doctype html><html><body></body></html>");

  const result = await page.evaluate(() => {
    // https://www.w3.org/Bugs/Public/show_bug.cgi?id=19837
    const doc = new DOMParser().parseFromString("<div/>", "text/xml");
    const div = doc.documentElement!;
    const t1 = div.appendChild(doc.createTextNode("a"));
    const t2 = div.appendChild(doc.createProcessingInstruction("pi", ""));
    const t3 = div.appendChild(doc.createTextNode("b"));
    const t4 = div.appendChild(doc.createCDATASection(""));
    const t5 = div.appendChild(doc.createTextNode("c"));
    const t6 = div.appendChild(doc.createComment(""));
    const t7 = div.appendChild(doc.createTextNode("d"));
    const t8 = div.appendChild(doc.createElement("el"));
    const t9 = div.appendChild(doc.createTextNode("e"));
    const expected = [t1, t2, t3, t4, t5, t6, t7, t8, t9];

    const before = Array.from(div.childNodes);
    div.normalize();
    const after = Array.from(div.childNodes);

    // Negative control: exclusive Text nodes still merge.
    const merged = doc.createElement("div");
    merged.appendChild(doc.createTextNode("x"));
    merged.appendChild(doc.createTextNode("y"));
    merged.normalize();

    return {
      root: div.nodeName,
      beforeSame:
        before.length === expected.length && before.every((node, i) => node === expected[i]),
      beforeTypes: before.map((node) => node.nodeType),
      afterSame: after.length === expected.length && after.every((node, i) => node === expected[i]),
      afterTypes: after.map((node) => node.nodeType),
      mergedCount: merged.childNodes.length,
      mergedText: merged.firstChild?.textContent ?? null,
    };
  });

  expect(result).toEqual({
    root: "div",
    beforeSame: true,
    beforeTypes: [3, 7, 3, 4, 3, 8, 3, 1, 3],
    afterSame: true,
    afterTypes: [3, 7, 3, 4, 3, 8, 3, 1, 3],
    mergedCount: 1,
    mergedText: "xy",
  });
});

test("cloneNode() of a parsed document carries its doctype as a child", async ({ page }) => {
  await setContent(page, "<!doctype html><html><body></body></html>");

  const result = await page.evaluate(() => {
    const doctypeShape = (doc: Document) => {
      const node = doc.childNodes[0] as DocumentType;
      return [node.nodeType, node.name, node.publicId, node.systemId];
    };
    const doc = new DOMParser().parseFromString("<!DOCTYPE html><html></html>", "text/html");
    const clone = doc.cloneNode(true) as Document;
    const shallow = doc.cloneNode(false) as Document;

    const legacy = new DOMParser().parseFromString(
      '<!DOCTYPE html PUBLIC "publicId" "systemId"><html></html>',
      "text/html",
    );
    const legacyClone = legacy.cloneNode(true) as Document;

    const noDoctype = new DOMParser().parseFromString("<p>hi</p>", "text/html");
    const noDoctypeClone = noDoctype.cloneNode(true) as Document;

    const xml = new DOMParser().parseFromString('<root a="1"><item>x</item></root>', "text/xml");
    const xmlClone = xml.cloneNode(true) as Document;

    return {
      cloneChildCount: clone.childNodes.length,
      cloneDoctype: doctypeShape(clone),
      cloneDoctypeIdentity: clone.doctype === clone.childNodes[0],
      cloneRoot: clone.documentElement?.nodeName ?? null,
      cloneContentType: clone.contentType,
      cloneCompatMode: clone.compatMode,
      shallowChildCount: shallow.childNodes.length,
      shallowRoot: shallow.documentElement,
      shallowBody: shallow.body,
      shallowQueryAll: shallow.querySelectorAll("*").length,
      shallowContentType: shallow.contentType,
      shallowUrlMatches: shallow.URL === doc.URL,
      legacyDoctype: doctypeShape(legacyClone),
      noDoctypeChildCount: noDoctypeClone.childNodes.length,
      noDoctypeFirst: noDoctypeClone.childNodes[0]?.nodeName ?? null,
      xmlCloneContentType: xmlClone.contentType,
      xmlCloneChildCount: xmlClone.childNodes.length,
      xmlCloneRoot: xmlClone.documentElement?.nodeName ?? null,
      xmlCloneAttribute: xmlClone.documentElement?.getAttribute("a") ?? null,
      xmlCloneItem: xmlClone.querySelector("item")?.textContent ?? null,
      // Negative controls: the sources keep their own child lists.
      sourceChildCount: doc.childNodes.length,
      sourceDoctype: doc.doctype?.name ?? null,
      legacySourceChildCount: legacy.childNodes.length,
    };
  });

  expect(result).toEqual({
    cloneChildCount: 2,
    cloneDoctype: [10, "html", "", ""],
    cloneDoctypeIdentity: true,
    cloneRoot: "HTML",
    cloneContentType: "text/html",
    cloneCompatMode: "CSS1Compat",
    shallowChildCount: 0,
    shallowRoot: null,
    shallowBody: null,
    shallowQueryAll: 0,
    shallowContentType: "text/html",
    shallowUrlMatches: true,
    legacyDoctype: [10, "html", "publicId", "systemId"],
    noDoctypeChildCount: 1,
    noDoctypeFirst: "HTML",
    xmlCloneContentType: "text/xml",
    xmlCloneChildCount: 1,
    xmlCloneRoot: "root",
    xmlCloneAttribute: "1",
    xmlCloneItem: "x",
    sourceChildCount: 1,
    sourceDoctype: "html",
    legacySourceChildCount: 1,
  });
});

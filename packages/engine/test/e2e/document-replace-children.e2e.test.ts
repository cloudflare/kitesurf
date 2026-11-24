// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// DetachedDocument.replaceChildren replaces every child, expands fragments,
// and validates the prospective children before removing the existing ones.
// https://dom.spec.whatwg.org/#dom-parentnode-replacechildren
import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("replaceChildren replaces every child of a created document", async ({ page }) => {
  await setContent(page, "<!doctype html><title>t</title>");
  const report = await page.evaluate(() => {
    // Element nodeName is uppercase in an HTML document, so doctype nodes get
    // a distinct label instead of their name.
    const names = (doc: Document) =>
      [...doc.childNodes].map((node) => (node.nodeType === 10 ? "#doctype" : node.nodeName));
    const makeDoc = () => document.implementation.createHTMLDocument("title");

    const elementDoc = makeDoc();
    const element = elementDoc.createElement("div");
    elementDoc.replaceChildren(element);

    const fragmentDoc = makeDoc();
    const fragment = fragmentDoc.createDocumentFragment();
    const fragmentElement = fragmentDoc.createElement("p");
    fragment.appendChild(fragmentElement);
    fragmentDoc.replaceChildren(fragment);

    const doctypeDoc = makeDoc();
    const doctype = doctypeDoc.doctype!.cloneNode() as DocumentType;
    doctypeDoc.replaceChildren(doctype);

    const pairDoc = makeDoc();
    const pairDoctype = pairDoc.doctype!.cloneNode() as DocumentType;
    const pairElement = pairDoc.createElement("section");
    pairDoc.replaceChildren(pairDoctype, pairElement);

    const dedupeDoc = makeDoc();
    const dedupeElement = dedupeDoc.createElement("aside");
    dedupeDoc.replaceChildren(dedupeElement, dedupeElement);

    const emptyDoc = makeDoc();
    emptyDoc.replaceChildren();

    return {
      element: {
        names: names(elementDoc),
        documentElement: elementDoc.documentElement === element,
        noDoctype: elementDoc.doctype === null,
      },
      fragment: {
        names: names(fragmentDoc),
        fragmentChildren: fragment.childNodes.length,
      },
      doctype: {
        names: names(doctypeDoc),
        isDoctype: doctypeDoc.doctype === doctype,
        parentIsDoc: doctype.parentNode === doctypeDoc,
      },
      pair: { names: names(pairDoc) },
      dedupe: { names: names(dedupeDoc) },
      empty: { names: names(emptyDoc) },
    };
  });

  expect(report).toEqual({
    element: { names: ["DIV"], documentElement: true, noDoctype: true },
    fragment: { names: ["P"], fragmentChildren: 0 },
    doctype: { names: ["#doctype"], isDoctype: true, parentIsDoc: true },
    pair: { names: ["#doctype", "SECTION"] },
    dedupe: { names: ["ASIDE"] },
    empty: { names: [] },
  });
});

test("replaceChildren rejects invalid prospective children without mutating", async ({ page }) => {
  await setContent(page, "<!doctype html><title>t</title>");
  const report = await page.evaluate(() => {
    const names = (doc: Document) =>
      [...doc.childNodes].map((node) => (node.nodeType === 10 ? "#doctype" : node.nodeName));
    const outcome = (run: () => void) => {
      try {
        run();
        return "ok";
      } catch (error) {
        return (error as DOMException).name;
      }
    };

    const twoElementsDoc = document.implementation.createHTMLDocument("title");
    const twoElementsBefore = names(twoElementsDoc);
    const twoElementsError = outcome(() =>
      twoElementsDoc.replaceChildren(
        twoElementsDoc.createElement("div"),
        twoElementsDoc.createElement("span"),
      ),
    );

    const textDoc = document.implementation.createHTMLDocument("title");
    const textBefore = names(textDoc);
    const textError = outcome(() => textDoc.replaceChildren("text"));

    const orderDoc = document.implementation.createHTMLDocument("title");
    const orderBefore = names(orderDoc);
    const orderDoctype = orderDoc.doctype!.cloneNode() as DocumentType;
    const orderError = outcome(() =>
      orderDoc.replaceChildren(orderDoc.createElement("div"), orderDoctype),
    );

    const documentDoc = document.implementation.createHTMLDocument("title");
    const otherDocument = document.implementation.createHTMLDocument("other");
    const documentError = outcome(() => documentDoc.replaceChildren(otherDocument));
    const selfError = outcome(() => documentDoc.replaceChildren(documentDoc));

    const appendDoc = document.implementation.createHTMLDocument("title");
    const appendBefore = names(appendDoc);
    const appendError = outcome(() => appendDoc.append(appendDoc.createElement("div")));

    return {
      twoElements: {
        error: twoElementsError,
        before: twoElementsBefore,
        after: names(twoElementsDoc),
      },
      text: { error: textError, before: textBefore, after: names(textDoc) },
      order: { error: orderError, before: orderBefore, after: names(orderDoc) },
      document: { error: documentError, after: names(documentDoc) },
      self: { error: selfError, after: names(documentDoc) },
      append: { error: appendError, before: appendBefore, after: names(appendDoc) },
    };
  });

  const original = ["#doctype", "HTML"];
  expect(report).toEqual({
    twoElements: { error: "HierarchyRequestError", before: original, after: original },
    text: { error: "HierarchyRequestError", before: original, after: original },
    order: { error: "HierarchyRequestError", before: original, after: original },
    document: { error: "HierarchyRequestError", after: original },
    self: { error: "HierarchyRequestError", after: original },
    append: { error: "HierarchyRequestError", before: original, after: original },
  });
});

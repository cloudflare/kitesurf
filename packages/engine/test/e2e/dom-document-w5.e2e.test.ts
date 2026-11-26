// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Regression coverage for the live document's real doctype identity,
// parser-reported compat mode, and removal of the synthetic doctype.
import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("removeChild takes the synthetic doctype out of the document", async ({ page }) => {
  await setContent(page, "<!doctype html><html><head></head><body></body></html>");
  const report = await page.evaluate(() => {
    const doctype = document.doctype!;
    const iterator = document.createNodeIterator(document);
    iterator.nextNode();
    iterator.nextNode();
    const atDoctype = iterator.referenceNode === doctype;

    const removed = document.removeChild(doctype);
    let secondError = "";
    try {
      document.removeChild(doctype);
    } catch (error) {
      secondError = (error as DOMException).name;
    }

    return {
      atDoctype,
      removedIsDoctype: removed === doctype,
      parentIsNull: doctype.parentNode === null,
      doctypeIsNull: document.doctype === null,
      iteratorReferenceIsDocument: iterator.referenceNode === document,
      iteratorPointer: iterator.pointerBeforeReferenceNode,
      childTypes: [...document.childNodes].map((node) => node.nodeType),
      secondError,
    };
  });

  expect(report).toEqual({
    atDoctype: true,
    removedIsDoctype: true,
    parentIsNull: true,
    doctypeIsNull: true,
    iteratorReferenceIsDocument: true,
    iteratorPointer: false,
    childTypes: [1],
    secondError: "NotFoundError",
  });
}, 60_000);

test("a source doctype exposes its name, publicId, and systemId", async ({ page }) => {
  await setContent(
    page,
    '<!DOCTYPE html PUBLIC "STAFF" "staffNS.dtd"><html><head></head><body></body></html>',
  );
  const report = await page.evaluate(() => {
    const doctype = document.doctype!;
    return {
      firstChildIsDoctype: document.firstChild === doctype,
      name: doctype.name,
      publicId: doctype.publicId,
      systemId: doctype.systemId,
      nodeName: doctype.nodeName,
    };
  });

  expect(report).toEqual({
    firstChildIsDoctype: true,
    name: "html",
    publicId: "STAFF",
    systemId: "staffNS.dtd",
    nodeName: "html",
  });
}, 60_000);

test("a quirks-mode document reports BackCompat and folds classes in ASCII", async ({ page }) => {
  const markup =
    '<!-- quirks mode --><html class="a A"><head></head><body class="a a">' +
    '<div class="k"></div><div class="K"></div><div class="\u212a" id="kelvin"></div>' +
    "</body></html>";
  await setContent(page, markup);

  const quirks = await page.evaluate(() => {
    const labels = (list: HTMLCollectionOf<Element>) =>
      [...list].map((element) => element.id || element.localName);
    return {
      compatMode: document.compatMode,
      ascii: labels(document.getElementsByClassName("A a")),
      kelvin: labels(document.getElementsByClassName("\u212a")),
    };
  });

  expect(quirks).toEqual({
    compatMode: "BackCompat",
    ascii: ["html", "body"],
    kelvin: ["kelvin"],
  });

  // Negative control: the same markup under a standards-mode doctype.
  await setContent(page, "<!doctype html>" + markup.replace("<!-- quirks mode -->", ""));
  const standards = await page.evaluate(() => {
    const labels = (list: HTMLCollectionOf<Element>) =>
      [...list].map((element) => element.id || element.localName);
    return {
      compatMode: document.compatMode,
      ascii: labels(document.getElementsByClassName("A a")),
    };
  });

  expect(standards).toEqual({ compatMode: "CSS1Compat", ascii: ["html"] });
}, 60_000);

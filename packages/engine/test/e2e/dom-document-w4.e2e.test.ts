// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Regression coverage for four document fixes: cloning a created document
// with a synthetic doctype, repositioning NodeIterators when a created
// document removes a child, quirks-mode class matching, and WHATWG DOM
// PR #1079 name validation.
import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("cloning a created document keeps its doctype and element", async ({ page }) => {
  await setContent(page, "<!doctype html><title>t</title>");
  const report = await page.evaluate(() => {
    const xmlDoctype = document.implementation.createDocumentType("name", "publicId", "systemId");
    const xmlDoc = document.implementation.createDocument("namespace", "", xmlDoctype);
    const xmlClone = xmlDoc.cloneNode(true) as Document;

    const htmlDoc = document.implementation.createHTMLDocument();
    const htmlClone = htmlDoc.cloneNode(true) as Document;

    const shallow = xmlDoc.cloneNode(false) as Document;

    const onlyElement = document.implementation.createDocument("namespace", "root");
    const elementClone = onlyElement.cloneNode(true) as Document;

    const doctypeInfo = (doc: Document) => {
      const node = doc.childNodes[0] as DocumentType;
      return {
        count: doc.childNodes.length,
        nodeType: node.nodeType,
        name: node.name,
        publicId: node.publicId,
        systemId: node.systemId,
        parentIsDoc: node.parentNode === doc,
        ownerIsDoc: node.ownerDocument === doc,
      };
    };

    return {
      xml: doctypeInfo(xmlClone),
      html: {
        ...doctypeInfo(htmlClone),
        names: [...htmlClone.childNodes].map((node) => node.nodeName),
      },
      shallow: shallow.childNodes.length,
      element: {
        count: elementClone.childNodes.length,
        localName: elementClone.documentElement?.localName,
        ownerIsDoc: elementClone.documentElement?.ownerDocument === elementClone,
      },
    };
  });

  expect(report).toEqual({
    xml: {
      count: 1,
      nodeType: 10,
      name: "name",
      publicId: "publicId",
      systemId: "systemId",
      parentIsDoc: true,
      ownerIsDoc: true,
    },
    html: {
      count: 2,
      nodeType: 10,
      name: "html",
      publicId: "",
      systemId: "",
      parentIsDoc: true,
      ownerIsDoc: true,
      names: ["html", "HTML"],
    },
    shallow: 0,
    element: { count: 1, localName: "root", ownerIsDoc: true },
  });
}, 60_000);

test("removing a created document child repositions NodeIterators", async ({ page }) => {
  await setContent(page, "<!doctype html><title>t</title>");
  const report = await page.evaluate(() => {
    const build = () => {
      const doctype = document.implementation.createDocumentType("q", "", "");
      const doc = document.implementation.createDocument(null, null, doctype);
      const element = doc.createElement("e");
      element.appendChild(doc.createTextNode("x"));
      doc.appendChild(element);
      const comment = doc.createComment("c");
      doc.appendChild(comment);
      return { doc, doctype, element, comment };
    };

    // The iterator points at the removed element; its previous sibling is the
    // synthetic doctype, which is not in the wasm tree.
    const removal = build();
    const iter = document.createNodeIterator(removal.doc);
    for (let i = 0; i < 3; i++) iter.nextNode();
    const atElement = iter.referenceNode === removal.element && !iter.pointerBeforeReferenceNode;
    removal.doc.removeChild(removal.element);
    const afterRemoval = {
      isDoctype: iter.referenceNode === removal.doctype,
      pointer: iter.pointerBeforeReferenceNode,
    };

    // Removing the doctype itself moves the reference to the document.
    const doctypeRemoval = build();
    const doctypeIter = document.createNodeIterator(doctypeRemoval.doc);
    doctypeIter.nextNode();
    doctypeIter.nextNode();
    const atDoctype = doctypeIter.referenceNode === doctypeRemoval.doctype;
    doctypeRemoval.doc.removeChild(doctypeRemoval.doctype);
    const afterDoctypeRemoval = {
      isDocument: doctypeIter.referenceNode === doctypeRemoval.doc,
      pointer: doctypeIter.pointerBeforeReferenceNode,
    };

    // Replacing the element fires the same pre-remove step.
    const replacement = build();
    const replaceIter = document.createNodeIterator(replacement.doc);
    for (let i = 0; i < 3; i++) replaceIter.nextNode();
    replacement.doc.replaceChild(replacement.doc.createElement("r"), replacement.element);
    const afterReplace = replaceIter.referenceNode === replacement.doctype;

    // Moving a comment within the document also removes it from its old position first.
    const move = build();
    const moveIter = document.createNodeIterator(move.doc);
    for (let i = 0; i < 5; i++) moveIter.nextNode();
    move.doc.insertBefore(move.comment, move.doctype);
    const afterMove = moveIter.referenceNode === move.element.firstChild;

    // A reference outside the removed subtree is untouched.
    const outside = build();
    const outsideIter = document.createNodeIterator(outside.doc);
    outsideIter.nextNode();
    outside.doc.removeChild(outside.comment);
    const untouched =
      outsideIter.referenceNode === outside.doc && !outsideIter.pointerBeforeReferenceNode;

    return {
      atElement,
      afterRemoval,
      atDoctype,
      afterDoctypeRemoval,
      afterReplace,
      afterMove,
      untouched,
    };
  });

  expect(report).toEqual({
    atElement: true,
    afterRemoval: { isDoctype: true, pointer: false },
    atDoctype: true,
    afterDoctypeRemoval: { isDocument: true, pointer: false },
    afterReplace: true,
    afterMove: true,
    untouched: true,
  });
}, 60_000);

test("quirks mode folds class names with ASCII case-insensitivity", async ({ page }) => {
  // The live document reports CSS1Compat for every page today, so shadow
  // compatMode to drive the BackCompat branch; standards mode is the control.
  await setContent(
    page,
    '<!doctype html><html class="a A"><head></head><body class="a a">' +
      '<div class="k"></div><div class="K"></div><div class="\u212a" id="kelvin"></div>' +
      "</body></html>",
  );
  const report = await page.evaluate(() => {
    const labels = (list: HTMLCollectionOf<Element>) =>
      [...list].map((el) => el.id || el.localName);

    const standards = {
      ascii: labels(document.getElementsByClassName("A a")),
      kelvin: labels(document.getElementsByClassName("\u212a")),
    };

    Object.defineProperty(document, "compatMode", {
      value: "BackCompat",
      configurable: true,
    });

    const quirks = {
      ascii: labels(document.getElementsByClassName("A a")),
      kelvin: labels(document.getElementsByClassName("\u212a")),
      missing: labels(document.getElementsByClassName("nope")),
    };

    return { standards, quirks };
  });

  expect(report).toEqual({
    // Standards mode stays case-sensitive: only <html> has both "A" and "a".
    standards: { ascii: ["html"], kelvin: ["kelvin"] },
    quirks: { ascii: ["html", "body"], kelvin: ["kelvin"], missing: [] },
  });
}, 60_000);

test("WHATWG DOM PR #1079 name validation", async ({ page }) => {
  await setContent(page, "<!doctype html><title>t</title>");
  const report = await page.evaluate(() => {
    const outcome = (run: () => unknown) => {
      try {
        run();
        return "ok";
      } catch (error) {
        return (error as DOMException).name;
      }
    };
    const element = (qn: string) => outcome(() => document.createElementNS("namespaceuri", qn));
    const documentWithRoot = (qn: string) =>
      outcome(() => document.implementation.createDocument("namespaceuri", qn));
    const doctype = (name: string) =>
      outcome(() => document.implementation.createDocumentType(name, "publicid", "systemid"));
    const attribute = (qn: string) => outcome(() => document.createAttributeNS("namespaceuri", qn));

    return {
      element: {
        plain: element("a:div"),
        controlPrefix: element("\u0001:div"),
        equalsPrefix: element("=:div"),
        emojiPrefix: element("\u{1F196}:div"),
        slashPrefix: element("/:div"),
        greaterPrefix: element(">:div"),
        emptyPrefix: element(":div"),
        spacePrefix: element(" :div"),
        digitLocal: element("a:5"),
        controlLocal: element("a::\u0001"),
        spaceLocal: element("a:space "),
        newlineLocal: element("a:newline\n"),
        nullLocal: element("a:null\0"),
        emojiLocal: element("a:smallEmoji\u{1F196}"),
        nullNamespace: outcome(() => document.createElementNS(null, "a:div")),
      },
      createDocument: {
        plain: documentWithRoot("a:div"),
        slashPrefix: documentWithRoot("/:div"),
        digitLocal: documentWithRoot("a:5"),
      },
      attribute: {
        plain: attribute("a:attr"),
        equalsPrefix: attribute("=:attr"),
        controlPrefix: attribute("\u0001:attr"),
        slashPrefix: attribute("/:attr"),
        emptyPrefix: attribute(":attr"),
        emptyLocal: attribute("a:"),
        equalsLocal: attribute("a:="),
        spaceLocal: attribute("a:space "),
        emojiLocal: attribute("a:smallEmoji\u{1F196}"),
        nullNamespace: outcome(() => document.createAttributeNS(null, "a:attr")),
      },
      doctype: {
        empty: doctype(""),
        control: doctype("a\u0001"),
        colon: doctype("a:b"),
        slash: doctype("a/b"),
        space: doctype("a b"),
        newline: doctype("a\nb"),
        greater: doctype("a>b"),
        null: doctype("a\0b"),
      },
    };
  });

  expect(report).toEqual({
    element: {
      plain: "ok",
      controlPrefix: "ok",
      equalsPrefix: "ok",
      emojiPrefix: "ok",
      slashPrefix: "InvalidCharacterError",
      greaterPrefix: "InvalidCharacterError",
      emptyPrefix: "InvalidCharacterError",
      spacePrefix: "InvalidCharacterError",
      digitLocal: "InvalidCharacterError",
      controlLocal: "InvalidCharacterError",
      spaceLocal: "InvalidCharacterError",
      newlineLocal: "InvalidCharacterError",
      nullLocal: "InvalidCharacterError",
      emojiLocal: "ok",
      nullNamespace: "NamespaceError",
    },
    createDocument: {
      plain: "ok",
      slashPrefix: "InvalidCharacterError",
      digitLocal: "InvalidCharacterError",
    },
    attribute: {
      plain: "ok",
      equalsPrefix: "ok",
      controlPrefix: "ok",
      slashPrefix: "InvalidCharacterError",
      emptyPrefix: "InvalidCharacterError",
      emptyLocal: "InvalidCharacterError",
      equalsLocal: "InvalidCharacterError",
      spaceLocal: "InvalidCharacterError",
      emojiLocal: "ok",
      nullNamespace: "NamespaceError",
    },
    doctype: {
      empty: "ok",
      control: "ok",
      colon: "ok",
      slash: "ok",
      space: "InvalidCharacterError",
      newline: "InvalidCharacterError",
      greater: "InvalidCharacterError",
      null: "InvalidCharacterError",
    },
  });
}, 60_000);

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// DOMParser document nodes, document hierarchy validation and iframe document.contentType.
// https://dom.spec.whatwg.org/#interface-document
// https://dom.spec.whatwg.org/#concept-node-pre-insert
// https://html.spec.whatwg.org/multipage/dom.html#dom-document-contenttype

import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("parsed elements coerce matches() and require a selector argument", async ({ page }) => {
  await setContent(page, "<!doctype html><html><body></body></html>");

  const result = await page.evaluate(() => {
    const doc = new DOMParser().parseFromString('<div id="host"><span></span></div>', "text/html");
    const div = doc.getElementById("host")!;
    const selectorHost = div as Element & {
      webkitMatchesSelector(selector?: string | null): boolean;
    };
    const matches = (...args: unknown[]): boolean =>
      Reflect.apply(selectorHost.matches, selectorHost, args);
    const webkitMatches = (...args: unknown[]): boolean =>
      Reflect.apply(selectorHost.webkitMatchesSelector, selectorHost, args);
    const errorName = (fn: () => unknown): string | null => {
      try {
        fn();
        return null;
      } catch (error) {
        return (error as Error).name;
      }
    };

    return {
      nullSelector: matches(null),
      undefinedSelector: matches(undefined),
      matchingSelector: matches("div"),
      missingSelector: errorName(() => matches()),
      webkitNullSelector: webkitMatches(null),
      webkitMissingSelector: errorName(() => webkitMatches()),
    };
  });

  expect(result).toEqual({
    nullSelector: false,
    undefinedSelector: false,
    matchingSelector: true,
    missingSelector: "TypeError",
    webkitNullSelector: false,
    webkitMissingSelector: "TypeError",
  });
});

test("parsed documents create character data that normalize() leaves alone", async ({ page }) => {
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
    // WebIDL DOMString conversion: null and undefined become "null" / "undefined".
    const asString = (value: unknown): string => value as string;
    const doc = new DOMParser().parseFromString("<root/>", "text/xml");
    // The HTML parser wraps a parsed XML source in <html>, so build the container
    // explicitly to exercise normalize() on this document's own children.
    const div = doc.createElement("div");
    const t1 = div.appendChild(doc.createTextNode("a"));
    const pi = div.appendChild(doc.createProcessingInstruction("pi", "")) as ProcessingInstruction;
    const t3 = div.appendChild(doc.createTextNode("b"));
    const cdata = div.appendChild(doc.createCDATASection("")) as CDATASection;
    const t5 = div.appendChild(doc.createTextNode("c"));
    const comment = div.appendChild(doc.createComment("")) as Comment;
    const t7 = div.appendChild(doc.createTextNode("d"));
    const element = div.appendChild(doc.createElement("el"));
    const t8 = div.appendChild(doc.createTextNode("e"));
    const t9 = div.appendChild(doc.createTextNode("f"));

    const before = Array.from(div.childNodes);
    div.normalize();
    const after = Array.from(div.childNodes);

    return {
      piNodeType: pi.nodeType,
      piTarget: pi.target,
      piData: pi.data,
      piNodeName: pi.nodeName,
      cdataNodeType: cdata.nodeType,
      cdataNodeName: cdata.nodeName,
      cdataText: cdata.textContent,
      commentNodeType: comment.nodeType,
      commentValue: comment.nodeValue,
      nullComment: doc.createComment(asString(null)).nodeValue,
      undefinedComment: doc.createComment(asString(undefined)).nodeValue,
      nullCdata: doc.createCDATASection(asString(null)).textContent,
      undefinedCdata: doc.createCDATASection(asString(undefined)).textContent,
      cdataTerminator: errorName(() => doc.createCDATASection(" ]]>  ")),
      beforeCount: before.length,
      beforeTypes: before.map((node) => node?.nodeType ?? null),
      afterCount: after.length,
      afterTypes: after.map((node) => node?.nodeType ?? null),
      afterTexts: after.map((node) => node?.textContent ?? null),
      keptIdentity:
        after[0] === t1 &&
        after[1] === pi &&
        after[2] === t3 &&
        after[3] === cdata &&
        after[4] === t5 &&
        after[5] === comment &&
        after[6] === t7 &&
        after[7] === element &&
        after[8] === t8,
      mergedText: after[8]?.textContent ?? null,
      droppedTail: after.includes(t9),
    };
  });

  expect(result).toEqual({
    piNodeType: 7,
    piTarget: "pi",
    piData: "",
    piNodeName: "pi",
    cdataNodeType: 4,
    cdataNodeName: "#cdata-section",
    cdataText: "",
    commentNodeType: 8,
    commentValue: "",
    nullComment: "null",
    undefinedComment: "undefined",
    nullCdata: "null",
    undefinedCdata: "undefined",
    cdataTerminator: "InvalidCharacterError",
    beforeCount: 10,
    beforeTypes: [3, 7, 3, 4, 3, 8, 3, 1, 3, 3],
    afterCount: 9,
    afterTypes: [3, 7, 3, 4, 3, 8, 3, 1, 3],
    afterTexts: ["a", "", "b", "", "c", "", "d", "", "ef"],
    keptIdentity: true,
    mergedText: "ef",
    droppedTail: false,
  });
});

test("parsed elements reject nodes that are not their children", async ({ page }) => {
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
    const parsed = new DOMParser().parseFromString("<div><span></span></div>", "text/html");
    const div = parsed.querySelector("div")!;
    const span = parsed.querySelector("span")!;
    const asNode = (value: unknown): Node => value as Node;
    const errors = {
      document: errorName(() => div.removeChild(parsed)),
      nullArgument: errorName(() => div.removeChild(asNode(null))),
      plainObject: errorName(() => div.removeChild(asNode({}))),
      self: errorName(() => div.removeChild(div)),
      foreignNode: errorName(() => div.removeChild(document.body)),
    };
    const removed = div.removeChild(span);
    return {
      ...errors,
      removedSame: removed === span,
      remainingChildren: div.childNodes.length,
    };
  });

  expect(result).toEqual({
    document: "NotFoundError",
    nullArgument: "TypeError",
    plainObject: "TypeError",
    self: "NotFoundError",
    foreignNode: "NotFoundError",
    removedSame: true,
    remainingChildren: 0,
  });
});

test("an XMLDocument clone keeps its interface and namespace", async ({ page }) => {
  await setContent(page, "<!doctype html><html><body></body></html>");

  const result = await page.evaluate(() => {
    const doc = document.implementation.createDocument("namespace", "");
    const clone = doc.cloneNode(true) as Document;
    const htmlNsDoc = document.implementation.createDocument(
      "http://www.w3.org/1999/xhtml",
      "html",
    );
    const htmlNsClone = htmlNsDoc.cloneNode(true) as Document;
    return {
      sourceConstructorName: doc.constructor?.name ?? null,
      cloneConstructorName: clone.constructor?.name ?? null,
      cloneSamePrototype: Object.getPrototypeOf(clone) === Object.getPrototypeOf(doc),
      cloneInstance: clone instanceof XMLDocument,
      cloneContentType: clone.contentType,
      htmlNsCloneContentType: htmlNsClone.contentType,
      htmlNsCloneElementNamespace: htmlNsClone.createElement("div").namespaceURI,
      htmlDocumentConstructorName:
        document.implementation.createHTMLDocument("t").constructor?.name ?? null,
    };
  });

  expect(result).toEqual({
    sourceConstructorName: "XMLDocument",
    cloneConstructorName: "XMLDocument",
    cloneSamePrototype: true,
    cloneInstance: true,
    cloneContentType: "application/xml",
    htmlNsCloneContentType: "application/xhtml+xml",
    htmlNsCloneElementNamespace: "http://www.w3.org/1999/xhtml",
    htmlDocumentConstructorName: "Document",
  });
});

test("detached documents validate doctype order on replace and detach a replaced doctype", async ({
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
    const doc = document.implementation.createHTMLDocument("t");
    const comment = doc.insertBefore(doc.createComment("foo"), doc.firstChild);
    doc.removeChild(doc.documentElement);

    const fragment = doc.createDocumentFragment();
    fragment.appendChild(doc.createElement("b"));

    const errors = {
      elementBeforeDoctype: errorName(() => doc.replaceChild(doc.createElement("a"), comment)),
      fragmentBeforeDoctype: errorName(() => doc.replaceChild(fragment, comment)),
    };

    const source = document.implementation.createHTMLDocument("one");
    const other = document.implementation.createHTMLDocument("two");
    const oldDoctype = source.doctype!;
    const newDoctype = other.doctype!;
    source.replaceChild(newDoctype, oldDoctype);

    // A negative control: replacing the document element with an element stays valid.
    const replacement = document.implementation.createHTMLDocument("three");
    const nextRoot = replacement.createElement("main");
    replacement.replaceChild(nextRoot, replacement.documentElement);

    return {
      ...errors,
      oldDoctypeParent: oldDoctype.parentNode,
      oldDoctypeOwner: oldDoctype.ownerDocument === source,
      newDoctypeParent: newDoctype.parentNode === source,
      sourceDoctypeIsNew: source.doctype === newDoctype,
      sourceChildTypes: Array.from(source.childNodes).map((node) => node.nodeType),
      otherChildTypes: Array.from(other.childNodes).map((node) => node.nodeType),
      replacementChildTypes: Array.from(replacement.childNodes).map((node) => node.nodeType),
      replacementRoot: replacement.documentElement?.localName ?? null,
    };
  });

  expect(result).toEqual({
    elementBeforeDoctype: "HierarchyRequestError",
    fragmentBeforeDoctype: "HierarchyRequestError",
    oldDoctypeParent: null,
    oldDoctypeOwner: true,
    newDoctypeParent: true,
    sourceDoctypeIsNew: true,
    sourceChildTypes: [10, 1],
    otherChildTypes: [1],
    replacementChildTypes: [10, 1],
    replacementRoot: "main",
  });
});

test("elements reject Attr children with a hierarchy error", async ({ page }) => {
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
    const parent = document.createElement("p");
    const span = parent.appendChild(document.createElement("span"));
    const attribute = document.createAttribute("newattribute");
    const errors = {
      appendChild: errorName(() => parent.appendChild(attribute)),
      insertBefore: errorName(() => parent.insertBefore(attribute, span)),
      replaceChild: errorName(() => parent.replaceChild(attribute, span)),
    };
    const fragment = document.createDocumentFragment();
    const fragmentError = errorName(() => fragment.appendChild(attribute));
    return {
      ...errors,
      fragmentError,
      attributeNodeType: attribute.nodeType,
      parentStillHasSpan: parent.firstChild === span,
    };
  });

  expect(result).toEqual({
    appendChild: "HierarchyRequestError",
    insertBefore: "HierarchyRequestError",
    replaceChild: "HierarchyRequestError",
    fragmentError: "HierarchyRequestError",
    attributeNodeType: 2,
    parentStillHasSpan: true,
  });
});

test("elementsFromPoint omits display:contents slots but keeps shadow ancestors", async ({
  page,
}) => {
  await setContent(
    page,
    `<!doctype html><style>
       body { margin: 0 }
       #host { position: absolute; left: 0; top: 0; width: 100px; height: 40px }
       #light { display: block; width: 100px; height: 40px }
     </style><div id="host"><span id="light">x</span></div>`,
  );

  const result = await page.evaluate(() => {
    const host = document.getElementById("host")!;
    const root = host.attachShadow({ mode: "open" });
    root.innerHTML = '<div id="wrap"><slot id="slot"></slot></div>';
    const label = (element: Element): string => element.id || element.tagName.toLowerCase();
    return {
      slotDisplay: getComputedStyle(root.getElementById("slot")!).display,
      documentList: document.elementsFromPoint(50, 20).map(label),
      shadowList: root.elementsFromPoint(50, 20).map(label),
    };
  });

  expect(result).toEqual({
    slotDisplay: "contents",
    documentList: ["light", "host", "body", "html"],
    shadowList: ["light", "wrap", "host", "body", "html"],
  });
});

test("iframe documents preserve the response media type as contentType", async ({ page }) => {
  await setContent(page, "<!doctype html><html><body></body></html>");

  const result = await page.evaluate(async () => {
    const load = (
      url: string,
    ): Promise<{
      contentType: string | null;
      text: string | null;
      root: string | null;
      inner: string | null;
    }> =>
      new Promise((resolve) => {
        const frame = document.createElement("iframe");
        frame.addEventListener(
          "load",
          () => {
            const doc = frame.contentDocument;
            resolve({
              contentType: doc?.contentType ?? null,
              text: doc?.body?.textContent ?? null,
              root: doc?.documentElement?.nodeName ?? null,
              inner: doc?.querySelector("root")?.nodeName ?? null,
            });
            frame.remove();
          },
          { once: true },
        );
        frame.src = url;
        document.body.appendChild(frame);
      });

    return {
      plain: await load("data:text/plain,hello"),
      css: await load("data:text/css,body%7Bcolor%3Ared%7D"),
      xml: await load("data:text/xml,%3Croot%2F%3E"),
      html: await load("data:text/html,%3Cp%3Ehi%3C%2Fp%3E"),
    };
  });

  expect(result).toEqual({
    plain: { contentType: "text/plain", text: "hello", root: "HTML", inner: null },
    css: { contentType: "text/css", text: "body{color:red}", root: "HTML", inner: null },
    xml: { contentType: "text/xml", text: "", root: "html", inner: "root" },
    html: { contentType: "text/html", text: "hi", root: "HTML", inner: null },
  });
});

test("live document CDATA sections coerce their data and reject the terminator", async ({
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
    const doc = document.implementation.createDocument(null, "root", null);
    const asString = (value: unknown): string => value as string;
    return {
      liveNull: document.createCDATASection(asString(null)).textContent,
      liveUndefined: document.createCDATASection(asString(undefined)).textContent,
      liveTerminator: errorName(() => document.createCDATASection(" ]]>  ")),
      detachedNull: doc.createCDATASection(asString(null)).textContent,
      detachedUndefined: doc.createCDATASection(asString(undefined)).textContent,
      detachedTerminator: errorName(() => doc.createCDATASection(" ]]>  ")),
      detachedNodeName: doc.createCDATASection("x").nodeName,
    };
  });

  expect(result).toEqual({
    liveNull: "null",
    liveUndefined: "undefined",
    liveTerminator: "InvalidCharacterError",
    detachedNull: "null",
    detachedUndefined: "undefined",
    detachedTerminator: "InvalidCharacterError",
    detachedNodeName: "#cdata-section",
  });
});

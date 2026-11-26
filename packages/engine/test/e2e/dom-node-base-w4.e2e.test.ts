// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// DOM node-base wave 4: convert nodes into a node, locate a namespace prefix
// from parsed xmlns attributes, and adopt a subtree into the parent document.
// https://dom.spec.whatwg.org/#converting-nodes-into-a-node
// https://dom.spec.whatwg.org/#concept-node-adopt

import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("append converts every argument before any inserted script runs", async ({ page }) => {
  await setContent(page, "<!doctype html><title>t</title><body></body>");

  const result = await page.evaluate(() => {
    const w = globalThis as typeof globalThis & {
      __script2?: HTMLScriptElement;
      __script2Connected?: boolean;
      __script2Run?: boolean;
      __singleRun?: boolean;
    };
    w.__script2Connected = undefined;
    w.__script2Run = false;
    w.__singleRun = false;

    const script1 = document.createElement("script");
    const script2 = document.createElement("script");
    w.__script2 = script2;
    script1.textContent =
      "globalThis.__script2Connected = globalThis.__script2.isConnected;" +
      "globalThis.__script2.remove();";
    script2.textContent = "globalThis.__script2Run = true;";

    document.body.append(script1, script2);

    // Negative control: a single appended script still runs.
    const single = document.createElement("script");
    single.textContent = "globalThis.__singleRun = true;";
    document.body.append(single);

    // Boolean() so TypeScript keeps the values mutable: the script text, not
    // this function, writes them.
    return {
      script2ConnectedDuringScript1: Boolean(w.__script2Connected),
      script2Ran: Boolean(w.__script2Run),
      script2ConnectedAfter: script2.isConnected,
      singleRan: Boolean(w.__singleRun),
    };
  });

  expect(result).toEqual({
    script2ConnectedDuringScript1: true,
    script2Ran: false,
    script2ConnectedAfter: false,
    singleRan: true,
  });
}, 120_000);

test("append, prepend, before, after and replaceWith keep argument order", async ({ page }) => {
  await setContent(page, "<!doctype html><title>t</title><body></body>");

  const result = await page.evaluate(() => {
    const tags = (node: Element): string[] =>
      Array.from(node.childNodes).map(
        (child) => (child as Element).tagName ?? child.textContent ?? child.nodeName,
      );

    const appended = document.createElement("div");
    appended.append("a", "b");

    const prepended = document.createElement("div");
    prepended.appendChild(document.createElement("i"));
    prepended.prepend(document.createElement("b"), document.createElement("u"));

    const before = document.createElement("div");
    before.appendChild(document.createElement("i"));
    before.firstChild!.before(document.createElement("b"), document.createElement("u"));

    const after = document.createElement("div");
    after.appendChild(document.createElement("i"));
    after.firstChild!.after(document.createElement("b"), document.createElement("u"));

    const replaced = document.createElement("div");
    replaced.append("x", "y");
    replaced.firstChild!.replaceWith(document.createElement("b"), document.createElement("u"));

    return {
      appended: Array.from(appended.childNodes).map((child) => child.textContent),
      prepended: tags(prepended),
      before: tags(before),
      after: tags(after),
      replaced: tags(replaced),
    };
  });

  expect(result).toEqual({
    appended: ["a", "b"],
    prepended: ["B", "U", "I"],
    before: ["B", "U", "I"],
    after: ["I", "B", "U"],
    replaced: ["B", "U", "y"],
  });
}, 120_000);

test("lookupPrefix reads parsed xmlns declarations in an HTML document", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><html xmlns:x="test"><body xmlns:s="test">` +
      `<x xmlns:t="test"><!--c--><x></x></x></body></html>`,
  );

  const result = await page.evaluate(() => {
    const outer = document.getElementsByTagName("x")[0] as HTMLElement;
    const inner = outer.lastChild as HTMLElement;
    const comment = outer.firstChild!;

    // A detached tree isolates the rebinding case from body's xmlns:s.
    const declared = document.createElement("div");
    declared.setAttribute("xmlns:x", "test");
    const middle = document.createElement("span");
    declared.appendChild(middle);
    const rebound = document.createElement("span");
    rebound.setAttribute("xmlns:x", "other");
    middle.appendChild(rebound);
    const deepest = document.createElement("span");
    rebound.appendChild(deepest);

    return {
      documentPrefix: document.lookupPrefix("test"),
      documentNull: document.lookupPrefix(null),
      bodyPrefix: document.body.lookupPrefix("test"),
      outerPrefix: outer.lookupPrefix("test"),
      innerPrefix: inner.lookupPrefix("test"),
      commentPrefix: comment.lookupPrefix("test"),
      xhtmlPrefix: outer.lookupPrefix("http://www.w3.org/1999/xhtml"),
      missingPrefix: outer.lookupPrefix("something"),
      outerNamespace: outer.lookupNamespaceURI("t"),
      bodyNamespace: document.body.lookupNamespaceURI("s"),
      documentNamespace: document.lookupNamespaceURI("x"),
      reboundPrefix: deepest.lookupPrefix("test"),
      reboundNamespace: deepest.lookupNamespaceURI("x"),
    };
  });

  expect(result).toEqual({
    documentPrefix: "x",
    documentNull: null,
    bodyPrefix: "s",
    outerPrefix: "t",
    innerPrefix: "t",
    commentPrefix: "t",
    xhtmlPrefix: null,
    missingPrefix: null,
    outerNamespace: "test",
    bodyNamespace: "test",
    documentNamespace: "test",
    reboundPrefix: null,
    reboundNamespace: "other",
  });
}, 120_000);

test("appendChild, insertBefore and replaceChild adopt nodes across documents", async ({
  page,
}) => {
  await setContent(page, "<!doctype html><title>t</title><body></body>");

  const result = await page.evaluate(() => {
    const oldDoc = document.implementation.createHTMLDocument("");
    const div = oldDoc.createElement("div");
    const text = oldDoc.createTextNode("text");
    div.appendChild(text);
    const foreignBefore = {
      element: div.ownerDocument === oldDoc,
      text: text.ownerDocument === oldDoc,
    };
    document.body.appendChild(div);
    const foreignAfter = {
      element: div.ownerDocument === document,
      text: text.ownerDocument === document,
    };

    const attrHost = document.createElement("div");
    attrHost.id = "foobar";
    const attrBefore = attrHost.attributes[0]?.ownerDocument === document;
    const otherDoc = document.implementation.createHTMLDocument("");
    otherDoc.body.appendChild(attrHost);
    const attrAfter =
      attrHost.ownerDocument === otherDoc && attrHost.attributes[0]?.ownerDocument === otherDoc;

    const anchor = otherDoc.createElement("span");
    otherDoc.body.appendChild(anchor);
    const inserted = document.createElement("b");
    otherDoc.body.insertBefore(inserted, anchor);
    const insertedAdopted = inserted.ownerDocument === otherDoc;

    const replacement = document.createElement("i");
    otherDoc.body.replaceChild(replacement, anchor);
    const replacedAdopted =
      replacement.ownerDocument === otherDoc && replacement.parentNode === otherDoc.body;

    const fragmentDoc = document.implementation.createHTMLDocument("");
    const fragment = fragmentDoc.createDocumentFragment();
    const fragmentChild = fragmentDoc.createElement("em");
    fragment.appendChild(fragmentChild);
    document.body.appendChild(fragment);
    const fragmentAdopted = {
      child: fragmentChild.ownerDocument === document,
      fragment: fragment.ownerDocument === fragmentDoc,
      emptied: fragment.childNodes.length === 0,
    };

    // A closed shadow root is hidden from the public getter, so adoption has
    // to find it through the host node.
    const shadowSource = document.implementation.createHTMLDocument("");
    const shadowHost = shadowSource.createElement("div");
    const shadowRoot = shadowHost.attachShadow({ mode: "closed" });
    const shadowChild = shadowRoot.appendChild(shadowSource.createTextNode("inside"));
    const shadowTarget = document.implementation.createHTMLDocument("");
    shadowTarget.body.appendChild(shadowHost);
    const shadowAdopted = {
      root: shadowRoot.ownerDocument === shadowTarget,
      child: shadowChild.ownerDocument === shadowTarget,
      hidden: shadowHost.shadowRoot === null,
    };

    // Negative control: a same-document append leaves the owner document alone.
    const same = document.createElement("div");
    document.body.appendChild(same);

    return {
      foreignBefore,
      foreignAfter,
      attrBefore,
      attrAfter,
      insertedAdopted,
      replacedAdopted,
      fragmentAdopted,
      shadowAdopted,
      sameDocument: same.ownerDocument === document,
    };
  });

  expect(result).toEqual({
    foreignBefore: { element: true, text: true },
    foreignAfter: { element: true, text: true },
    attrBefore: true,
    attrAfter: true,
    insertedAdopted: true,
    replacedAdopted: true,
    fragmentAdopted: { child: true, fragment: true, emptied: true },
    shadowAdopted: { root: true, child: true, hidden: true },
    sameDocument: true,
  });
}, 120_000);

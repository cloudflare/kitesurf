// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Appending a live element subtree into a parsed XML document adopts it, while
// a collection created before the move keeps the HTML rules it captured.
// https://dom.spec.whatwg.org/#concept-node-adopt
// https://dom.spec.whatwg.org/#concept-getelementsbytagname

import { expect, test } from "./harness";
import { setContent } from "./set-content";

const PAGE = "<!doctype html><html><body></body></html>";

test("appending a live subtree into a parsed XML document adopts it", async ({ page }) => {
  await setContent(page, PAGE);

  const result = await page.evaluate(() => {
    const HTML_NS = "http://www.w3.org/1999/xhtml";
    const texts = (list: ArrayLike<Element>) => Array.from(list, (el) => el.textContent);

    const parent = document.createElement("div");
    const child1 = document.createElementNS(HTML_NS, "a");
    const child2 = document.createElementNS(HTML_NS, "A");
    const child3 = document.createElementNS("", "a");
    const child4 = document.createElementNS("", "A");
    child1.textContent = "xhtml:a";
    child2.textContent = "xhtml:A";
    child3.textContent = "a";
    child4.textContent = "A";
    for (const child of [child1, child2, child3, child4]) parent.appendChild(child);

    const list = parent.getElementsByTagName("A");
    const inHtmlDoc = texts(list);

    const xml = new DOMParser().parseFromString("<root/>", "text/xml");
    xml.documentElement!.appendChild(parent);

    const ownerContentTypes = [parent, child1, child2, child3, child4].map(
      (node) => node.ownerDocument?.contentType ?? null,
    );
    const heldAfterMove = texts(list);
    const newAfterMove = texts(parent.getElementsByTagName("A"));

    // Reinsert to blow away any cache; the held list must not change.
    for (const child of [child1, child2, child3, child4]) parent.appendChild(child);
    const heldAfterReinsert = texts(list);
    const newAfterReinsert = texts(parent.getElementsByTagName("A"));

    // A live node that already had a parent leaves it: once it belongs to the
    // parsed document it is no longer in the page's tree.
    const moved = document.createElement("em");
    document.body.appendChild(moved);
    const movedWasInPage = document.body.contains(moved);
    xml.documentElement!.appendChild(moved);

    return {
      inHtmlDoc,
      ownerContentTypes,
      adopted: parent.ownerDocument === xml,
      liveChildCount: parent.childNodes.length,
      heldAfterMove,
      newAfterMove,
      heldAfterReinsert,
      newAfterReinsert,
      movedWasInPage,
      movedLeftPage: moved.parentNode === null && !document.body.contains(moved),
      movedOwnerIsXml: moved.ownerDocument === xml,
    };
  });

  expect(result).toEqual({
    inHtmlDoc: ["xhtml:a", "A"],
    ownerContentTypes: ["text/xml", "text/xml", "text/xml", "text/xml", "text/xml"],
    adopted: true,
    liveChildCount: 4,
    heldAfterMove: ["xhtml:a", "A"],
    newAfterMove: ["xhtml:A", "A"],
    heldAfterReinsert: ["xhtml:a", "A"],
    newAfterReinsert: ["xhtml:A", "A"],
    movedWasInPage: true,
    movedLeftPage: true,
    movedOwnerIsXml: true,
  });
});

test("appending a parsed element into a parsed element is unchanged", async ({ page }) => {
  await setContent(page, PAGE);

  const result = await page.evaluate(() => {
    const xml = new DOMParser().parseFromString("<root/>", "text/xml");
    const root = xml.documentElement!;
    const host = xml.createElement("host");
    const child = xml.createElement("child");
    const text = xml.createTextNode("hi");
    root.appendChild(host);
    host.appendChild(child);
    host.appendChild(text);

    // Negative control: a live element appended to a live parent keeps the page
    // document and never becomes parser-owned.
    const liveParent = document.createElement("section");
    const liveChild = document.createElement("span");
    document.body.appendChild(liveParent);
    liveParent.appendChild(liveChild);

    return {
      childParentIsHost: child.parentNode === host,
      childOwnerIsXml: child.ownerDocument === xml,
      childInDocument: xml.getElementsByTagName("child").length,
      textParentIsHost: text.parentNode === host,
      textContent: host.textContent,
      liveParentIsBodyChild: liveParent.parentNode === document.body,
      liveChildOwnerIsPage: liveChild.ownerDocument === document,
      liveChildConnected: liveChild.isConnected,
    };
  });

  expect(result).toEqual({
    childParentIsHost: true,
    childOwnerIsXml: true,
    childInDocument: 1,
    textParentIsHost: true,
    textContent: "hi",
    liveParentIsBodyChild: true,
    liveChildOwnerIsPage: true,
    liveChildConnected: true,
  });
});

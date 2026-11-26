// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// DOM §4.2.4 "adopt" and HTML §4.12.3: insertion moves a fragment's children
// and leaves its node document alone. Template content belongs to the inert
// template document; a shadow root belongs to its host's document.
// Mirrors /dom/nodes/adoption.window.html.

import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("template content keeps its inert node document through insertion and adoption", async ({
  page,
}) => {
  await setContent(page, "<!doctype html><title>t</title><body></body>");

  const result = await page.evaluate(() => {
    // appendChild() and DocumentFragment with host.
    const templateContent = document.createElement("template").content;
    const contentChild = templateContent.appendChild(new Text("hi"));
    const contentOwner = templateContent.ownerDocument;
    document.body.appendChild(templateContent);
    const appendWithHost = {
      ownerIsLiveDocument: contentOwner === document,
      emptied: templateContent.childNodes.length === 0,
      childAdopted: contentChild.ownerDocument === document,
      ownerStable: templateContent.ownerDocument === contentOwner,
    };

    // adoptNode() and DocumentFragment with host.
    const adoptContent = document.createElement("template").content;
    const adoptChild = adoptContent.appendChild(new Text("hi"));
    const adoptResult = document.adoptNode(adoptContent);
    const adoptWithHost = {
      returned: adoptResult === adoptContent,
      childCount: adoptContent.childNodes.length,
      childAdopted: adoptChild.ownerDocument === document,
      fragmentAdopted: adoptContent.ownerDocument === document,
    };

    // Negative controls: ordinary nodes stay live, and templates in one document
    // share a single inert document, including nested templates.
    const plainElement = document.createElement("div");
    const templateA = document.createElement("template");
    const templateB = document.createElement("template");
    const nestedTemplate = document.createElement("template");
    templateA.content.appendChild(nestedTemplate);
    const negative = {
      plainElementIsLive: plainElement.ownerDocument === document,
      templatesShareInertDocument:
        templateA.content.ownerDocument === templateB.content.ownerDocument,
      inertDocumentIsNotLive: templateA.content.ownerDocument !== document,
      nestedTemplateSharesInertDocument:
        nestedTemplate.content.ownerDocument === templateA.content.ownerDocument,
    };

    return { appendWithHost, adoptWithHost, negative };
  });

  expect(result).toEqual({
    appendWithHost: {
      ownerIsLiveDocument: false,
      emptied: true,
      childAdopted: true,
      ownerStable: true,
    },
    adoptWithHost: {
      returned: true,
      childCount: 1,
      childAdopted: true,
      fragmentAdopted: true,
    },
    negative: {
      plainElementIsLive: true,
      templatesShareInertDocument: true,
      inertDocumentIsNotLive: true,
      nestedTemplateSharesInertDocument: true,
    },
  });
}, 120_000);

test("a plain fragment from a detached document is emptied into the page", async ({ page }) => {
  await setContent(page, "<!doctype html><title>t</title><body></body>");

  const result = await page.evaluate(() => {
    // appendChild() and DocumentFragment.
    const doc = new Document();
    const fragment = doc.createDocumentFragment();
    const child = fragment.appendChild(new Text("hi"));
    const ownerBefore = fragment.ownerDocument === doc;
    document.body.appendChild(fragment);
    const appendFragment = {
      ownerBefore,
      emptied: fragment.childNodes.length === 0,
      childAdopted: child.ownerDocument === document,
      ownerStable: fragment.ownerDocument === doc,
    };

    // adoptNode() and DocumentFragment.
    const adoptDoc = new Document();
    const adoptFragment = adoptDoc.createDocumentFragment();
    const adoptChild = adoptFragment.appendChild(new Text("hi"));
    document.adoptNode(adoptFragment);
    const adoptFragmentResult = {
      childCount: adoptFragment.childNodes.length,
      childAdopted: adoptChild.ownerDocument === document,
      fragmentAdopted: adoptFragment.ownerDocument === document,
    };

    return { appendFragment, adoptFragmentResult };
  });

  expect(result).toEqual({
    appendFragment: {
      ownerBefore: true,
      emptied: true,
      childAdopted: true,
      ownerStable: true,
    },
    adoptFragmentResult: {
      childCount: 1,
      childAdopted: true,
      fragmentAdopted: true,
    },
  });
}, 120_000);

test("a shadow root takes its host's node document and cannot be adopted", async ({ page }) => {
  await setContent(page, "<!doctype html><title>t</title><body></body>");

  const result = await page.evaluate(() => {
    // appendChild() and ShadowRoot.
    const doc = new Document();
    const host = doc.createElementNS("http://www.w3.org/1999/xhtml", "div");
    const root = host.attachShadow({ mode: "closed" });
    const child = root.appendChild(new Text("hi"));
    const ownerBefore = root.ownerDocument === doc;
    document.body.appendChild(root);
    const appendShadowRoot = {
      ownerBefore,
      emptied: root.childNodes.length === 0,
      childAdopted: child.ownerDocument === document,
      ownerStable: root.ownerDocument === doc,
    };

    // adoptNode() and ShadowRoot: a shadow root is a HierarchyRequestError.
    const adoptDoc = new Document();
    const adoptHost = adoptDoc.createElementNS("http://www.w3.org/1999/xhtml", "div");
    const adoptRoot = adoptHost.attachShadow({ mode: "closed" });
    let adoptError: string | null = null;
    try {
      document.adoptNode(adoptRoot);
    } catch (error) {
      adoptError = error instanceof DOMException ? error.name : String(error);
    }

    return { appendShadowRoot, adoptError };
  });

  expect(result).toEqual({
    appendShadowRoot: {
      ownerBefore: true,
      emptied: true,
      childAdopted: true,
      ownerStable: true,
    },
    adoptError: "HierarchyRequestError",
  });
}, 120_000);

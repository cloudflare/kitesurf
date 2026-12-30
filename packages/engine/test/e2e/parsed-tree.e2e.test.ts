// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";

// A sanitizer in the way of the common ones. It looks members up on prototypes, which markup cannot
// shadow, and removes nodes while an iterator is on them.
const SANITIZER = `
  const find = (object, name) => {
    const own = Object.getOwnPropertyDescriptor(object, name);
    if (!own) return find(Object.getPrototypeOf(object), name);
    return (node, ...args) => Reflect.apply(own.get || own.value, node, args);
  };
  const [cloneNode, remove, getNextSibling, getChildNodes, getParentNode, getAttributes, dropAttr] =
    ["cloneNode", "remove", "nextSibling", "childNodes", "parentNode", "attributes",
      "removeAttributeNode"].map((name) => find(Element.prototype, name));
  const { createNodeIterator, createDocumentFragment, getElementsByTagName } = document;
  const ALLOWED =
    ["#text", "body", "p", "a", "b", "i", "svg", "path", "template", "form", "input"];
  const NAMESPACES = ["http://www.w3.org/1999/xhtml", "http://www.w3.org/2000/svg"];
  const forceRemove = (node) => {
    try { getParentNode(node).removeChild(node); } catch { remove(node); }
  };
  const keepContent = (node) => {
    const parent = getParentNode(node);
    const children = getChildNodes(node);
    for (let i = children.length - 1; i >= 0; i--) {
      parent.insertBefore(cloneNode(children[i], true), getNextSibling(node));
    }
  };
  const cleanAttributes = (node) => {
    const { attributes } = node;
    for (let i = attributes ? attributes.length : 0; i--;) {
      const { name, value } = attributes[i];
      if (/^on/.test(name) || /javascript:/.test(value)) dropAttr(node, attributes[i]);
    }
  };
  // A control of a form shadows the form's member of that name.
  // Members that read the same in two ways are the form's own.
  const isShadowed = (node) => node.nodeName === "FORM" && (
    node.attributes !== getAttributes(node) || node.childNodes !== getChildNodes(node) ||
    typeof node.removeAttributeNode !== "function");
  const clean = (root) => {
    const shown = NodeFilter.SHOW_ELEMENT | NodeFilter.SHOW_COMMENT | NodeFilter.SHOW_TEXT;
    const iterator = createNodeIterator.call(root.ownerDocument || root, root, shown, null);
    for (let node = iterator.nextNode(); node; node = iterator.nextNode()) {
      const name = node.nodeName.toLowerCase();
      const isForeign = node instanceof Element && !NAMESPACES.includes(node.namespaceURI);
      if (!ALLOWED.includes(name) || isForeign || isShadowed(node)) {
        if (name !== "script" && !isShadowed(node)) keepContent(node);
        forceRemove(node);
        continue;
      }
      cleanAttributes(node);
      if (node.content instanceof DocumentFragment) clean(node.content);
    }
    return root;
  };
`;

const DIRTY =
  `<p onclick="evil()">a<font>b<i>c</i></font></p><script>evil()</script>` +
  `<img src="x:" onerror="evil()"><a href="javascript:evil()" title="t">d</a><!--e-->` +
  `<svg onload="evil()"><path d="M0 0"></path><script>evil()</script></svg>` +
  `<form onsubmit="evil()"><input onfocus="evil()" name="q"></form>` +
  `<template><b onclick="evil()">g</b><script>evil()</script></template><p>z</p>`;
const CLEAN =
  `<p>ab<i>c</i></p><a title="t">d</a><svg><path d="M0 0"></path></svg>` +
  `<form><input name="q"></form>` +
  `<template><b>g</b></template><p>z</p>`;

// Markup goes into the page's own script, where a closing script tag would end it.
// The escape means the same in a string.
const inScript = (value: unknown): string => JSON.stringify(value).replace(/<\//g, "<\\/");

test("a sanitizer cleans a parsed document like one of the page", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><body><p>page</p><script>
      ${SANITIZER}
      const dirty = ${inScript(DIRTY)};
      const documents = {
        parsed: () => new DOMParser().parseFromString(dirty, "text/html"),
        created: () => {
          const created = document.implementation.createHTMLDocument("");
          created.body.innerHTML = dirty;
          return created;
        },
        imported: () => {
          const parsed = new DOMParser().parseFromString("", "text/html");
          const box = document.createElement("div");
          box.innerHTML = dirty.replace(/onerror/, "data-error");
          void box.querySelector("template").content;
          const copy = parsed.importNode(box, true);
          while (copy.firstChild) parsed.body.appendChild(copy.firstChild);
          return parsed;
        },
      };
      globalThis.__result = Object.fromEntries(Object.entries(documents).map(([kind, make]) => {
        const body = clean(getElementsByTagName.call(make(), "body")[0]);
        const html = body.innerHTML;
        const fragment = createDocumentFragment.call(body.ownerDocument);
        while (body.firstChild) fragment.appendChild(body.firstChild);
        const box = document.body.appendChild(document.createElement("div"));
        box.append(fragment);
        return [kind, [html, box.innerHTML]];
      }));
      globalThis.__page = document.querySelectorAll("p").length;
    </script></body>`,
  );
  const cleaned = [CLEAN, CLEAN];
  expect(await page.evaluate("globalThis.__result")).toEqual({
    parsed: cleaned,
    created: cleaned,
    imported: cleaned,
  });
  expect(await page.evaluate("globalThis.__page")).toBe(1 + 3 * 2);
}, 60_000);

test("template code reads the content of a parsed template", async ({ page }) => {
  await setContent(page, `<!doctype html><body><ul></ul></body>`);
  const result = await page.evaluate(() => {
    const markup = "<template><li>a</li><li>b</li></template>";
    const doc = new DOMParser().parseFromString(markup, "text/html");
    const template = doc.querySelector("template")!;
    const { content } = template;
    const list = document.querySelector("ul")!;
    list.append(content.cloneNode(true));
    list.append(document.importNode(template, true).content);
    content.firstElementChild!.remove();
    template.innerHTML += "<li>c</li>";
    list.append(content);
    return {
      isSame: template.content === content,
      children: [template.childNodes.length, content.childNodes.length],
      left: template.outerHTML,
      list: list.textContent,
      isItem: list.firstElementChild instanceof HTMLLIElement,
    };
  });
  expect(result).toEqual({
    isSame: true,
    children: [0, 0],
    left: "<template></template>",
    list: "ababbc",
    isItem: true,
  });
}, 60_000);

// Readers work on a parsed copy of the page: they rename elements, drop and join them, and only
// then show the result.
test("a reader rewrites a parsed article before it shows it", async ({ page }) => {
  await setContent(page, "<!doctype html><body></body>");
  const result = await page.evaluate(() => {
    const doc = new DOMParser().parseFromString(
      `<article><FONT Color="red" id="f">a</FONT><div class="x y">b<br><br>c</div>` +
        `<aside>d</aside></article>`,
      "text/html",
    );
    const font = doc.getElementsByTagName("FONT")[0]!;
    const span = doc.createElement("span");
    while (font.firstChild) span.appendChild(font.firstChild);
    font.parentNode!.replaceChild(span, font);
    for (const attribute of Array.from(font.attributes)) {
      span.setAttributeNode(attribute.cloneNode() as Attr);
    }
    const block = doc.getElementsByClassName("y x")[0]!;
    const after = block.firstChild!.nextSibling as Element;
    const isBreak = after.matches("br") && after.nextElementSibling!.closest("div") === block;
    after.nextElementSibling!.remove();
    after.replaceWith(doc.createElement("hr"), "-");
    block.toggleAttribute("Hidden");
    block.nextElementSibling!.insertAdjacentHTML("beforebegin", "<em>e</em>");
    block.nextElementSibling!.nextElementSibling!.remove();
    doc.body.firstElementChild!.normalize();
    return { isBreak, html: doc.body.innerHTML, root: block.getRootNode() === doc };
  });
  expect(result).toEqual({
    isBreak: true,
    html:
      `<article><span color="red" id="f">a</span>` +
      `<div class="x y" hidden="">b<hr>-c</div><em>e</em></article>`,
    root: true,
  });
}, 60_000);

test("a feed's elements answer to their names with a prefix", async ({ page }) => {
  await setContent(page, "<!doctype html><body></body>");
  const result = await page.evaluate(() => {
    const media = "http://search.yahoo.com/mrss/";
    const doc = new DOMParser().parseFromString(
      `<rss xmlns:media="${media}"><channel><item><title>t</title><media:content url="u"/>` +
        `</item></channel></rss>`,
      "text/xml",
    );
    const item = doc.getElementsByTagName("item").item(0)!;
    return {
      qualified: doc.getElementsByTagName("media:content").length,
      local: doc.getElementsByTagName("content").length,
      namespace: item.getElementsByTagNameNS(media, "content").length,
      anyNamespace: item.getElementsByTagNameNS("*", "content")[0]!.getAttribute("url"),
      selector: doc.querySelectorAll("content").length,
      escaped: doc.querySelectorAll("media\\:content").length,
      case: doc.getElementsByTagName("Item").length,
    };
  });
  expect(result).toEqual({
    qualified: 1,
    local: 0,
    namespace: 1,
    anyNamespace: "u",
    selector: 1,
    escaped: 0,
    case: 0,
  });
}, 60_000);

test("markup set in a parsed XML document is XML in the scope of its place", async ({ page }) => {
  await setContent(page, "<!doctype html><body></body>");
  const result = await page.evaluate(() => {
    const doc = new DOMParser().parseFromString(
      `<svg xmlns="http://www.w3.org/2000/svg" xmlns:i="urn:i"><g/></svg>`,
      "image/svg+xml",
    );
    const group = doc.querySelector("g")!;
    group.innerHTML = `<linearGradient/><i:meta/>`;
    let error = "";
    try {
      group.innerHTML = "<path>";
    } catch (thrown) {
      error = (thrown as Error).name;
    }
    const names = Array.from(group.children, (child) => `${child.nodeName} ${child.namespaceURI}`);
    return { names, error };
  });
  expect(result).toEqual({
    names: ["linearGradient http://www.w3.org/2000/svg", "i:meta urn:i"],
    error: "SyntaxError",
  });
}, 60_000);

test("a loop that empties a live list of a parsed document ends", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><body><script>
      const markup = "<p><b>1</b><b>2</b><i>3</i></p><b>4</b>";
      const doc = new DOMParser().parseFromString(markup, "text/html");
      const found = doc.getElementsByTagName("b");
      while (found[0]) found[0].parentNode.removeChild(found[0]);
      const left = doc.body.innerHTML;
      const { childNodes, children } = doc.body;
      while (childNodes.length > 0) document.body.appendChild(childNodes[0]);
      globalThis.__result = {
        left,
        after: [doc.body.innerHTML, children.length, doc.body.childNodes === childNodes],
        moved: document.body.lastElementChild.outerHTML,
      };
    </script></body>`,
  );
  expect(await page.evaluate("globalThis.__result")).toEqual({
    left: "<p><i>3</i></p>",
    after: ["", 0, true],
    moved: "<p><i>3</i></p>",
  });
}, 60_000);

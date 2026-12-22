// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";

// Page code runs in another engine than evaluate(), so each case is a script of the page.
// It leaves what it found for the test.
async function run(page: Parameters<typeof setContent>[0], script: string): Promise<unknown> {
  await setContent(page, `<!doctype html><body><input id="own"><script>${script}</script></body>`);
  return page.evaluate("globalThis.__result");
}

const FETCHED =
  `<!doctype html><base href="https://site.test/shop/"><title>Shop</title>` +
  `<meta name="description" content="Things"><link rel="next" href="?page=2">` +
  `<body><h1 lang="pt" title="t">S</h1><a href="item/1#top">one</a><a>none</a>` +
  `<img src="/i.png" alt="i" width="30">` +
  `<form action="cart" method="POST"><input type="hidden" name="csrf" value="token">` +
  `<input type="checkbox" name="gift" checked><select name="size"><option value="s">S</option>` +
  `<option value="m" selected>M</option></select><textarea name="note">n</textarea></form>` +
  `<table><tr><th>a</th><th>b</th></tr><tr><td>1</td><td>2</td></tr></table></body>`;

test("a script reads a fetched page through the properties of its elements", async ({ page }) => {
  const result = await run(
    page,
    `const doc = new DOMParser().parseFromString(${JSON.stringify(FETCHED)}, "text/html");
    const find = (selector) => doc.querySelector(selector);
    const form = find("form");
    const [link, empty] = doc.querySelectorAll("a");
    globalThis.__result = {
      links: [link.href, link.pathname, link.hash, empty.href, find("link").href, find("link").rel],
      heading: [find("h1").title, find("h1").lang, find("h1").hidden],
      meta: find("meta").content,
      image: [find("img").src, find("img").alt, find("img").width],
      form: [form.action, form.method, form.elements.length, form.elements.csrf.value],
      select: [find("select").value, find("select").selectedIndex, find("option").text],
      controls: [find("[name=gift]").checked, find("textarea").value, find("input").form === form],
      entries: [...new FormData(form)].map((entry) => entry.join("=")),
      table: [...find("table").rows].map((row) => [...row.cells].map((cell) => cell.innerText)),
    };`,
  );
  expect(result).toEqual({
    links: [
      "https://site.test/shop/item/1#top",
      "/shop/item/1",
      "#top",
      "",
      "https://site.test/shop/?page=2",
      "next",
    ],
    heading: ["t", "pt", false],
    meta: "Things",
    image: ["https://site.test/i.png", "i", 30],
    form: ["https://site.test/shop/cart", "post", 4, "token"],
    select: ["m", 1, "S"],
    controls: [true, "n", true],
    entries: ["csrf=token", "gift=on", "size=m", "note=n"],
    table: [
      ["a", "b"],
      ["1", "2"],
    ],
  });
}, 60_000);

test("a parsed element is an instance of its interface", async ({ page }) => {
  const result = await run(
    page,
    `const doc = new DOMParser().parseFromString(
      "<a>x</a><section></section><video></video><x-y></x-y><svg></svg>", "text/html");
    const classes = [HTMLElement, HTMLAnchorElement, HTMLMediaElement, HTMLUnknownElement, Element];
    const kinds = (node) => classes.filter((one) => node instanceof one).map((one) => one.name);
    const nodes = [...doc.body.children].map((node) => [node.localName, kinds(node)]);
    const { value } = Object.getOwnPropertyDescriptors(HTMLInputElement.prototype);
    const input = doc.createElement("input");
    value.set.call(input, "typed");
    globalThis.__result = {
      nodes: Object.fromEntries(nodes),
      text: kinds(doc.querySelector("a").firstChild),
      name: [Object.prototype.toString.call(doc.querySelector("a")), input.constructor.name],
      value: [value.get.call(input), input.value, own.value],
      page: kinds(document.body),
    };`,
  );
  expect(result).toEqual({
    nodes: {
      a: ["HTMLElement", "HTMLAnchorElement", "Element"],
      section: ["HTMLElement", "Element"],
      video: ["HTMLElement", "HTMLMediaElement", "Element"],
      "x-y": ["HTMLElement", "Element"],
      svg: ["Element"],
    },
    text: [],
    name: ["[object HTMLAnchorElement]", "HTMLInputElement"],
    value: ["typed", "typed", ""],
    page: ["HTMLElement", "Element"],
  });
}, 60_000);

test("a control shows in the page what a script set before the move", async ({ page }) => {
  const result = await run(
    page,
    `const doc = new DOMParser().parseFromString(
      '<form><input name="t"><input name="c" type="checkbox"><select name="s"><option>a</option>' +
      '<option>b</option></select></form>', "text/html");
    const form = doc.querySelector("form");
    const { t, c, s } = Object.fromEntries([...form.elements].map((one) => [one.name, one]));
    t.value = "typed";
    c.checked = true;
    s.value = "b";
    document.body.append(form);
    globalThis.__result = {
      state: [t.value, c.checked, s.value, form.elements.length],
      attributes: [t.hasAttribute("value"), c.hasAttribute("checked")],
      own: own.value,
      entries: [...new FormData(form)].map((entry) => entry.join("=")),
    };`,
  );
  expect(result).toEqual({
    state: ["typed", true, "b", 3],
    attributes: [false, false],
    own: "",
    entries: ["t=typed", "c=on", "s=b"],
  });
}, 60_000);

test("URLs of a parsed document without a base are those of the page", async ({ page }) => {
  const result = await run(
    page,
    `const doc = new DOMParser().parseFromString('<a href="x"></a>', "text/html");
    const link = document.createElement("a");
    link.href = "x";
    const first = [doc.baseURI === document.URL, doc.querySelector("a").href === link.href];
    const base = doc.head.appendChild(doc.createElement("base"));
    base.setAttribute("href", "https://other.test/a/");
    const second = [doc.baseURI, doc.querySelector("a").href];
    base.remove();
    globalThis.__result = [first, second, doc.baseURI === document.URL];`,
  );
  expect(result).toEqual([[true, true], ["https://other.test/a/", "https://other.test/a/x"], true]);
}, 60_000);

test("a document that a script creates has no URL to resolve against", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><base href="https://base.test/dir/"><body><script>
      const made = document.implementation.createHTMLDocument("");
      made.body.innerHTML = '<a href="/x"></a><a href="y"></a>';
      const hrefs = () => Array.from(made.querySelectorAll("a"), (link) => link.href);
      const parsed = new DOMParser().parseFromString("<p></p>", "text/html");
      const first = [made.URL, made.baseURI, ...hrefs()];
      made.head.innerHTML = '<base href="https://made.test/a/">';
      const page = document.createElement("a");
      page.href = "x";
      globalThis.__result = {
        first,
        second: hrefs(),
        page: page.href,
        parsed: parsed.baseURI === document.URL,
      };
    </script></body>`,
  );
  expect(await page.evaluate("globalThis.__result")).toEqual({
    first: ["about:blank", "about:blank", "/x", "y"],
    second: ["https://made.test/x", "https://made.test/a/y"],
    page: "https://base.test/dir/x",
    parsed: true,
  });
}, 60_000);

test("a parsed image is complete without a picture", async ({ page }) => {
  const result = await run(
    page,
    `const doc = new DOMParser().parseFromString(
      "<img src=i.png width=30px height=20>", "text/html");
    const { width, height, naturalWidth, complete, currentSrc } = doc.querySelector("img");
    globalThis.__result = [width, height, naturalWidth, complete, currentSrc];`,
  );
  expect(result).toEqual([30, 20, 0, true, ""]);
}, 60_000);

test("a copy of a parsed control has what a script set on it", async ({ page }) => {
  const result = await run(
    page,
    `const markup = "<p><input value=a><textarea>x</textarea><input type=checkbox></p>";
    const doc = new DOMParser().parseFromString(markup, "text/html");
    const read = (root) => {
      const [text, area, box] = root.children;
      return [text.value, area.value, box.checked, text.getAttribute("value")].join();
    };
    const [text, area, box] = doc.body.firstChild.children;
    text.value = "t";
    area.value = "tt";
    box.checked = true;
    globalThis.__result = [
      read(doc.body.firstChild.cloneNode(true)),
      read(document.importNode(doc.body.firstChild, true)),
      text.cloneNode().value,
      read(doc.importNode(doc.body.firstChild, true)),
      read(document.body.appendChild(doc.body.firstChild)),
    ];`,
  );
  const kept = "t,tt,true,a";
  expect(result).toEqual([kept, kept, "t", kept, kept]);
}, 60_000);

test("the controls of a parsed form come before its members", async ({ page }) => {
  const result = await run(
    page,
    `const find = (object, name) => Object.getOwnPropertyDescriptor(object, name)?.get ??
      find(Object.getPrototypeOf(object), name);
    const markup = "<form><input name=username><input name=attributes><input name=action></form>";
    const doc = new DOMParser().parseFromString(markup, "text/html");
    const form = doc.querySelector("form");
    const names = ["username", "attributes", "action"].map((name) => form[name].name);
    const { length } = find(Element.prototype, "attributes").call(form);
    document.body.append(form);
    globalThis.__result = [
      names, length, form.parentNode === document.body, form.username.name, form.nodeName,
    ];`,
  );
  expect(result).toEqual([["username", "attributes", "action"], 0, true, "username", "FORM"]);
}, 60_000);

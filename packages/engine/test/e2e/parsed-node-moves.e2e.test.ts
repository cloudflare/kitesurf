// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";

// Page code runs in another engine than evaluate(), so each case is a script of the page.
// It leaves what it found for the test.
async function run(page: Parameters<typeof setContent>[0], script: string): Promise<unknown> {
  await setContent(
    page,
    `<!doctype html><body><script>
      const parse = (html) => new DOMParser().parseFromString(html, "text/html");
      ${script}
    </script></body>`,
  );
  return page.evaluate("globalThis.__result");
}

test("a custom element of the page lives on in a parsed document and back", async ({ page }) => {
  const result = await run(
    page,
    `const log = [];
    class Card extends HTMLElement {
      #count = 0;
      constructor() { super(); log.push("made"); }
      connectedCallback() { log.push("connected " + (this.ownerDocument === document)); }
      disconnectedCallback() { log.push("disconnected"); }
      adoptedCallback(from, to) { log.push("adopted " + (to === document)); }
      setAttribute(name, value) { super.setAttribute(name, value + "!"); }
      count() { this.innerHTML = "<b>" + ++this.#count + "</b>"; return this.querySelector("b"); }
    }
    customElements.define("x-card", Card);
    const card = document.createElement("x-card");
    document.body.append(card);
    const doc = parse("<p></p>");
    log.push("in");
    doc.body.append(card);
    card.setAttribute("title", "t");
    const there = [
      card instanceof Card, card instanceof HTMLElement, card.constructor === Card,
      card.count().textContent, card.getAttribute("title"), doc.body.lastChild === card,
    ];
    log.push("back");
    document.body.append(card);
    globalThis.__result = {
      log,
      there,
      here: [card instanceof Card, card.count().textContent, document.body.lastChild === card],
      left: doc.body.innerHTML,
    };`,
  );
  expect(result).toEqual({
    log: [
      "made",
      "connected true",
      "in",
      "disconnected",
      "adopted false",
      "connected false",
      "back",
      "disconnected",
      "adopted true",
      "connected true",
    ],
    there: [true, true, true, "1", "t!", true],
    here: [true, "2", true],
    left: "<p></p>",
  });
}, 60_000);

test("a script of the page runs once, when it first gets into the page", async ({ page }) => {
  const result = await run(
    page,
    `globalThis.ran = [];
    const script = (id) => {
      const made = document.createElement("script");
      made.textContent = "ran.push(" + id + ")";
      return made;
    };
    const counts = [];
    const put = (node, place) => { place.append(node); counts.push(ran.length); };
    const doc = parse("");
    const [first, second] = [script(1), script(2)];
    put(first, doc.body);
    put(first, document.body);
    put(second, document.body);
    put(second, doc.body);
    put(second, document.body);
    put(parse("<body><script>ran.push(3)<\\/script>").body.firstChild, document.body);
    globalThis.__result = counts;`,
  );
  expect(result).toEqual([0, 1, 2, 2, 2, 2]);
}, 60_000);

// Libraries that load parts of a page parse a response, put scripts of their own in place of the
// inert ones, and then insert what they have.
test("scripts put into the content of a parsed template run in the page", async ({ page }) => {
  const result = await run(
    page,
    `globalThis.ran = [];
    const { content } = parse("<template><p>a</p><script>ran.push(1)<\\/script></template>").head
      .firstChild;
    for (const inert of content.querySelectorAll("script")) {
      const script = document.createElement("script");
      script.textContent = inert.textContent;
      inert.parentNode.insertBefore(script, inert);
      inert.remove();
    }
    const added = [...content.childNodes];
    document.body.append(content);
    globalThis.__result = [ran, added.every((node) => node.isConnected), content.childNodes.length];`,
  );
  expect(result).toEqual([[1], true, 0]);
}, 60_000);

test("a page node keeps what a script gave it in a parsed document", async ({ page }) => {
  const result = await run(
    page,
    `const holder = document.createElement("div");
    holder.innerHTML =
      '<form><input name="q"></form><template><i>t</i></template><p style="color: red">x</p>';
    document.body.append(holder);
    const [form, template, text] = holder.children;
    const { content } = template;
    const { style, classList } = text;
    const heard = [];
    text.onclick = () => heard.push(text.ownerDocument === document);
    form.elements.q.value = "typed";
    holder.stored = { kept: true };
    const doc = parse("");
    doc.body.append(holder);
    text.click?.();
    text.dispatchEvent(new Event("click"));
    style.width = "1px";
    classList.add("a");
    const there = {
      same: [doc.body.firstChild === holder, holder.children[0] === form, template.content === content],
      stored: holder.stored,
      value: form.elements.q.value,
      html: text.outerHTML,
      content: content.textContent,
      page: document.querySelectorAll("form, template, p").length,
    };
    document.body.append(holder);
    text.dispatchEvent(new Event("click"));
    globalThis.__result = {
      ...there,
      heard,
      here: [holder.isConnected, form.elements.q.value, template.innerHTML, form.q === form.elements.q],
    };`,
  );
  expect(result).toEqual({
    same: [true, true, true],
    stored: { kept: true },
    value: "typed",
    html: '<p style="color: red; width: 1px;" class="a">x</p>',
    content: "t",
    page: 0,
    heard: [false, true],
    here: [true, "typed", "<i>t</i>", true],
  });
}, 60_000);

// The parsed document counts its nodes from zero, as the page does, so the box gets the id that
// some other node of the page has.
test("an observer does not take a moved node for another one of the page", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><style>div { width: 50px; height: 50px }</style><body><div id="own"></div>
    <script>
      const sizes = [];
      const box = document.body.appendChild(document.createElement("div"));
      const observer = new ResizeObserver((entries) => {
        for (const { contentRect } of entries) sizes.push(contentRect.width);
        if (sizes.length === 1) {
          const doc = new DOMParser().parseFromString("<b></b>".repeat(3), "text/html");
          doc.body.append(box);
        }
      });
      observer.observe(box);
      globalThis.__sizes = sizes;
    </script></body>`,
  );
  await expect.poll(() => page.evaluate("globalThis.__sizes.length"), { timeout: 10_000 }).toBe(2);
  expect(await page.evaluate("globalThis.__sizes")).toEqual([50, 0]);
}, 60_000);

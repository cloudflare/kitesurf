// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";

// https://html.spec.whatwg.org/#custom-elements-customized-builtin-example
test("a parsed button with an is attribute gets its class and its behaviour", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><body>
    <button is="x-toggle" aria-controls="menu">menu</button><div id="menu" hidden>items</div>
    <script>
      customElements.define("x-toggle", class extends HTMLButtonElement {
        #open = false;
        static observedAttributes = ["aria-controls"];
        attributeChangedCallback(name, old, value) { this.menu = document.getElementById(value); }
        connectedCallback() { this.addEventListener("click", () => this.toggle()); }
        toggle() {
          this.#open = !this.#open;
          this.menu.hidden = !this.#open;
        }
      }, { extends: "button" });
    </script></body>`,
  );
  await page.click("button");
  expect(await page.evaluate(() => document.getElementById("menu")!.hidden)).toBe(false);
});

const INTERFACES = {
  a: "HTMLAnchorElement",
  article: "HTMLElement",
  canvas: "HTMLCanvasElement",
  details: "HTMLDetailsElement",
  form: "HTMLFormElement",
  img: "HTMLImageElement",
  input: "HTMLInputElement",
  li: "HTMLLIElement",
  select: "HTMLSelectElement",
  tr: "HTMLTableRowElement",
};

// The page runs its own script, as a site does; each failure names the tag and the way.
test("every way to make a customized built-in element runs its class", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><body><script>
      const failures = [];
      const removed = [];
      for (const [tag, name] of Object.entries(${JSON.stringify(INTERFACES)})) {
        const is = "x-" + tag;
        class Custom extends window[name] {
          made = tag;
          disconnectedCallback() { removed.push(tag); }
        }
        customElements.define(is, Custom, { extends: tag });
        const check = (ok, what) => { if (!ok) failures.push(tag + " " + what); };
        const isCustom = (element, how) =>
          check(element instanceof Custom && element.made === tag, how);

        const created = document.createElement(tag, { is });
        isCustom(created, "createElement");
        isCustom(new Custom(), "new");
        isCustom(created.cloneNode(), "cloneNode");
        isCustom(document.importNode(created, false), "importNode");
        check(created.localName === tag, "localName");
        check(!created.hasAttribute("is") && created.attributes.length === 0, "no attribute");
        for (const element of [created, created.cloneNode(), created.cloneNode(true)]) {
          check(element.outerHTML.startsWith("<" + tag + ' is="' + is + '"'), "outerHTML");
        }

        const box = document.createElement(tag === "tr" ? "tbody" : "div");
        document.body.append(box);
        box.innerHTML = "<" + tag + ' is="' + is + '"></' + tag + ">";
        isCustom(box.firstElementChild, "innerHTML");
        box.remove();
      }
      globalThis.__result = { failures, removed };
    </script></body>`,
  );
  expect(await page.evaluate("globalThis.__result")).toEqual({
    failures: [],
    removed: Object.keys(INTERFACES),
  });
});

test("a class has to extend the interface of its built-in element", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><body><script>
      const nameOf = (run) => {
        try {
          run();
          return "no error";
        } catch (error) {
          return error.name;
        }
      };
      window.addEventListener("error", (event) => event.preventDefault());
      class Wrong extends HTMLDivElement {}
      class Undefined extends HTMLDivElement {}
      customElements.define("x-wrong", Wrong, { extends: "p" });
      const defineHyphen = () =>
        customElements.define("x-h", class extends HTMLElement {}, { extends: "x-a" });
      globalThis.__result = {
        wrong: nameOf(() => new Wrong()),
        upgraded: document.createElement("p", { is: "x-wrong" }) instanceof Wrong,
        undefined: nameOf(() => new Undefined()),
        hyphen: nameOf(defineHyphen),
        length: customElements.define.length,
      };
    </script></body>`,
  );
  expect(await page.evaluate("globalThis.__result")).toEqual({
    wrong: "TypeError",
    upgraded: false,
    undefined: "TypeError",
    hyphen: "NotSupportedError",
    length: 2,
  });
});

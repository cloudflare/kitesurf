// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// The translate attribute sets a per-element translation mode that descendants
// inherit. Only HTML elements participate, and only "" / "yes" / "no" (ASCII
// case-insensitive) are valid.
// https://html.spec.whatwg.org/multipage/dom.html#the-translate-attribute
import { expect, test } from "./harness";
import { setContent } from "./set-content";

const MARKUP = `<!doctype html>
<div id="default"></div>
<div id="empty" translate=""></div>
<div id="yes" translate="yes"></div>
<div id="yes-mixed" translate="YeS"></div>
<div id="no" translate="no"></div>
<div id="no-mixed" translate="No"></div>
<div id="invalid" translate="no">
  <span id="plain-child"></span>
  <span id="maybe" translate="maybe"></span>
  <span id="long-s" translate="ye\u017f"></span>
</div>
<div id="html-no" translate="no">
  <svg><foreignObject><div id="through-svg"></div></foreignObject></svg>
</div>
<svg translate="no"><foreignObject><div id="svg-attribute"></div></foreignObject></svg>
<div id="shadow-host" translate="no"></div>`;

test("translate resolves the nearest HTML ancestor's mode", async ({ page }) => {
  await setContent(page, MARKUP);

  const modes = await page.evaluate(() => {
    const read = (id: string): boolean => {
      const el = document.getElementById(id);
      if (!el) throw new Error(`#${id} missing from the fixture page`);
      return el.translate;
    };

    const detached = document.createElement("div");
    const fragment = document.createDocumentFragment();
    const fragmentChild = document.createElement("div");
    fragment.appendChild(fragmentChild);

    const shadowHost = document.getElementById("shadow-host");
    if (!shadowHost) throw new Error("#shadow-host missing from the fixture page");
    const shadowChild = document.createElement("div");
    shadowHost.attachShadow({ mode: "open" }).appendChild(shadowChild);

    return {
      default: read("default"),
      empty: read("empty"),
      yes: read("yes"),
      yesMixed: read("yes-mixed"),
      no: read("no"),
      noMixed: read("no-mixed"),
      plainChild: read("plain-child"),
      maybe: read("maybe"),
      longS: read("long-s"),
      throughSvg: read("through-svg"),
      svgAttribute: read("svg-attribute"),
      detached: detached.translate,
      fragment: fragmentChild.translate,
      shadow: shadowChild.translate,
      documentElement: document.documentElement.translate,
    };
  });

  expect(modes).toEqual({
    default: true,
    empty: true,
    yes: true,
    yesMixed: true,
    no: false,
    noMixed: false,
    plainChild: false,
    maybe: false,
    longS: false,
    throughSvg: false,
    svgAttribute: true,
    detached: true,
    fragment: true,
    shadow: true,
    documentElement: true,
  });
});

test("translate writes yes and no to the content attribute", async ({ page }) => {
  await setContent(page, "<!doctype html><div id='subject'></div>");

  const written = await page.evaluate(() => {
    const el = document.getElementById("subject");
    if (!el) throw new Error("#subject missing from the fixture page");

    el.translate = false;
    const no = { attribute: el.getAttribute("translate"), value: el.translate };
    el.translate = true;
    return { no, yes: { attribute: el.getAttribute("translate"), value: el.translate } };
  });

  expect(written).toEqual({
    no: { attribute: "no", value: false },
    yes: { attribute: "yes", value: true },
  });
});

test("translate stays an accessor while draggable and spellcheck stay reflected booleans", async ({
  page,
}) => {
  await setContent(page, "<!doctype html><div id='subject'></div>");

  const controls = await page.evaluate(() => {
    const el = document.getElementById("subject");
    if (!el) throw new Error("#subject missing from the fixture page");
    // The page realm exposes the shim's prototype through one inherited layer,
    // so the accessor lives on the prototype that HTMLElement.prototype
    // inherits from, not on HTMLElement.prototype itself.
    let translateDescriptor: PropertyDescriptor | undefined;
    for (let p: object | null = HTMLElement.prototype; p; p = Object.getPrototypeOf(p)) {
      translateDescriptor = Object.getOwnPropertyDescriptor(p, "translate");
      if (translateDescriptor) break;
    }

    const reflectedBoolean = (prop: "draggable" | "spellcheck") => {
      el[prop] = true;
      const on = { value: el[prop], attribute: el.getAttribute(prop) };
      el[prop] = false;
      const off = { value: el[prop], attribute: el.getAttribute(prop) };
      return { on, off };
    };

    return {
      translate: translateDescriptor
        ? {
            get: typeof translateDescriptor.get,
            set: typeof translateDescriptor.set,
            enumerable: translateDescriptor.enumerable,
            configurable: translateDescriptor.configurable,
          }
        : null,
      draggable: reflectedBoolean("draggable"),
      spellcheck: reflectedBoolean("spellcheck"),
    };
  });

  expect(controls.translate).toEqual({
    get: "function",
    set: "function",
    enumerable: true,
    configurable: true,
  });
  expect(controls.draggable).toEqual({
    on: { value: true, attribute: "" },
    off: { value: false, attribute: null },
  });
  expect(controls.spellcheck).toEqual({
    on: { value: true, attribute: "" },
    off: { value: false, attribute: null },
  });
});

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { afterAll, beforeAll, beforeEach, expect, it, vi } from "vitest";
import type { CustomElementRegistry } from "../../page-script/src/custom-elements.js";
import type { Element } from "../src/element/index.js";
import { liveDocument } from "../src/state.js";
import { make, openPage, pageElement, UpgradeTarget } from "./custom-element-page.js";
import { type FakeDom, FIRST_ID } from "./fake-dom.js";

let fake: FakeDom;
let registry: CustomElementRegistry;
let body: Element;
let log: string[];

const loggedClass = (label: string) =>
  class extends UpgradeTarget {
    static observedAttributes = ["title"];
    static formAssociated = true;
    constructor() {
      super();
      log.push(`${label}:made`);
    }
    connectedCallback() {
      log.push(`${label}:con`);
    }
    disconnectedCallback() {
      log.push(`${label}:dis`);
    }
    attributeChangedCallback(name: string, _old: string | null, value: string | null) {
      log.push(`${label}:${name}=${value}`);
    }
  };

const customized = (name: string, is: string): Element =>
  liveDocument().createElement(name, { is });

function heard(operate: () => void): string {
  log = [];
  operate();
  return log.join(" ");
}

function errorName(run: () => unknown): string {
  try {
    run();
  } catch (error) {
    return String(Reflect.get(Object(error), "name"));
  }
  return "no error";
}

// The shim binds the attribute writes of its first document, so the file has one page.
// Each test empties the body.
beforeAll(() => {
  ({ fake, registry } = openPage("<div></div>"));
});

beforeEach(() => {
  body = pageElement(FIRST_ID);
  body.replaceChildren();
  log = [];
});

afterAll(() => {
  vi.unstubAllGlobals();
});

// First, because the page has no customized built-in element up to here.
it("looks at no is attribute before a class extends a built-in element", () => {
  registry.define("x-own", loggedClass("own"));
  const walk = vi.spyOn(fake, "customElementCandidates");
  body.append(make("div", customized("p", "x-later")), make("x-own"));
  body.replaceChildren();
  expect(walk.mock.calls.length).toBeGreaterThan(0);
  expect(walk.mock.calls.map(([, , , is]) => is).filter(Boolean)).toEqual([]);
  walk.mockRestore();
});

it("a customized built-in element is constructed and hears its callbacks", () => {
  registry.define("x-p", loggedClass("p"), { extends: "p" });
  let element = make("p");
  expect(heard(() => (element = customized("p", "x-p")))).toBe("p:made");
  expect(heard(() => element.setAttribute("title", "a"))).toBe("p:title=a");
  expect(heard(() => body.append(element))).toBe("p:con");
  expect(heard(() => element.remove())).toBe("p:dis");
  expect(heard(() => void element.cloneNode(false))).toBe("p:made p:title=a");
});

it("neither the built-in name, the defined name nor another element is enough", () => {
  registry.define("x-q", loggedClass("q"), { extends: "q" });
  const others = [make("q"), make("x-q"), customized("b", "x-q"), customized("q", "x-none")];
  body.append(...others);
  expect(log).toEqual([]);
});

it("define and an insertion upgrade in tree order, along with other custom elements", () => {
  const tree = make("div", customized("i", "x-i"), make("x-a", customized("i", "x-i")));
  const early = customized("i", "x-i");
  body.append(early);
  registry.define("x-a", loggedClass("a"));
  expect(heard(() => registry.define("x-i", loggedClass("i"), { extends: "i" }))).toBe(
    "i:made i:con",
  );
  expect(heard(() => body.append(tree))).toBe("i:made i:con a:made a:con i:made i:con");
});

it("cloning a customized built-in runs its constructor once", () => {
  registry.define("x-btn", loggedClass("btn"), { extends: "button" });
  const button = customized("button", "x-btn");
  button.setAttribute("title", "v");
  const container = make("div", make("span", "a"), button);
  expect(heard(() => void button.cloneNode(false))).toBe("btn:made btn:title=v");
  const copy = button.cloneNode(true) as Element;
  expect(fake.isValue(copy._id)).toBe("x-btn");
  expect(heard(() => body.append(container.cloneNode(true) as Element))).toBe(
    "btn:made btn:title=v btn:con",
  );
});

it("only an element with a name of its own has internals and joins forms", () => {
  registry.define("x-u", loggedClass("u"), { extends: "u" });
  const element = customized("u", "x-u");
  const attach: unknown = Reflect.get(element, "attachInternals");
  expect(errorName(() => Reflect.apply(Object(attach), element, []))).toBe("NotSupportedError");
  const extendsOwn = () => registry.define("x-bad", loggedClass("bad"), { extends: "x-own" });
  expect(errorName(extendsOwn)).toBe("NotSupportedError");
  expect(registry.get("x-bad")).toBeUndefined();
});

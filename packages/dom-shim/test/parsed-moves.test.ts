// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { afterAll, beforeAll, beforeEach, expect, it, vi } from "vitest";
import type { CustomElementRegistry } from "../../page-script/src/custom-elements.js";
import type { Element } from "../src/element/index.js";
import { KsEvent } from "../src/events/event.js";
import { MutationObserverImpl } from "../src/mutations/observer.js";
import type { NodeBase } from "../src/node-base.js";
import { DOMParser, type ParsedDocument } from "../src/parser.js";
import * as registries from "../src/registries.js";
import { liveDocument } from "../src/state.js";
import { make, openPage, pageElement, UpgradeTarget } from "./custom-element-page.js";
import { BODY_ID, FIRST_ID } from "./fake-dom.js";

let registry: CustomElementRegistry;
let body: Element;
let parsed: ParsedDocument;

// The shim binds the attribute writes of its first document, so the file has one page.
// Its nodes and those of a parsed document have the same ids.
beforeAll(() => {
  ({ registry } = openPage("<p></p><p></p>"));
  body = pageElement(BODY_ID);
});
beforeEach(() => {
  parsed = new DOMParser().parseFromString("<i></i>".repeat(8), "text/html");
});
afterAll(() => vi.unstubAllGlobals());

// The shim's types keep the nodes of the two documents apart, which pages do not.
// Going by name keeps the test on that footing.
const get = (node: object, name: string): unknown => Reflect.get(node, name);

const move = (node: object, to: object | null): void => {
  if (!to) throw new Error("no place to move to");
  Reflect.apply(Reflect.get(to, "appendChild"), to, [node]);
};

it("a page node stays the same object in a parsed document and back", () => {
  const box = make("div", make("b", "text"));
  const bold = box.firstChild as NodeBase;
  const log: string[] = [];
  Reflect.set(box, "note", "kept");
  box.setAttribute("title", "t");
  box.addEventListener("ping", () => log.push(String(get(box, "ownerDocument") === parsed)));
  const { attributes } = box;
  body.append(box);

  move(box, parsed.body);
  expect(parsed.body?.lastChild === (box as object)).toBe(true);
  expect(get(box, "ownerDocument") === parsed).toBe(true);
  expect([get(box, "note"), get(box, "textContent")]).toEqual(["kept", "text"]);
  expect(get(bold, "parentNode") === box).toBe(true);
  expect([box.getAttribute("title"), box.attributes === attributes]).toEqual(["t", true]);
  box.dispatchEvent(new KsEvent("ping"));

  move(box, body);
  expect(body.lastChild === box && box.firstChild === bold).toBe(true);
  expect(get(box, "ownerDocument") === liveDocument()).toBe(true);
  box.dispatchEvent(new KsEvent("ping"));
  expect(log).toEqual(["true", "false"]);
});

const { cache, weakWrappers, inputState, optionSelected, customValidity } = registries;
const tables: Array<[string, Map<number, unknown>]> = Object.entries({
  cache,
  weakWrappers,
  inputState,
  optionSelected,
  customValidity,
});

it("nothing of a moved node stays in the tables of the page", () => {
  const input = make("input");
  const option = make("option");
  const form = make("form", input, make("select", option));
  Reflect.set(input, "value", "typed");
  Reflect.set(option, "selected", true);
  Reflect.apply(Reflect.get(input, "setCustomValidity"), input, ["no"]);
  body.append(form);
  const ids = [form, input, option].map((node) => node._id);
  const left = () =>
    tables.flatMap(([name, table]) => ids.filter((id) => table.has(id)).map((id) => [name, id]));
  expect(left().length).toBeGreaterThan(0);

  move(form, parsed.body);
  expect(left()).toEqual([]);
  expect([get(input, "value"), get(option, "selected")]).toEqual(["typed", true]);
  move(form, body);
  expect([get(input, "value"), get(option, "selected")]).toEqual(["typed", true]);
});

it("state that has no wrapper goes with its node too", () => {
  const input = make("input");
  const box = make("div", input);
  const { _id: id } = input;
  Reflect.set(input, "value", "typed");
  // No script has the input any more.
  // The text that someone typed there is all that is left of it.
  registries.cache.delete(id);
  move(box, parsed.body);
  expect(registries.inputState.has(id)).toBe(false);
  expect(get(Object(get(box, "firstChild")), "value")).toBe("typed");
});

// A class with its own version of a member, which calls the one that it replaces.
// That one must not find the class again.
function defineLogged(log: string[]): void {
  const place = (node: object): string =>
    get(node, "ownerDocument") === liveDocument() ? "page" : "other";
  class Logged extends UpgradeTarget {
    constructor() {
      super();
      log.push("made");
    }
    connectedCallback(): void {
      log.push(`connected ${place(this)}`);
    }
    disconnectedCallback(): void {
      log.push("disconnected");
    }
    adoptedCallback(from: unknown, to: unknown): void {
      log.push(`adopted ${from === liveDocument()} ${to === liveDocument()}`);
    }
    setAttribute(name: string, value: string): void {
      const base: unknown = Reflect.get(Object.getPrototypeOf(Logged.prototype), "setAttribute");
      if (typeof base === "function") Reflect.apply(base, this, [name, `${value}!`]);
    }
  }
  registry.define("x-logged", Logged);
}

const IN = ["disconnected", "adopted true false", "connected other"];
const BACK = ["disconnected", "adopted false true", "connected page"];

it("a custom element of the page hears that it moved, and is not made again", () => {
  const log: string[] = [];
  defineLogged(log);
  const element = make("x-logged");
  const box = make("div", element);
  body.append(box);
  const heard = (run: () => void): string[] => {
    log.length = 0;
    run();
    return log.slice();
  };
  expect(heard(() => move(box, parsed.body))).toEqual(IN);
  element.setAttribute("title", "t");
  expect(element.getAttribute("title")).toBe("t!");
  const remove = () => Reflect.apply(Reflect.get(box, "remove"), box, []);
  expect(heard(remove)).toEqual(["disconnected"]);
  expect(heard(() => move(box, parsed.body))).toEqual(["connected other"]);
  expect(heard(() => move(box, body))).toEqual(BACK);
  expect(element.localName).toBe("x-logged");
  expect(heard(() => element.remove())).toEqual(["disconnected"]);
});

it("an observer hears nothing of a parsed document, and of the node again in the page", () => {
  const box = make("div");
  body.append(box);
  const observer = new MutationObserverImpl(() => {});
  observer.observe(box, { attributes: true });
  move(box, parsed.body);
  box.setAttribute("title", "a");
  pageElement(FIRST_ID).setAttribute("title", "b");
  expect(observer.takeRecords()).toHaveLength(0);
  move(box, body);
  box.setAttribute("title", "c");
  expect(observer.takeRecords()).toHaveLength(1);
  observer.disconnect();
});

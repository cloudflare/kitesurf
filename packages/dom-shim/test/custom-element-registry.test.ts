// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { CustomElementRegistry } from "../../page-script/src/custom-elements.js";
import type { Element } from "../src/element/index.js";
import { make, openPage, pageElement, UpgradeTarget } from "./custom-element-page.js";
import { FIRST_ID } from "./fake-dom.js";

let registry: CustomElementRegistry;
let parent: Element;
let log: string[];

beforeEach(() => {
  ({ registry } = openPage("<div></div>"));
  parent = pageElement(FIRST_ID);
  log = [];
});

afterEach(() => {
  vi.unstubAllGlobals();
});

it("connects an element when its class is defined and whenever it is inserted", () => {
  const element = make("x-e");
  parent.append(element);
  registry.define(
    "x-e",
    class extends UpgradeTarget {
      connectedCallback() {
        log.push("connected");
      }
    },
  );
  expect(log).toEqual(["connected"]);
  parent.append(element);
  expect(log).toEqual(["connected", "connected"]);
});

it("reads the class once, in define, in the standard's order", () => {
  const names = [
    "connectedCallback",
    "disconnectedCallback",
    "adoptedCallback",
    "attributeChangedCallback",
  ];
  const formNames = [
    "formAssociatedCallback",
    "formResetCallback",
    "formDisabledCallback",
    "formStateRestoreCallback",
  ];
  class Traced extends UpgradeTarget {
    static formAssociated = false;
  }
  for (const name of [...names, ...formNames]) {
    Object.defineProperty(Traced.prototype, name, {
      get: () => {
        log.push(name);
        return () => {};
      },
    });
  }
  const elementClass = new Proxy(Traced, {
    get(target, key, receiver) {
      log.push(String(key));
      return Reflect.get(target, key, receiver);
    },
  });
  registry.define("x-e", elementClass);
  const members = ["observedAttributes", "disabledFeatures", "formAssociated"];
  const read = ["prototype", ...names, ...members];
  expect(log).toEqual(read);
  log = [];
  Traced.formAssociated = true;
  registry.define("x-f", elementClass);
  expect(log).toEqual([...read, ...formNames]);
  log = [];
  const element = make("x-e");
  parent.append(element);
  parent.removeChild(element);
  expect(log.filter((name) => name.endsWith("Callback"))).toEqual([]);
});

it("does not call a callback that the class or the element gets after define", () => {
  class Late extends UpgradeTarget {}
  registry.define("x-e", Late);
  const element = make("x-e");
  Reflect.set(Late.prototype, "connectedCallback", () => log.push("class"));
  parent.append(element);
  Reflect.set(element, "connectedCallback", () => log.push("element"));
  parent.append(element);
  expect(log).toEqual([]);
});

it("inserts a text node, and an element whose isConnected the page broke", () => {
  registry.define("x-e", UpgradeTarget);
  const broken = make("div");
  Object.defineProperty(broken, "isConnected", {
    get: () => {
      throw new Error("page code");
    },
  });
  parent.append("text", broken);
  expect(parent.childNodes.length).toBe(2);
});

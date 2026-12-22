// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { vi } from "vitest";
import {
  createCustomElementRegistry,
  type CustomElementRegistry,
} from "../../page-script/src/custom-elements.js";
import { buildDocument } from "../src/index.js";
import { HTMLElement, type Element } from "../src/element/index.js";
import { getInternals } from "../src/internal-state.js";
import type { NodeBase } from "../src/node-base.js";
import { elementFor, liveDocument, nodeFor } from "../src/state.js";
import { FakeDom } from "./fake-dom.js";

// Stands in for the page's HTMLElement, whose constructor returns the element being upgraded.
// The registry sets that element through this static property.
export class UpgradeTarget {
  static _upgradeTarget: object | null = null;
  constructor() {
    const element = UpgradeTarget._upgradeTarget;
    if (!element) throw new TypeError("no element to upgrade");
    return Object.setPrototypeOf(element, new.target.prototype);
  }
}
Object.setPrototypeOf(UpgradeTarget.prototype, HTMLElement.prototype);

// The page's registry over `fake`, without definitions. An earlier registry's hooks would answer
// for this one until its first definition, so they go.
export function openRegistry(fake: FakeDom): CustomElementRegistry {
  const internals = getInternals();
  internals.upgradeParsedCustomElements = undefined;
  internals.queueDisconnected = undefined;
  internals.queueAdopted = undefined;
  internals.isFormAssociated = undefined;
  internals.isCustomizedBuiltin = undefined;
  return createCustomElementRegistry({
    names: new WeakMap(),
    candidates: (...args) => fake.customElementCandidates(...args),
    elementFor: nodeFor,
  });
}

// Undo with vi.unstubAllGlobals(): the registry reads the document and HTMLElement as a page
// does, off the global.
export function openPage(html: string): { fake: FakeDom; registry: CustomElementRegistry } {
  const fake = new FakeDom(html);
  // oxlint-disable-next-line kitesurf/no-chained-type-assertions -- partial DomHandle fixture.
  const handle = fake as unknown as Parameters<typeof buildDocument>[0];
  buildDocument(handle, { pageUrl: "https://example.test/", initialCookieString: "" });
  vi.stubGlobal("document", liveDocument());
  vi.stubGlobal("HTMLElement", UpgradeTarget);
  return { fake, registry: openRegistry(fake) };
}

export function pageElement(id: number): Element {
  const element = elementFor(id);
  if (!element) throw new Error(`no page element ${id}`);
  return element;
}

export function make(name: string, ...children: Array<NodeBase | string>): Element {
  const element = liveDocument().createElement(name);
  if (children.length > 0) element.append(...children);
  return element;
}

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { afterEach, expect, it, vi } from "vitest";
import type { CustomElementRegistry } from "../../page-script/src/custom-elements.js";
import type { Element } from "../src/element/index.js";
import { buildDocument } from "../src/index.js";
import { getInternals } from "../src/internal-state.js";
import { MutationObserverImpl, type MutationRecord } from "../src/mutations/observer.js";
import type { NodeBase } from "../src/node-base.js";
import { DOMParser } from "../src/parser.js";
import { elementFor, liveDocument } from "../src/state.js";
import { collectGarbage } from "./collect-garbage.js";
import { openRegistry, UpgradeTarget } from "./custom-element-page.js";
import { FakeDom } from "./fake-dom.js";

const BASE_HTML = "<div></div><ul><li>A</li><li>B</li></ul><div><p>P</p></div>";
const IDS: Record<string, number> = {
  host: 3,
  list: 4,
  a: 5,
  b: 7,
  box: 9,
  target: 10,
};

class ParityDom extends FakeDom {
  override isInclusiveAncestor(ancestor: number, id: number): boolean {
    let current = id;
    while (current >= 0 && current !== ancestor) {
      const parent = this.parentId(current);
      if (parent >= 0 && this.shadowRootId(parent) === current) break;
      current = parent;
    }
    return current === ancestor;
  }
}

interface RecordSnapshot {
  type: string;
  target: string | null;
  addedNodes: Array<string | null>;
  removedNodes: Array<string | null>;
  previousSibling: string | null;
  nextSibling: string | null;
  attributeName: string | null;
  oldValue: string | null;
}

interface Delivery {
  observer: string;
  records: RecordSnapshot[];
}

interface Context {
  doc: ReturnType<typeof liveDocument>;
  create(tag: string, name?: string): Element;
  text(data: string, name?: string): NodeBase;
  fragment(name?: string): NodeBase;
  byId(id: string): Element;
  tag(node: object, name: string): void;
  observe(name: string, target: object, options: object): MutationObserverImpl;
  watch(name: string, observer: MutationObserverImpl, target: object, options: object): void;
  label(node: object | null | undefined): string | null;
  delivery: Delivery[];
  registry?: CustomElementRegistry;
}

interface Scenario {
  name: string;
  html?: string;
  customElements?: boolean;
  run(ctx: Context): void;
}

function openPage(html: string): { fake: ParityDom; doc: ReturnType<typeof liveDocument> } {
  const fake = new ParityDom(html);
  // oxlint-disable-next-line kitesurf/no-chained-type-assertions -- partial DomHandle fixture.
  const handle = fake as unknown as Parameters<typeof buildDocument>[0];
  buildDocument(handle, { pageUrl: "https://example.test/", initialCookieString: "" });
  const doc = liveDocument();
  vi.stubGlobal("document", doc);
  return { fake, doc };
}

async function runScenario(scenario: Scenario, slow: boolean): Promise<{ delivery: Delivery[] }> {
  const { fake, doc } = openPage(scenario.html ?? BASE_HTML);
  const labels = new WeakMap<object, string>();
  const delivery: Delivery[] = [];
  const observers: MutationObserverImpl[] = [];
  const names = new Map<MutationObserverImpl, string>();
  let auto = 0;
  let created = 0;

  const label = (node: object | null | undefined): string | null => {
    if (node == null) return null;
    let value = labels.get(node);
    if (value === undefined) {
      const name = String(Reflect.get(node, "nodeName") ?? "node").toLowerCase();
      value = `${name}#${++auto}`;
      labels.set(node, value);
    }
    return value;
  };

  const snapshot = (record: MutationRecord): RecordSnapshot => ({
    type: record.type,
    target: label(record.target),
    addedNodes: record.addedNodes.map((node) => label(node)),
    removedNodes: record.removedNodes.map((node) => label(node)),
    previousSibling: label(record.previousSibling),
    nextSibling: label(record.nextSibling),
    attributeName: record.attributeName,
    oldValue: record.oldValue,
  });

  const watch = (
    name: string,
    observer: MutationObserverImpl,
    target: object,
    options: object,
  ): void => {
    names.set(observer, name);
    // Pages pass document, shadow, and parser nodes through the same IDL boundary.
    Reflect.apply(Reflect.get(observer, "observe"), observer, [target, options]);
  };

  const ctx: Context = {
    doc,
    create(tagName: string, name?: string): Element {
      const element = doc.createElement(tagName);
      labels.set(element, name ?? `${tagName}#${++created}`);
      return element;
    },
    text(data: string, name?: string): NodeBase {
      const node = doc.createTextNode(data);
      labels.set(node, name ?? `#text#${++created}`);
      return node;
    },
    fragment(name?: string): NodeBase {
      const node = doc.createDocumentFragment();
      labels.set(node, name ?? `#document-fragment#${++created}`);
      return node;
    },
    byId(id: string): Element {
      const element = elementFor(IDS[id]);
      if (!element) throw new Error(`missing page element ${id}`);
      labels.set(element, id);
      return element;
    },
    tag(node: object, name: string): void {
      labels.set(node, name);
    },
    observe(name: string, target: object, options: object): MutationObserverImpl {
      const observer = new MutationObserverImpl((records) => {
        delivery.push({ observer: names.get(observer) ?? name, records: records.map(snapshot) });
      });
      observers.push(observer);
      watch(name, observer, target, options);
      return observer;
    },
    watch,
    label,
    delivery,
  };

  let range: ReturnType<typeof doc.createRange> | null = null;
  if (slow) {
    range = doc.createRange();
    const unrelated = doc.createElement("aside");
    labels.set(unrelated, "unrelated");
    range.setStart(unrelated, 0);
  }
  try {
    if (scenario.customElements) {
      ctx.registry = openRegistry(fake);
      vi.stubGlobal("HTMLElement", UpgradeTarget);
    }
    scenario.run(ctx);
    await new Promise<void>((resolve) => setTimeout(resolve, 0));
    return { delivery };
  } finally {
    for (const observer of observers) observer.disconnect();
    if (range) void range;
  }
}

const scenarios: Scenario[] = [
  {
    name: "document, documentElement, body, shadow root, and direct targets",
    run(ctx) {
      const host = ctx.byId("host");
      const list = ctx.byId("list");
      const shadow = host.attachShadow({ mode: "open" });
      ctx.tag(shadow, "shadow");
      const html = ctx.doc.documentElement;
      const body = ctx.doc.body;
      if (!html || !body) throw new Error("missing document roots");
      ctx.observe("document", ctx.doc, { childList: true, subtree: true });
      ctx.observe("documentElement", html, { childList: true, subtree: true });
      ctx.observe("body", body, { childList: true, subtree: true });
      ctx.observe("shadow", shadow, { childList: true, subtree: true });
      ctx.observe("host", host, { childList: true, subtree: true });
      ctx.observe("directList", list, { childList: true });
      list.appendChild(ctx.create("li", "added1"));
      shadow.appendChild(ctx.create("span", "inShadow"));
      const a = ctx.byId("a");
      a.appendChild(ctx.create("em", "nested"));
      list.insertBefore(ctx.create("li", "added2"), a);
    },
  },
  {
    name: "element and text appends and insertBefore with kind-specific observers",
    run(ctx) {
      const body = ctx.doc.body;
      if (!body) throw new Error("missing body");
      const box = ctx.byId("box");
      const list = ctx.byId("list");
      const target = ctx.byId("target");
      ctx.observe("attributes", body, { attributes: true, subtree: true });
      ctx.observe("characterData", body, { characterData: true, subtree: true });
      ctx.observe("box", box, { childList: true, subtree: true });
      box.appendChild(ctx.create("span", "inBox"));
      list.appendChild(ctx.create("li", "outsideBox"));
      const text = ctx.text("hello", "text1");
      box.appendChild(text);
      Reflect.set(text, "data", "changed");
      box.insertBefore(ctx.text("more", "text2"), target);
      box.insertBefore(ctx.create("span", "beforeTarget"), target);
      target.setAttribute("title", "x");
    },
  },
  {
    name: "moves via appendChild and insertBefore including same-position moves",
    run(ctx) {
      const body = ctx.doc.body;
      if (!body) throw new Error("missing body");
      const list = ctx.byId("list");
      const box = ctx.byId("box");
      const a = ctx.byId("a");
      const b = ctx.byId("b");
      const target = ctx.byId("target");
      ctx.observe("body", body, { childList: true, subtree: true });
      ctx.observe("list", list, { childList: true });
      ctx.observe("box", box, { childList: true, subtree: true });
      list.appendChild(a);
      box.appendChild(a);
      box.insertBefore(a, target);
      list.appendChild(b);
      const c = ctx.create("li", "c");
      const d = ctx.create("li", "d");
      list.appendChild(c);
      list.appendChild(d);
      list.insertBefore(c, c);
      list.insertBefore(c, d);
      list.insertBefore(d, d.nextSibling);
      box.insertBefore(b, target);
      const first = list.firstChild;
      if (first) list.insertBefore(a, first);
    },
  },
  {
    name: "removeChild and remove with wrapped and unwrapped parser siblings",
    run(ctx) {
      const body = ctx.doc.body;
      if (!body) throw new Error("missing body");
      const list = ctx.byId("list");
      const box = ctx.byId("box");
      const a = ctx.byId("a");
      const target = ctx.byId("target");
      ctx.observe("body", body, { childList: true, subtree: true });
      ctx.observe("list", list, { childList: true });
      ctx.observe("box", box, { childList: true });
      list.removeChild(a);
      const extra = ctx.create("span", "extra");
      box.appendChild(extra);
      extra.remove();
      target.remove();
      const last = list.lastChild;
      if (last) last.remove();
    },
  },
  {
    name: "DocumentFragment insertion via appendChild and insertBefore",
    run(ctx) {
      const body = ctx.doc.body;
      if (!body) throw new Error("missing body");
      const list = ctx.byId("list");
      const box = ctx.byId("box");
      const target = ctx.byId("target");
      ctx.observe("body", body, { childList: true, subtree: true });
      ctx.observe("list", list, { childList: true });
      const first = ctx.fragment("frag1");
      first.appendChild(ctx.create("li", "f1a"));
      first.appendChild(ctx.text("t", "f1t"));
      list.appendChild(first);
      const second = ctx.fragment("frag2");
      second.appendChild(ctx.create("span", "f2a"));
      second.appendChild(ctx.create("span", "f2b"));
      box.insertBefore(second, target);
    },
  },
  {
    name: "custom element connectedCallback mutations",
    customElements: true,
    run(ctx) {
      const body = ctx.doc.body;
      if (!body) throw new Error("missing body");
      const box = ctx.byId("box");
      let moved = false;
      let host: Element | null = null;
      class XHost extends UpgradeTarget {
        connectedCallback(): void {
          if (moved || host === null || !body) return;
          moved = true;
          box.appendChild(ctx.create("span", "reactionChild"));
          body.appendChild(host);
        }
      }
      if (!ctx.registry) throw new Error("missing custom element registry");
      ctx.registry.define("x-host", XHost);
      host = ctx.create("x-host", "host");
      ctx.observe("box", box, { childList: true, subtree: true });
      ctx.observe("body", body, { childList: true, subtree: true });
      box.appendChild(host);
    },
  },
  {
    name: "nested observers on ancestors and the same observer on several targets",
    run(ctx) {
      const html = ctx.doc.documentElement;
      const body = ctx.doc.body;
      if (!html || !body) throw new Error("missing document roots");
      const list = ctx.byId("list");
      const box = ctx.byId("box");
      const target = ctx.byId("target");
      const shared = ctx.observe("shared", ctx.doc, { childList: true, subtree: true });
      ctx.watch("shared", shared, html, { childList: true, subtree: true });
      ctx.watch("shared", shared, box, { childList: true, subtree: true });
      ctx.watch("shared", shared, list, { childList: true, subtree: true });
      const second = ctx.observe("second", body, { childList: true, subtree: true });
      ctx.watch("second", second, list, { childList: true });
      ctx.watch("second", second, box, { childList: true });
      list.appendChild(ctx.create("li", "nested1"));
      target.appendChild(ctx.create("span", "nested2"));
      box.insertBefore(list, target);
      list.appendChild(ctx.create("li", "nested3"));
    },
  },
];

it("fast and slow paths deliver identical records and order", async () => {
  const fast: Record<string, Delivery[]> = {};
  for (const scenario of scenarios) {
    fast[scenario.name] = (await runScenario(scenario, false)).delivery;
  }
  const slow: Record<string, Delivery[]> = {};
  for (const scenario of scenarios) {
    slow[scenario.name] = (await runScenario(scenario, true)).delivery;
  }
  for (const scenario of scenarios) {
    expect(slow[scenario.name]).toEqual(fast[scenario.name]);
  }
  await collectGarbage();
});

it("an observer on a shadow host does not see shadow-tree mutations", async () => {
  const scenario: Scenario = {
    name: "shadow host boundary",
    run(ctx) {
      const host = ctx.byId("host");
      const shadow = host.attachShadow({ mode: "open" });
      ctx.tag(shadow, "shadow");
      ctx.observe("host", host, { childList: true, subtree: true });
      ctx.observe("document", ctx.doc, { childList: true, subtree: true });
      ctx.observe("shadow", shadow, { childList: true, subtree: true });
      shadow.appendChild(ctx.create("span", "inside"));
    },
  };
  const { delivery } = await runScenario(scenario, false);
  expect(delivery.map((entry) => entry.observer)).toEqual(["shadow"]);
});

it("removing an unwrapped sibling then clearing the parent keeps its wrapper", () => {
  openPage("<ul><li>A</li><li>B</li></ul>");
  const list = elementFor(3);
  const a = elementFor(4);
  if (!list || !a) throw new Error("missing list nodes");
  const observer = new MutationObserverImpl(() => {});
  observer.observe(list, { childList: true });
  list.removeChild(a);
  list.textContent = "";
  const records = observer.takeRecords();
  observer.disconnect();
  expect(records).toHaveLength(2);
  const b = records[0].nextSibling;
  expect(b).not.toBeNull();
  expect(records[1].removedNodes[0]).toBe(b);
});

it("transient attribute observers report writes on a removed subtree", () => {
  openPage("<div><p>x</p></div>");
  const box = elementFor(3);
  const target = elementFor(4);
  if (!box || !target) throw new Error("missing transient nodes");
  const observer = new MutationObserverImpl(() => {});
  observer.observe(box, { attributes: true, subtree: true });
  box.textContent = "";
  target.setAttribute("title", "x");
  const records = observer.takeRecords();
  observer.disconnect();
  expect(records.map((record) => record.type)).toEqual(["attributes"]);
  expect(records[0].target).toBe(target);
  expect(records[0].attributeName).toBe("title");
});

it("transient childList observers report insertions into a removed subtree", () => {
  const { doc } = openPage("<div><p>x</p></div>");
  const box = elementFor(3);
  const target = elementFor(4);
  if (!box || !target) throw new Error("missing transient nodes");
  const observer = new MutationObserverImpl(() => {});
  observer.observe(box, { childList: true, subtree: true });
  box.textContent = "";
  const child = doc.createElement("span");
  target.appendChild(child);
  const records = observer.takeRecords();
  observer.disconnect();
  expect(records).toHaveLength(2);
  expect(records[1].type).toBe("childList");
  expect(records[1].target).toBe(target);
  expect(records[1].addedNodes[0]).toBe(child);
});

it("a parsed-document observer ignores page mutations with its numeric id", () => {
  const { doc } = openPage("<div></div>");
  const pageDiv = elementFor(3);
  const parsed = new DOMParser().parseFromString("<div></div>", "text/html");
  const parsedDiv = parsed.querySelector("div");
  if (!pageDiv || !parsedDiv) throw new Error("missing parser nodes");
  expect(parsedDiv._id).toBe(pageDiv._id);
  const parsedObserver = new MutationObserverImpl(() => {});
  const pageObserver = new MutationObserverImpl(() => {});
  const call = (target: object, method: string, ...args: unknown[]): unknown =>
    Reflect.apply(Reflect.get(target, method), target, args);
  call(parsedObserver, "observe", parsedDiv, { childList: true, subtree: true });
  call(parsedObserver, "observe", parsed, { childList: true, subtree: true });
  pageObserver.observe(pageDiv, { childList: true, subtree: true });
  pageDiv.appendChild(doc.createElement("b"));
  const parsedRecords = parsedObserver.takeRecords();
  const pageRecords = pageObserver.takeRecords();
  parsedObserver.disconnect();
  pageObserver.disconnect();
  expect(parsedRecords).toEqual([]);
  expect(pageRecords).toHaveLength(1);
});

afterEach(() => {
  getInternals().notifyConnected = undefined;
  vi.unstubAllGlobals();
});

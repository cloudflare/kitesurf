// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, it } from "vitest";
import {
  COMMENT_NODE,
  DOCUMENT_FRAGMENT_NODE,
  DOCUMENT_NODE,
  ELEMENT_NODE,
  HTML_NS,
  TEXT_NODE,
} from "../src/constants.js";
import { buildDocument } from "../src/index.js";
import { Element, InternalElementCtorToken, resolveElementClass } from "../src/element/index.js";
import {
  CommentNode,
  GenericNode,
  TextNode,
  type NodeBase,
  type WrapperInfo,
} from "../src/node-base.js";
import { setNodeFor, setNodePeek } from "../src/state.js";

interface FakeNode {
  nodeType: number;
  nodeName: string;
  localName: string;
  nodeValue: string;
  namespaceURI?: string;
  parent: number;
  childIds: number[];
  attributes: string[];
}

class FakeDom {
  nodes: FakeNode[] = [];
  constructor() {
    this.nodes.push(this.node(DOCUMENT_NODE, "#document", ""));
  }
  private node(
    nodeType: number,
    nodeName: string,
    localName: string,
    nodeValue = "",
    namespaceURI?: string,
  ): FakeNode {
    return {
      nodeType,
      nodeName,
      localName,
      nodeValue,
      namespaceURI,
      parent: -1,
      childIds: [],
      attributes: [],
    };
  }
  documentNodeId(): number {
    return 0;
  }
  nodeInfo(id: number): WrapperInfo | null {
    return this.nodes[id] ?? null;
  }
  nodeIdentity(id: number): WrapperInfo | null {
    return this.nodes[id] ?? null;
  }
  attributeList(id: number): { attributes: string[]; attributeNamespaces: string[] } {
    return { attributes: this.nodes[id]?.attributes ?? [], attributeNamespaces: [] };
  }
  setAttribute(id: number, name: string, value: string): boolean {
    const node = this.nodes[id];
    if (!node) return false;
    for (let i = 0; i + 1 < node.attributes.length; i += 2) {
      if (node.attributes[i] === name) {
        node.attributes[i + 1] = value;
        return true;
      }
    }
    node.attributes.push(name, value);
    return true;
  }
  removeAttribute(id: number, name: string): boolean {
    const node = this.nodes[id];
    if (!node) return false;
    for (let i = 0; i + 1 < node.attributes.length; i += 2) {
      if (node.attributes[i] === name) {
        node.attributes.splice(i, 2);
        return true;
      }
    }
    return true;
  }
  childIds(id: number): number[] {
    return this.nodes[id]?.childIds.slice() ?? [];
  }
  childCount(id: number): number {
    return this.nodes[id]?.childIds.length ?? 0;
  }
  elementChildIds(id: number): Uint32Array {
    const out: number[] = [];
    for (const cid of this.nodes[id]?.childIds ?? []) {
      if (this.nodes[cid]?.nodeType === ELEMENT_NODE) out.push(cid);
    }
    return new Uint32Array(out);
  }
  childIdAt(id: number, index: number): number {
    return this.nodes[id]?.childIds[index] ?? -1;
  }
  parentId(id: number): number {
    return this.nodes[id]?.parent ?? -1;
  }
  createElement(tag: string): number {
    return this.push(this.node(ELEMENT_NODE, tag.toUpperCase(), tag));
  }
  createTextNode(text: string): number {
    return this.push(this.node(TEXT_NODE, "#text", "", text));
  }
  createComment(data: string): number {
    return this.push(this.node(COMMENT_NODE, "#comment", "", data));
  }
  createDocumentFragment(): number {
    return this.push(this.node(DOCUMENT_FRAGMENT_NODE, "#document-fragment", ""));
  }
  appendChildNode(parent: number, child: number): void {
    const parentNode = this.nodes[parent];
    const childNode = this.nodes[child];
    if (!parentNode || !childNode) return;
    this.detach(child);
    parentNode.childIds.push(child);
    childNode.parent = parent;
  }
  removeNode(id: number): void {
    this.detach(id);
  }
  setCheckboxChecked(_id: number, _checked: boolean): boolean {
    return true;
  }
  isInclusiveAncestor(ancestor: number, id: number): boolean {
    let cur = id;
    while (cur >= 0) {
      if (cur === ancestor) return true;
      cur = this.parentId(cur);
    }
    return false;
  }
  querySelectorAll(): number[] {
    return [];
  }
  startupScan(): {
    namedIds: string;
    shadowTemplates: number[];
    svgUses: number[];
    preloadLinks: number[];
    iframes: number[];
    scripts: number[];
  } {
    return {
      namedIds: "",
      shadowTemplates: [],
      svgUses: [],
      preloadLinks: [],
      iframes: [],
      scripts: [],
    };
  }
  querySelectorAllInSubtree(): number[] {
    return [];
  }
  descendantsOf(id: number): number[] {
    const out: number[] = [];
    const walk = (nodeId: number) => {
      for (const child of this.nodes[nodeId]?.childIds ?? []) {
        out.push(child);
        walk(child);
      }
    };
    walk(id);
    return out;
  }
  private push(node: FakeNode): number {
    this.nodes.push(node);
    return this.nodes.length - 1;
  }
  private detach(id: number): void {
    const node = this.nodes[id];
    if (!node || node.parent < 0) return;
    const siblings = this.nodes[node.parent]?.childIds;
    if (siblings) {
      const index = siblings.indexOf(id);
      if (index >= 0) siblings.splice(index, 1);
    }
    node.parent = -1;
  }
}

const dom = new FakeDom();
let wrappers: Map<number, NodeBase>;

function nodeFor(id: number): NodeBase | null {
  if (id < 0) return null;
  const cached = wrappers.get(id);
  if (cached) return cached;
  const info = dom.nodeIdentity(id);
  if (!info) return null;
  let node: NodeBase;
  if (info.nodeType === ELEMENT_NODE) {
    const Cls = resolveElementClass(info.localName, HTML_NS);
    node = new Cls(id, info, InternalElementCtorToken);
  } else if (info.nodeType === TEXT_NODE) {
    node = new TextNode(id, info);
  } else if (info.nodeType === COMMENT_NODE) {
    node = new CommentNode(id, info);
  } else {
    node = new GenericNode(id, info);
  }
  wrappers.set(id, node);
  return node;
}

interface Declaration {
  name: string;
  value: string;
  important?: boolean;
}

function makeParser(): { canon: (css: string) => Declaration[]; calls: string[] } {
  const calls: string[] = [];
  const canon = (css: string): Declaration[] => {
    calls.push(css);
    const colon = css.indexOf(":");
    if (colon < 0) return [];
    const name = css.slice(0, colon).trim();
    const raw = css.slice(colon + 1).trim();
    if (!raw || raw === "invalid") return [];
    const value = raw.replace(/(\d+)\.0(px|em|rem|%)/g, "$1$2");
    if (name === "margin") {
      const parts = value.split(/\s+/);
      if (parts.length === 0 || parts.length > 4) return [];
      const [top, right = top, bottom = top, left = right] = parts;
      return [
        { name: "margin-top", value: top },
        { name: "margin-right", value: right },
        { name: "margin-bottom", value: bottom },
        { name: "margin-left", value: left },
      ];
    }
    return [{ name, value }];
  };
  return { canon, calls };
}

function makeElement(canon: (css: string) => Declaration[]): Element {
  // oxlint-disable-next-line kitesurf/no-chained-type-assertions -- partial DomHandle fixture.
  buildDocument(dom as unknown as Parameters<typeof buildDocument>[0], {
    pageUrl: "https://example.test/page",
    initialCookieString: "",
    canonicalizeInlineStyle: canon,
  });
  wrappers = new Map();
  setNodeFor(nodeFor);
  setNodePeek((id) => wrappers.get(id) ?? null);
  const id = dom.createElement("div");
  const node = nodeFor(id);
  if (!(node instanceof Element)) throw new Error("expected Element wrapper");
  return node;
}

it("writes ten properties and changes one without re-parsing the rest", () => {
  const { canon, calls } = makeParser();
  const el = makeElement(canon);
  const properties: Array<[string, string]> = [
    ["color", "red"],
    ["background-color", "blue"],
    ["width", "10px"],
    ["height", "20px"],
    ["display", "block"],
    ["position", "relative"],
    ["top", "1px"],
    ["left", "2px"],
    ["z-index", "3"],
    ["opacity", "0.5"],
  ];
  for (const [name, value] of properties) el.style.setProperty(name, value);

  const expectedKeys = [
    "color",
    "backgroundColor",
    "width",
    "height",
    "display",
    "position",
    "top",
    "left",
    "zIndex",
    "opacity",
  ];
  expect(Object.keys(el.style)).toEqual(expectedKeys);
  expect(el.style.cssText).toBe(
    "color: red; background-color: blue; width: 10px; height: 20px; " +
      "display: block; position: relative; top: 1px; left: 2px; z-index: 3; opacity: 0.5;",
  );
  expect(el.getAttribute("style")).toBe(
    "color: red; background-color: blue; width: 10px; height: 20px; " +
      "display: block; position: relative; top: 1px; left: 2px; z-index: 3; opacity: 0.5;",
  );

  calls.length = 0;
  for (const value of ["green", "yellow", "black", "white", "gray"]) {
    el.style.setProperty("color", value);
    expect(calls).toEqual([`color: ${value}`]);
    calls.length = 0;
  }

  expect(Object.keys(el.style)).toEqual(expectedKeys);
  expect(el.style.cssText).toBe(
    "color: gray; background-color: blue; width: 10px; height: 20px; " +
      "display: block; position: relative; top: 1px; left: 2px; z-index: 3; opacity: 0.5;",
  );
  expect(el.getAttribute("style")).toBe(
    "background-color: blue; width: 10px; height: 20px; display: block; " +
      "position: relative; top: 1px; left: 2px; z-index: 3; opacity: 0.5; color: gray;",
  );
});

it("keeps the old value when the parser rejects a value", () => {
  const { canon } = makeParser();
  const el = makeElement(canon);
  el.style.setProperty("color", "red");
  el.style.setProperty("color", "invalid");
  expect(el.style.getPropertyValue("color")).toBe("red");
  expect(el.style.cssText).toBe("color: red;");
  expect(el.getAttribute("style")).toBe("color: red;");
});

it("stores the parser's rewritten value and keeps the authored attribute text", () => {
  const { canon, calls } = makeParser();
  const el = makeElement(canon);
  el.style.setProperty("width", "1.0px");
  expect(el.style.getPropertyValue("width")).toBe("1px");
  expect(el.style.cssText).toBe("width: 1px;");
  expect(el.getAttribute("style")).toBe("width: 1.0px;");

  calls.length = 0;
  el.style.setProperty("width", "2.0px");
  expect(calls).toEqual(["width: 2.0px"]);
  expect(el.style.cssText).toBe("width: 2px;");
  expect(el.getAttribute("style")).toBe("width: 2.0px;");
});

it("expands margin after marginTop and keeps the key order", () => {
  const { canon } = makeParser();
  const el = makeElement(canon);
  el.style.setProperty("margin-top", "3px");
  el.style.setProperty("margin", "10px");
  expect(Object.keys(el.style)).toEqual(["marginTop", "marginRight", "marginBottom", "marginLeft"]);
  expect(el.style.cssText).toBe(
    "margin-top: 10px; margin-right: 10px; margin-bottom: 10px; margin-left: 10px;",
  );
  expect(el.getAttribute("style")).toBe("margin-top: 3px; margin: 10px;");

  el.style.setProperty("margin-top", "5px");
  expect(el.style.cssText).toBe(
    "margin-top: 5px; margin-right: 10px; margin-bottom: 10px; margin-left: 10px;",
  );
  expect(el.getAttribute("style")).toBe("margin: 10px; margin-top: 5px;");
});

it("re-reads the block after setAttribute between two writes", () => {
  const { canon, calls } = makeParser();
  const el = makeElement(canon);
  el.style.setProperty("color", "red");
  el.setAttribute("style", "color: blue; width: 5px");
  expect(el.style.cssText).toBe("color: blue; width: 5px;");
  expect(el.getAttribute("style")).toBe("color: blue; width: 5px");

  calls.length = 0;
  el.style.setProperty("color", "green");
  expect(calls).toEqual(["color: green", "width: 5px"]);
  expect(Object.keys(el.style)).toEqual(["color", "width"]);
  expect(el.style.cssText).toBe("color: green; width: 5px;");
  expect(el.getAttribute("style")).toBe("width: 5px; color: green;");
});

it("handles a removal followed by a write", () => {
  const { canon } = makeParser();
  const el = makeElement(canon);
  el.style.setProperty("color", "red");
  el.style.setProperty("width", "10px");
  expect(el.style.removeProperty("color")).toBe("red");
  expect(el.style.cssText).toBe("width: 10px;");
  expect(el.getAttribute("style")).toBe("width: 10px;");

  el.style.setProperty("color", "blue");
  expect(Object.keys(el.style)).toEqual(["width", "color"]);
  expect(el.style.cssText).toBe("width: 10px; color: blue;");
  expect(el.getAttribute("style")).toBe("width: 10px; color: blue;");

  el.style.setProperty("color", "");
  expect(el.style.cssText).toBe("width: 10px;");
  expect(el.getAttribute("style")).toBe("width: 10px;");
  el.style.setProperty("color", "green");
  expect(el.style.cssText).toBe("width: 10px; color: green;");
});

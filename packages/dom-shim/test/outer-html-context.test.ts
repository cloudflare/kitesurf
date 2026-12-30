// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { beforeEach, expect, it, vi } from "vitest";
import { DocumentFragmentImpl } from "../src/collections.js";
import {
  COMMENT_NODE,
  DOCUMENT_FRAGMENT_NODE,
  DOCUMENT_NODE,
  ELEMENT_NODE,
  HTML_NS,
  MATHML_NS,
  SVG_NS,
  TEXT_NODE,
} from "../src/constants.js";
import { DocumentImpl } from "../src/document.js";
import { Element, InternalElementCtorToken, resolveElementClass } from "../src/element/index.js";
import type { NodeBase, WrapperInfo } from "../src/node-base.js";
import { CommentNode, GenericNode, TextNode } from "../src/node-base.js";
import { elemNs, fragmentIds, resetRegistries } from "../src/registries.js";
import { setDocumentImpl, setNodeFor, setNodePeek } from "../src/state.js";

const holder = vi.hoisted(() => ({
  dom: null as FakeDom | null,
  page: null as DocumentImpl | null,
}));

vi.mock("../src/state.js", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../src/state.js")>();
  return {
    ...actual,
    get dom() {
      return holder.dom;
    },
    get windowObj() {
      return holder.page ? { document: holder.page } : null;
    },
    liveWindow: () => {
      if (!holder.page) throw new TypeError("dom-shim: no window is built");
      return { document: holder.page };
    },
  };
});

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

interface RecordedSetInnerHtml {
  contextId: number;
  contextNs: string | undefined;
  contextLocalName: string;
  html: string;
  scriptingOff: boolean;
}

// Minimal wasm DOM double capturing the scratch context element outerHTML uses to parse markup.
class FakeDom {
  nodes: FakeNode[] = [];
  setInnerHtmlCalls: RecordedSetInnerHtml[] = [];
  droppedIds: number[] = [];

  constructor() {
    this.reset();
  }

  reset(): void {
    this.nodes = [this.node(DOCUMENT_NODE, "#document", "")];
    this.setInnerHtmlCalls = [];
    this.droppedIds = [];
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

  textContent(id: number): string {
    const node = this.nodes[id];
    if (!node) return "";
    if (node.nodeType === TEXT_NODE) return node.nodeValue;
    return node.childIds.map((cid) => this.textContent(cid)).join("");
  }

  childIds(id: number): number[] {
    return this.nodes[id]?.childIds.slice() ?? [];
  }

  childCount(id: number): number {
    return this.nodes[id]?.childIds.length ?? 0;
  }

  childIdAt(id: number, index: number): number {
    return this.nodes[id]?.childIds[index] ?? -1;
  }

  firstElementChildId(id: number): number {
    for (const cid of this.nodes[id]?.childIds ?? []) {
      if (this.nodes[cid]?.nodeType === ELEMENT_NODE) return cid;
    }
    return -1;
  }

  lastElementChildId(id: number): number {
    const kids = this.nodes[id]?.childIds ?? [];
    for (let i = kids.length - 1; i >= 0; i--) {
      if (this.nodes[kids[i]]?.nodeType === ELEMENT_NODE) return kids[i];
    }
    return -1;
  }

  childElementCount(id: number): number {
    let count = 0;
    for (const cid of this.nodes[id]?.childIds ?? []) {
      if (this.nodes[cid]?.nodeType === ELEMENT_NODE) count++;
    }
    return count;
  }

  elementChildIds(id: number): Uint32Array {
    const out: number[] = [];
    for (const cid of this.nodes[id]?.childIds ?? []) {
      if (this.nodes[cid]?.nodeType === ELEMENT_NODE) out.push(cid);
    }
    return new Uint32Array(out);
  }

  adjacentElementSiblingId(id: number, forward: boolean): number {
    const pid = this.nodes[id]?.parent ?? -1;
    const kids = this.nodes[pid]?.childIds ?? [];
    const idx = kids.indexOf(id);
    if (idx < 0) return -1;
    const step = forward ? 1 : -1;
    for (let i = idx + step; i >= 0 && i < kids.length; i += step) {
      if (this.nodes[kids[i]]?.nodeType === ELEMENT_NODE) return kids[i];
    }
    return -1;
  }

  parentId(id: number): number {
    return this.nodes[id]?.parent ?? -1;
  }

  createElement(tag: string): number {
    const lower = tag.toLowerCase();
    return this.push(this.node(ELEMENT_NODE, lower.toUpperCase(), lower, "", HTML_NS));
  }

  // Mirrors wasm qual_name_for: a qualified name's prefix is dropped from the local name.
  createElementNS(ns: string, qualifiedName: string): number {
    const colon = qualifiedName.indexOf(":");
    const localName =
      colon > 0 && colon < qualifiedName.length - 1
        ? qualifiedName.slice(colon + 1)
        : qualifiedName;
    return this.createElementVerbatim(localName, ns);
  }

  createElementVerbatim(localName: string, ns: string): number {
    const isHtml = ns === HTML_NS;
    return this.push(
      this.node(
        ELEMENT_NODE,
        isHtml ? localName.toUpperCase() : localName,
        localName,
        "",
        ns || undefined,
      ),
    );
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

  insertBeforeNode(parent: number, child: number, ref: number): void {
    const parentNode = this.nodes[parent];
    const childNode = this.nodes[child];
    if (!parentNode || !childNode) return;
    this.detach(child);
    const idx = parentNode.childIds.indexOf(ref);
    if (idx >= 0) parentNode.childIds.splice(idx, 0, child);
    else parentNode.childIds.push(child);
    childNode.parent = parent;
  }

  removeNode(id: number): void {
    this.detach(id);
  }

  dropNode(id: number): boolean {
    this.detach(id);
    this.droppedIds.push(id);
    return true;
  }

  setAttribute(id: number, name: string, value: string): boolean {
    const node = this.nodes[id];
    if (!node) return false;
    for (let i = 0; i < node.attributes.length; i += 2) {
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
    for (let i = 0; i < node.attributes.length; i += 2) {
      if (node.attributes[i] === name) {
        node.attributes.splice(i, 2);
        return true;
      }
    }
    return false;
  }

  applyOps(json: string): number {
    const ops = JSON.parse(json) as Array<{
      kind: string;
      node?: number;
      html?: string;
      scriptingOff?: boolean;
    }>;
    let applied = 0;
    for (const op of ops) {
      if (op.kind !== "setInnerHtml" || typeof op.node !== "number") continue;
      const context = this.nodes[op.node];
      if (!context) continue;
      const html = op.html ?? "";
      this.setInnerHtmlCalls.push({
        contextId: op.node,
        contextNs: context.namespaceURI,
        contextLocalName: context.localName,
        html,
        scriptingOff: op.scriptingOff === true,
      });
      for (const cid of context.childIds.slice()) this.detach(cid);
      this.parseSimpleMarkup(op.node, context, html);
      applied++;
    }
    return applied;
  }

  querySelectorAllInSubtree(): number[] {
    return [];
  }

  insertedResourceDescendants(): number[] {
    return [];
  }

  querySelectorAll(): number[] {
    return [];
  }

  idAttribute(): string | null {
    return null;
  }

  isInclusiveAncestor(ancestor: number, nodeId: number): boolean {
    let cur = nodeId;
    while (cur >= 0) {
      if (cur === ancestor) return true;
      cur = this.nodes[cur]?.parent ?? -1;
    }
    return false;
  }

  private parseSimpleMarkup(parentId: number, context: FakeNode, html: string): void {
    const ns = context.namespaceURI ?? HTML_NS;
    const trimmed = html.trim();
    if (!trimmed.startsWith("<")) {
      if (html.length > 0) this.appendChildNode(parentId, this.createTextNode(html));
      return;
    }
    let pos = 0;
    while (pos < trimmed.length) {
      const open = trimmed.indexOf("<", pos);
      if (open < 0) {
        this.appendChildNode(parentId, this.createTextNode(trimmed.slice(pos)));
        break;
      }
      if (open > pos) {
        this.appendChildNode(parentId, this.createTextNode(trimmed.slice(pos, open)));
      }
      const close = trimmed.indexOf(">", open + 1);
      if (close < 0) {
        this.appendChildNode(parentId, this.createTextNode(trimmed.slice(open)));
        break;
      }
      const header = trimmed.slice(open + 1, close).trim();
      const spaceIdx = header.indexOf(" ");
      const rawTag = spaceIdx < 0 ? header : header.slice(0, spaceIdx);
      const rawAttrs = spaceIdx < 0 ? "" : header.slice(spaceIdx + 1);
      const endTag = `</${rawTag}>`;
      const endIdx = trimmed.indexOf(endTag, close + 1);
      if (endIdx < 0) {
        this.appendChildNode(parentId, this.createTextNode(trimmed.slice(open)));
        break;
      }
      const inner = trimmed.slice(close + 1, endIdx);
      pos = endIdx + endTag.length;

      const tag = ns === HTML_NS ? rawTag.toLowerCase() : rawTag;
      // Mirror HTML fragment parsing: table/row tags are ignored outside their table context.
      const tableCellDropped =
        ns === HTML_NS && (tag === "td" || tag === "th") && context.localName !== "tr";
      const tableRowDropped =
        ns === HTML_NS &&
        tag === "tr" &&
        context.localName !== "tbody" &&
        context.localName !== "thead" &&
        context.localName !== "tfoot";
      if (tableCellDropped || tableRowDropped) {
        if (inner.length > 0) this.parseSimpleMarkup(parentId, context, inner);
        continue;
      }

      // The HTML parser keeps a colon in a tag name, so parsed elements skip the prefix split.
      const elId = this.createElementVerbatim(tag, ns);
      for (const attr of rawAttrs.matchAll(/([a-zA-Z0-9-]+)="([^"]*)"/g)) {
        this.setAttribute(elId, attr[1], attr[2]);
      }
      const elNode = this.nodes[elId];
      if (inner.length > 0 && elNode) {
        this.parseSimpleMarkup(elId, elNode, inner);
      }
      this.appendChildNode(parentId, elId);
    }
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

let dom: FakeDom;
let page: DocumentImpl;
let wrappers: Map<number, NodeBase>;

function nodeFor(id: number): NodeBase | null {
  if (id < 0) return null;
  const cached = wrappers.get(id);
  if (cached) return cached;
  const info = dom.nodeIdentity(id);
  if (!info) return null;
  let node: NodeBase;
  if (info.nodeType === ELEMENT_NODE) {
    if (fragmentIds.has(id)) {
      node = new DocumentFragmentImpl(id, info);
    } else {
      const entry = elemNs.get(id);
      const ns = entry ? entry.ns : (info.namespaceURI ?? HTML_NS);
      const Cls = resolveElementClass(info.localName, ns);
      node = new Cls(id, info, InternalElementCtorToken);
    }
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

beforeEach(() => {
  resetRegistries();
  // One FakeDom per file: the shim binds dom.setAttribute on first use, so a fresh
  // instance per test would leave later tests writing attributes to the first one.
  dom ??= new FakeDom();
  dom.reset();
  holder.dom = dom;
  wrappers = new Map();
  setNodeFor(nodeFor);
  setNodePeek((id) => wrappers.get(id) ?? null);
  page = new DocumentImpl();
  holder.page = page;
  setDocumentImpl(page);
});

it("parses td.outerHTML in tr context and drops the scratch context node", () => {
  const tr = page.createElement("tr");
  const td = page.createElement("td");
  tr.appendChild(td);

  td.outerHTML = '<td class="k">9</td>';

  expect(dom.setInnerHtmlCalls).toHaveLength(1);
  expect(dom.setInnerHtmlCalls[0]).toMatchObject({
    contextNs: HTML_NS,
    contextLocalName: "tr",
    html: '<td class="k">9</td>',
    scriptingOff: false,
  });
  expect(dom.droppedIds).toContain(dom.setInnerHtmlCalls[0].contextId);
  const replacement = tr.firstElementChild;
  expect(replacement).toBeInstanceOf(Element);
  expect(replacement?.localName).toBe("td");
  expect(replacement?.getAttribute("class")).toBe("k");
  expect(replacement?.textContent).toBe("9");
});

it("parses tr.outerHTML in tbody context and preserves the row and cells", () => {
  const tbody = page.createElement("tbody");
  const tr = page.createElement("tr");
  tbody.appendChild(tr);

  tr.outerHTML = '<tr class="row"><td>2</td><td>3</td></tr>';

  expect(dom.setInnerHtmlCalls[0]).toMatchObject({
    contextNs: HTML_NS,
    contextLocalName: "tbody",
  });
  const row = tbody.firstElementChild;
  expect(row?.localName).toBe("tr");
  expect(row?.getAttribute("class")).toBe("row");
  expect(row?.childElementCount).toBe(2);
  expect(row?.firstElementChild?.textContent).toBe("2");
  expect(row?.lastElementChild?.textContent).toBe("3");
});

it("parses option.outerHTML in select context", () => {
  const select = page.createElement("select");
  const option = page.createElement("option");
  select.appendChild(option);

  option.outerHTML = '<option value="2">B</option>';

  expect(dom.setInnerHtmlCalls[0]).toMatchObject({
    contextNs: HTML_NS,
    contextLocalName: "select",
  });
  const replacement = select.firstElementChild;
  expect(replacement?.localName).toBe("option");
  expect(replacement?.getAttribute("value")).toBe("2");
  expect(replacement?.textContent).toBe("B");
});

it("replaces regular div and span children using the element parent context", () => {
  const div = page.createElement("div");
  const span = page.createElement("span");
  div.appendChild(span);

  span.outerHTML = '<span class="next">ok</span>';

  expect(dom.setInnerHtmlCalls[0]).toMatchObject({
    contextNs: HTML_NS,
    contextLocalName: "div",
  });
  expect(div.firstElementChild?.localName).toBe("span");
  expect(div.firstElementChild?.getAttribute("class")).toBe("next");
  expect(div.firstElementChild?.textContent).toBe("ok");
});

it("uses HTML body context when parent is a DocumentFragment", () => {
  const frag = page.createDocumentFragment();
  const div = page.createElement("div");
  frag.appendChild(div);

  div.outerHTML = "<span>in-fragment</span>";

  expect(dom.setInnerHtmlCalls[0]).toMatchObject({
    contextNs: HTML_NS,
    contextLocalName: "body",
  });
  expect(frag.firstElementChild?.localName).toBe("span");
  expect(frag.firstElementChild?.textContent).toBe("in-fragment");
});

it("preserves SVG and MathML parent namespaces as fragment parsing context", () => {
  const svg = page.createElementNS(SVG_NS, "svg");
  const rect = page.createElementNS(SVG_NS, "rect");
  svg.appendChild(rect);
  rect.outerHTML = '<circle r="4"></circle>';

  expect(dom.setInnerHtmlCalls[0]).toMatchObject({
    contextNs: SVG_NS,
    contextLocalName: "svg",
  });
  expect(svg.firstElementChild?.namespaceURI).toBe(SVG_NS);
  expect(svg.firstElementChild?.localName).toBe("circle");

  const math = page.createElementNS(MATHML_NS, "math");
  const mi = page.createElementNS(MATHML_NS, "mi");
  math.appendChild(mi);
  mi.outerHTML = "<mn>7</mn>";

  expect(dom.setInnerHtmlCalls[1]).toMatchObject({
    contextNs: MATHML_NS,
    contextLocalName: "math",
  });
  expect(math.firstElementChild?.namespaceURI).toBe(MATHML_NS);
  expect(math.firstElementChild?.localName).toBe("mn");
});

it("forwards scriptingOff when setting outerHTML in a scriptless HTML document", () => {
  const doc = page.implementation.createHTMLDocument("t");
  const host = doc.createElement("div");
  const child = doc.createElement("span");
  host.appendChild(child);

  child.outerHTML = "<b>x</b>";

  expect(dom.setInnerHtmlCalls[0]).toMatchObject({
    contextNs: HTML_NS,
    contextLocalName: "div",
    scriptingOff: true,
  });
});

it("throws NoModificationAllowedError when parent is null or Document", () => {
  const detached = page.createElement("div");
  expect(() => {
    detached.outerHTML = "<span>x</span>";
  }).toThrow();

  const html = page.createElement("html");
  dom.appendChildNode(0, html._id);
  expect(() => {
    html.outerHTML = "<html></html>";
  }).toThrow();
});

it("keeps a colon in the parent's local name whole for the scratch context", () => {
  const parent = page.createElement("dc:title");
  const span = page.createElement("span");
  parent.appendChild(span);

  span.outerHTML = "<b>x</b>";

  expect(dom.setInnerHtmlCalls[0]).toMatchObject({
    contextNs: HTML_NS,
    contextLocalName: "dc:title",
  });
  expect(parent.firstElementChild?.localName).toBe("b");
});

it("keeps a colon in a parsed SVG parent's local name for the scratch context", () => {
  const svg = page.createElementNS(SVG_NS, "svg");
  const seed = page.createElementNS(SVG_NS, "rect");
  svg.appendChild(seed);
  seed.outerHTML = "<x:title><rect></rect></x:title>";
  const parent = svg.firstElementChild;
  expect(parent?.localName).toBe("x:title");
  const child = parent?.firstElementChild;
  if (!child) throw new Error("expected a parsed child");

  child.outerHTML = "<circle></circle>";

  expect(dom.setInnerHtmlCalls[1]).toMatchObject({
    contextNs: SVG_NS,
    contextLocalName: "x:title",
  });
  expect(parent?.firstElementChild?.namespaceURI).toBe(SVG_NS);
});

it("keeps the neutral HTML div context in an XML document", () => {
  const doc = page.implementation.createDocument(null, "root", null);
  const parent = doc.createElementNS(HTML_NS, "title");
  doc.documentElement?.appendChild(parent);
  const child = doc.createElementNS(HTML_NS, "span");
  parent.appendChild(child);

  child.outerHTML = "<wrap><p>hi</p></wrap>";

  expect(dom.setInnerHtmlCalls[0]).toMatchObject({
    contextNs: HTML_NS,
    contextLocalName: "div",
  });
});

it("parses in the HTML namespace inside an HTML-encoded MathML annotation-xml", () => {
  for (const encoding of ["text/html", "Application/XHTML+XML"]) {
    const math = page.createElementNS(MATHML_NS, "math");
    const annotation = page.createElementNS(MATHML_NS, "annotation-xml");
    annotation.setAttribute("encoding", encoding);
    math.appendChild(annotation);
    const child = page.createElementNS(MATHML_NS, "mi");
    annotation.appendChild(child);

    child.outerHTML = "<x-foo>1</x-foo>";

    expect(dom.setInnerHtmlCalls.at(-1)).toMatchObject({
      contextNs: HTML_NS,
      contextLocalName: "annotation-xml",
    });
    expect(annotation.firstElementChild?.namespaceURI).toBe(HTML_NS);
  }
});

it("keeps the MathML namespace for annotation-xml without an HTML encoding", () => {
  const math = page.createElementNS(MATHML_NS, "math");
  const annotation = page.createElementNS(MATHML_NS, "annotation-xml");
  annotation.setAttribute("encoding", "application/mathml+xml");
  math.appendChild(annotation);
  const child = page.createElementNS(MATHML_NS, "mi");
  annotation.appendChild(child);

  child.outerHTML = "<mn>1</mn>";

  expect(dom.setInnerHtmlCalls[0]).toMatchObject({
    contextNs: MATHML_NS,
    contextLocalName: "annotation-xml",
  });
});

it("reads annotation-xml encoding in no namespace through the Element intrinsic", () => {
  const math = page.createElementNS(MATHML_NS, "math");
  const annotation = page.createElementNS(MATHML_NS, "annotation-xml");
  annotation.setAttributeNS("urn:other", "encoding", "text/html");
  Object.defineProperty(annotation, "getAttribute", { value: () => "text/html" });
  Object.defineProperty(annotation, "getAttributeNS", { value: () => "text/html" });
  math.appendChild(annotation);
  const child = page.createElementNS(MATHML_NS, "mi");
  annotation.appendChild(child);

  child.outerHTML = "<mn>1</mn>";

  expect(dom.setInnerHtmlCalls[0]).toMatchObject({ contextNs: MATHML_NS });

  const htmlAnnotation = page.createElementNS(MATHML_NS, "annotation-xml");
  htmlAnnotation.setAttribute("encoding", "text/html");
  const fail = () => {
    throw new Error("page override called");
  };
  Object.defineProperty(htmlAnnotation, "getAttribute", { value: fail });
  Object.defineProperty(htmlAnnotation, "getAttributeNS", { value: fail });
  math.appendChild(htmlAnnotation);
  const htmlChild = page.createElementNS(MATHML_NS, "mi");
  htmlAnnotation.appendChild(htmlChild);

  htmlChild.outerHTML = "<x-foo>1</x-foo>";

  expect(dom.setInnerHtmlCalls[1]).toMatchObject({ contextNs: HTML_NS });
});

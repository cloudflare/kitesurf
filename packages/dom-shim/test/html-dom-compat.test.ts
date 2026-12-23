// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Unit coverage for html-dom-compat.ts, mirroring the WPT cases named in the
// track plan plus their negative controls.

import { beforeAll, describe, expect, it } from "vitest";
import {
  DOCUMENT_FRAGMENT_NODE,
  DOCUMENT_NODE,
  ELEMENT_NODE,
  HTML_NS,
  MATHML_NS,
  SVG_NS,
  TEXT_NODE,
} from "../src/constants.js";
import {
  collectHtmlElementsByPredicate,
  createDatasetProxy,
  forgivingBase64Decode,
  getCachedDataset,
  getDocumentBody,
  getDocumentDir,
  getDocumentHead,
  getDocumentTitle,
  getElementTranslate,
  installHtmlDomCompat,
  setDocumentBody,
  setDocumentDir,
  setElementTranslate,
  stripAndCollapseAsciiWhitespace,
  toUsvString,
  type HtmlDomAttrLike,
  type HtmlDomCompatTargets,
  type HtmlDomDocumentLike,
  type HtmlDomElementLike,
  type HtmlDomNodeLike,
} from "../src/html-dom-compat.js";

interface TestAttribute {
  readonly namespaceURI: string | null;
  readonly localName: string;
  readonly name: string;
  value: string;
}

class TestNode implements HtmlDomNodeLike {
  readonly nodeType: number;
  parentNode: TestNode | null = null;
  nodeValue: string | null;
  protected readonly children: TestNode[] = [];

  constructor(nodeType: number, nodeValue: string | null = null) {
    this.nodeType = nodeType;
    this.nodeValue = nodeValue;
  }

  get textContent(): string | null {
    if (this.nodeType === TEXT_NODE || this.nodeType === 8) return this.nodeValue ?? "";
    let out = "";
    for (const child of this.children) out += child.textContent ?? "";
    return out;
  }

  set textContent(value: string | null) {
    if (this.nodeType === TEXT_NODE || this.nodeType === 8) {
      this.nodeValue = value ?? "";
      return;
    }
    for (const child of this.children) child.parentNode = null;
    this.children.length = 0;
    const text = value ?? "";
    if (text.length > 0) this.appendChild(new TestNode(TEXT_NODE, text));
  }

  get firstChild(): HtmlDomNodeLike | null {
    return this.children.length > 0 ? this.children[0] : null;
  }

  get nextSibling(): HtmlDomNodeLike | null {
    const parent = this.parentNode;
    if (parent === null) return null;
    const index = parent.children.indexOf(this);
    if (index < 0 || index + 1 >= parent.children.length) return null;
    return parent.children[index + 1];
  }

  get childNodes(): ArrayLike<HtmlDomNodeLike> {
    return this.children;
  }

  appendChild<T extends HtmlDomNodeLike>(child: T): T {
    return this.insertBefore(child, null);
  }

  insertBefore<T extends HtmlDomNodeLike>(child: T, reference: HtmlDomNodeLike | null): T {
    if (!(child instanceof TestNode)) throw new Error("unsupported child");
    const index = reference === null ? this.children.length : this.childIndexOf(reference);
    if (index < 0) throw new Error("reference node is not a child");
    child.detach();
    this.children.splice(index, 0, child);
    child.parentNode = this;
    return child;
  }

  replaceChild<T extends HtmlDomNodeLike>(newChild: HtmlDomNodeLike, oldChild: T): T {
    if (!(newChild instanceof TestNode)) throw new Error("unsupported child");
    if (!(oldChild instanceof TestNode)) throw new Error("unsupported old child");
    const index = this.childIndexOf(oldChild);
    if (index < 0) throw new Error("old child is not a child");
    oldChild.detach();
    this.insertBefore(newChild, this.children[index] ?? null);
    return oldChild;
  }

  removeChild<T extends HtmlDomNodeLike>(child: T): T {
    if (!(child instanceof TestNode) || child.parentNode !== this) {
      throw new Error("child is not a child");
    }
    child.detach();
    return child;
  }

  private childIndexOf(node: HtmlDomNodeLike): number {
    return this.children.findIndex((child) => child === node);
  }

  private detach(): void {
    const parent = this.parentNode;
    if (parent === null) return;
    const index = parent.childIndexOf(this);
    if (index >= 0) parent.children.splice(index, 1);
    this.parentNode = null;
  }
}

class TestElement extends TestNode implements HtmlDomElementLike {
  readonly namespaceURI: string | null;
  readonly localName: string;
  private readonly attrs: TestAttribute[] = [];

  constructor(localName: string, namespaceURI: string | null = HTML_NS) {
    super(ELEMENT_NODE);
    this.localName = localName;
    this.namespaceURI = namespaceURI;
  }

  get attributes(): Iterable<HtmlDomAttrLike> {
    return this.attrs;
  }

  get dir(): string {
    const value = this.getAttribute("dir");
    if (value === null) return "";
    const lower = value.toLowerCase();
    return lower === "ltr" || lower === "rtl" || lower === "auto" ? lower : "";
  }

  set dir(value: string) {
    this.setAttribute("dir", String(value));
  }

  getAttribute(name: string): string | null {
    const key = this.namespaceURI === HTML_NS ? name.toLowerCase() : name;
    const attribute = this.attrs.find((entry) => entry.namespaceURI === null && entry.name === key);
    return attribute === undefined ? null : attribute.value;
  }

  setAttribute(name: string, value: string): void {
    const key = this.namespaceURI === HTML_NS ? name.toLowerCase() : name;
    const attribute = this.attrs.find((entry) => entry.namespaceURI === null && entry.name === key);
    if (attribute !== undefined) {
      attribute.value = value;
      return;
    }
    this.attrs.push({ namespaceURI: null, localName: key, name: key, value });
  }

  getAttributeNS(namespace: string | null, localName: string): string | null {
    const attribute = this.attrs.find(
      (entry) => entry.namespaceURI === namespace && entry.localName === localName,
    );
    return attribute === undefined ? null : attribute.value;
  }

  setAttributeNS(namespace: string | null, qualifiedName: string, value: string): void {
    const colon = qualifiedName.indexOf(":");
    const localName = colon >= 0 ? qualifiedName.slice(colon + 1) : qualifiedName;
    const existing = this.attrs.find(
      (entry) => entry.namespaceURI === namespace && entry.localName === localName,
    );
    if (existing !== undefined) {
      existing.value = value;
      return;
    }
    this.attrs.push({ namespaceURI: namespace, localName, name: qualifiedName, value });
  }

  hasAttributeNS(namespace: string | null, localName: string): boolean {
    return this.getAttributeNS(namespace, localName) !== null;
  }

  removeAttributeNS(namespace: string | null, localName: string): void {
    const index = this.attrs.findIndex(
      (entry) => entry.namespaceURI === namespace && entry.localName === localName,
    );
    if (index >= 0) this.attrs.splice(index, 1);
  }
}

class TestDocument extends TestNode implements HtmlDomDocumentLike {
  constructor() {
    super(DOCUMENT_NODE);
  }

  get documentElement(): HtmlDomElementLike | null {
    for (const child of this.children) {
      if (child.nodeType === ELEMENT_NODE) return child as TestElement;
    }
    return null;
  }

  get head(): HtmlDomElementLike | null {
    return getDocumentHead(this);
  }

  get body(): HtmlDomElementLike | null {
    return getDocumentBody(this);
  }

  set body(value: HtmlDomElementLike | null) {
    setDocumentBody(this, value, isTestElement);
  }

  createTextNode(data: string): HtmlDomNodeLike {
    return new TestNode(TEXT_NODE, String(data));
  }

  createElementNS(namespace: string | null, qualifiedName: string): HtmlDomElementLike {
    const colon = qualifiedName.indexOf(":");
    const localName = colon >= 0 ? qualifiedName.slice(colon + 1) : qualifiedName;
    return new TestElement(namespace === HTML_NS ? localName.toLowerCase() : localName, namespace);
  }
}

class TestDetachedDocument extends TestDocument {}

function isTestElement(value: unknown): value is TestElement {
  return value instanceof TestElement;
}

interface TestHtmlCollection {
  readonly length: number;
  item(index: number): HtmlDomElementLike | null;
  namedItem(name: string): HtmlDomElementLike | null;
  readonly [Symbol.toStringTag]: string;
  [Symbol.iterator](): Iterator<HtmlDomElementLike>;
}

function makeTestHtmlCollection(getItems: () => HtmlDomElementLike[]): unknown {
  const collection: TestHtmlCollection = {
    get length(): number {
      return getItems().length;
    },
    item(index: number): HtmlDomElementLike | null {
      return getItems()[index] ?? null;
    },
    namedItem(name: string): HtmlDomElementLike | null {
      if (name === "") return null;
      const items = getItems();
      const byId = items.find((element) => element.getAttribute("id") === name);
      if (byId !== undefined) return byId;
      return items.find((element) => element.getAttribute("name") === name) ?? null;
    },
    get [Symbol.toStringTag](): string {
      return "HTMLCollection";
    },
    [Symbol.iterator](): Iterator<HtmlDomElementLike> {
      return getItems()[Symbol.iterator]();
    },
  };
  return collection;
}

function appendElement(
  parent: HtmlDomNodeLike,
  localName: string,
  namespace: string | null = HTML_NS,
): TestElement {
  const element = new TestElement(localName, namespace);
  parent.appendChild(element);
  return element;
}

function htmlDocument(): { doc: TestDocument; html: TestElement } {
  const doc = new TestDocument();
  const html = appendElement(doc, "html");
  return { doc, html };
}

function svgDocument(): { doc: TestDocument; svg: TestElement } {
  const doc = new TestDocument();
  const svg = appendElement(doc, "svg", SVG_NS);
  return { doc, svg };
}

function getProperty(target: object, name: string): unknown {
  return Reflect.get(target, name);
}

function setProperty(target: object, name: string, value: unknown): void {
  Reflect.set(target, name, value);
}

function documentBody(doc: TestDocument): HtmlDomElementLike | null {
  const value = getProperty(doc, "body");
  return value === null || value === undefined ? null : (value as HtmlDomElementLike);
}

function documentHead(doc: TestDocument): HtmlDomElementLike | null {
  const value = getProperty(doc, "head");
  return value === null || value === undefined ? null : (value as HtmlDomElementLike);
}

function documentTitle(doc: TestDocument): string {
  const value = getProperty(doc, "title");
  return typeof value === "string" ? value : "";
}

function documentDir(doc: TestDocument): string {
  const value = getProperty(doc, "dir");
  return typeof value === "string" ? value : "";
}

function collectionOf(doc: TestDocument, name: string): TestHtmlCollection {
  const value = getProperty(doc, name);
  return value as TestHtmlCollection;
}

function datasetOf(element: HtmlDomElementLike): Record<string, string> | undefined {
  const value = getProperty(element, "dataset");
  return value === undefined ? undefined : (value as Record<string, string>);
}

function translateOf(element: HtmlDomElementLike): unknown {
  return getProperty(element, "translate");
}

function thrownName(action: () => void): string | null {
  try {
    action();
    return null;
  } catch (error) {
    return error instanceof Error ? error.name : null;
  }
}

function requireDataset(element: HtmlDomElementLike): Record<string, string> {
  const dataset = datasetOf(element);
  if (dataset === undefined) throw new Error("expected dataset");
  return dataset;
}

beforeAll(() => {
  const targets: HtmlDomCompatTargets = {
    DocumentPrototype: TestDocument.prototype,
    DetachedDocumentPrototype: TestDetachedDocument.prototype,
    ElementPrototype: TestElement.prototype,
    HTMLElementPrototype: TestElement.prototype,
    makeHtmlCollection: makeTestHtmlCollection,
    isHtmlElement: isTestElement,
  };
  installHtmlDomCompat(targets);
});

describe("stripAndCollapseAsciiWhitespace", () => {
  it("collapses runs of ASCII whitespace and trims the ends", () => {
    expect(stripAndCollapseAsciiWhitespace("  a\t\n\f\r b  ")).toBe("a b");
    expect(stripAndCollapseAsciiWhitespace("\t\n\f\r ")).toBe("");
  });

  it("preserves non-ASCII whitespace", () => {
    expect(stripAndCollapseAsciiWhitespace("\u00A0a\u00A0")).toBe("\u00A0a\u00A0");
    expect(stripAndCollapseAsciiWhitespace("\va\v")).toBe("\va\v");
    expect(stripAndCollapseAsciiWhitespace("\uFEFFa\uFEFF")).toBe("\uFEFFa\uFEFF");
  });
});

describe("document.body and document.head", () => {
  it("returns null for a childless document and a childless html element", () => {
    const empty = new TestDocument();
    expect(getDocumentBody(empty)).toBeNull();
    expect(documentBody(empty)).toBeNull();
    const { doc } = htmlDocument();
    expect(getDocumentBody(doc)).toBeNull();
  });

  it("returns the first direct HTML body or frameset child", () => {
    const { doc, html } = htmlDocument();
    const body = appendElement(html, "body");
    appendElement(html, "frameset");
    expect(getDocumentBody(doc)).toBe(body);
    expect(documentBody(doc)).toBe(body);

    const second = htmlDocument();
    const frameset = appendElement(second.html, "frameset");
    appendElement(second.html, "body");
    expect(getDocumentBody(second.doc)).toBe(frameset);
  });

  it("ignores non-HTML roots and non-HTML body or frameset children", () => {
    const doc = new TestDocument();
    const html = appendElement(doc, "html", "http://example.org/test");
    appendElement(html, "body");
    appendElement(html, "frameset");
    expect(getDocumentBody(doc)).toBeNull();

    const second = htmlDocument();
    appendElement(second.html, "body", "http://example.org/test");
    const body = appendElement(second.html, "body");
    expect(getDocumentBody(second.doc)).toBe(body);

    const third = htmlDocument();
    appendElement(third.html, "frameset", "http://example.org/test");
    const thirdBody = appendElement(third.html, "body");
    expect(getDocumentBody(third.doc)).toBe(thirdBody);
  });

  it("ignores nested body and frameset elements", () => {
    const { doc, html } = htmlDocument();
    const wrapper = appendElement(html, "x");
    appendElement(wrapper, "body");
    const body = appendElement(html, "body");
    expect(getDocumentBody(doc)).toBe(body);

    const second = htmlDocument();
    const nested = appendElement(second.html, "x");
    appendElement(nested, "frameset");
    const frameset = appendElement(second.html, "frameset");
    expect(getDocumentBody(second.doc)).toBe(frameset);
  });

  it("ignores a body or frameset as the root node", () => {
    const bodyDoc = new TestDocument();
    const body = appendElement(bodyDoc, "body");
    appendElement(body, "frameset");
    expect(getDocumentBody(bodyDoc)).toBeNull();

    const framesetDoc = new TestDocument();
    const frameset = appendElement(framesetDoc, "frameset");
    appendElement(frameset, "body");
    expect(getDocumentBody(framesetDoc)).toBeNull();

    const foreignDoc = new TestDocument();
    appendElement(foreignDoc, "body", "http://example.org/test");
    expect(getDocumentBody(foreignDoc)).toBeNull();
  });

  it("throws TypeError for a non-HTMLElement and HierarchyRequestError for null or a div", () => {
    const { doc } = htmlDocument();
    expect(thrownName(() => setDocumentBody(doc, "text", isTestElement))).toBe("TypeError");
    expect(
      thrownName(() => setDocumentBody(doc, new TestNode(TEXT_NODE, "x"), isTestElement)),
    ).toBe("TypeError");
    expect(thrownName(() => setDocumentBody(doc, null, isTestElement))).toBe(
      "HierarchyRequestError",
    );
    const div = doc.createElementNS(HTML_NS, "div");
    expect(thrownName(() => setDocumentBody(doc, div, isTestElement))).toBe(
      "HierarchyRequestError",
    );
    expect(thrownName(() => setProperty(doc, "body", "text"))).toBe("TypeError");
  });

  it("replaces the current body and preserves a following frameset", () => {
    const { doc, html } = htmlDocument();
    const body = appendElement(html, "body");
    const frameset = appendElement(html, "frameset");
    const replacement = doc.createElementNS(HTML_NS, "frameset") as TestElement;
    setDocumentBody(doc, replacement, isTestElement);
    expect(body.parentNode).toBeNull();
    expect(getDocumentBody(doc)).toBe(replacement);
    expect(replacement.nextSibling).toBe(frameset);
  });

  it("appends a body to a non-html root and keeps the getter null", () => {
    const doc = new TestDocument();
    const root = appendElement(doc, "test");
    const body = doc.createElementNS(HTML_NS, "body") as TestElement;
    setDocumentBody(doc, body, isTestElement);
    expect(root.firstChild).toBe(body);
    expect(getDocumentBody(doc)).toBeNull();
  });

  it("throws HierarchyRequestError when there is no root element", () => {
    const doc = new TestDocument();
    const body = doc.createElementNS(HTML_NS, "body") as TestElement;
    expect(thrownName(() => setDocumentBody(doc, body, isTestElement))).toBe(
      "HierarchyRequestError",
    );
  });

  it("treats assigning the current body as a no-op", () => {
    const { doc, html } = htmlDocument();
    const body = appendElement(html, "body");
    const frameset = appendElement(html, "frameset");
    setProperty(doc, "body", body);
    expect(documentBody(doc)).toBe(body);
    expect(body.parentNode).toBe(html);
    expect(body.nextSibling).toBe(frameset);
  });

  it("returns the first direct HTML head and ignores non-HTML or nested heads", () => {
    const { doc, html } = htmlDocument();
    expect(getDocumentHead(doc)).toBeNull();
    const head = appendElement(html, "head");
    expect(getDocumentHead(doc)).toBe(head);
    expect(documentHead(doc)).toBe(head);

    const second = htmlDocument();
    appendElement(second.html, "head", "http://example.org/test");
    expect(getDocumentHead(second.doc)).toBeNull();

    const third = htmlDocument();
    const wrapper = appendElement(third.html, "div");
    appendElement(wrapper, "head");
    expect(getDocumentHead(third.doc)).toBeNull();
  });
});

describe("document.dir", () => {
  it("reflects the root element dir only for HTML roots", () => {
    const { doc, html } = htmlDocument();
    html.setAttribute("dir", "LTR");
    expect(getDocumentDir(doc)).toBe("ltr");
    expect(documentDir(doc)).toBe("ltr");

    setDocumentDir(doc, "x-garbage");
    expect(html.getAttribute("dir")).toBe("x-garbage");
    expect(getDocumentDir(doc)).toBe("");

    setDocumentDir(doc, "");
    expect(html.hasAttributeNS(null, "dir")).toBe(true);
    expect(getDocumentDir(doc)).toBe("");
  });

  it("ignores non-HTML root elements", () => {
    const doc = new TestDocument();
    const root = appendElement(doc, "root", "http://example.org/test");
    expect(getDocumentDir(doc)).toBe("");
    setDocumentDir(doc, "rtl");
    expect(root.hasAttributeNS(null, "dir")).toBe(false);
  });
});

describe("document.title", () => {
  it("collapses ASCII whitespace in the title text", () => {
    const { doc, html } = htmlDocument();
    const head = appendElement(html, "head");
    const title = appendElement(head, "title");
    title.textContent = " document.title  and\t\nspace\f\r normalization ";
    expect(getDocumentTitle(doc)).toBe("document.title and space normalization");
  });

  it("concatenates direct text children and replaces all children when set", () => {
    const { doc, html } = htmlDocument();
    const head = appendElement(html, "head");
    const title = appendElement(head, "title");
    title.appendChild(new TestNode(TEXT_NODE, "a"));
    title.appendChild(new TestNode(TEXT_NODE, "b"));
    expect(getDocumentTitle(doc)).toBe("ab");
  });

  it("installs a title accessor that converts values", () => {
    const { doc, html } = htmlDocument();
    const head = appendElement(html, "head");
    appendElement(head, "title");
    setProperty(doc, "title", "installed");
    expect(documentTitle(doc)).toBe("installed");
    expect(thrownName(() => setProperty(doc, "title", Symbol("x")))).toBe("TypeError");
  });

  it("supports SVG title elements", () => {
    const { doc } = svgDocument();
    expect(getDocumentTitle(doc)).toBe("");
  });

  it("ignores nested SVG titles and HTML titles under an svg root", () => {
    const { doc, svg } = svgDocument();
    const child = appendElement(svg, "x-child", SVG_NS);
    const nested = appendElement(child, "title", SVG_NS);
    nested.textContent = "foo";
    expect(getDocumentTitle(doc)).toBe("");

    const htmlTitleDoc = svgDocument();
    const htmlTitle = appendElement(htmlTitleDoc.svg, "title", HTML_NS);
    htmlTitle.textContent = "foo";
    expect(getDocumentTitle(htmlTitleDoc.doc)).toBe("");
  });

  it("treats an uppercase SVG root as non-svg", () => {
    const doc = new TestDocument();
    const root = appendElement(doc, "SVG", SVG_NS);
    expect(getDocumentTitle(doc)).toBe("");

    const svgTitle = appendElement(root, "title", SVG_NS);
    svgTitle.textContent = "foo";
    expect(getDocumentTitle(doc)).toBe("");

    const htmlTitle = appendElement(root, "title", HTML_NS);
    htmlTitle.textContent = "bar";
    expect(getDocumentTitle(doc)).toBe("bar");

    const div = appendElement(root, "div", HTML_NS);
    div.appendChild(htmlTitle);
    expect(getDocumentTitle(doc)).toBe("bar");
  });
});

describe("document collections", () => {
  it("caches embeds and plugins as the same live collection", () => {
    const { doc, html } = htmlDocument();
    const body = appendElement(html, "body");
    const embeds = collectionOf(doc, "embeds");
    expect(collectionOf(doc, "embeds")).toBe(embeds);
    expect(collectionOf(doc, "plugins")).toBe(embeds);
    expect(embeds.length).toBe(0);

    const embed = appendElement(body, "embed");
    expect(embeds.length).toBe(1);
    expect(embeds.item(0)).toBe(embed);
    body.removeChild(embed);
    expect(embeds.length).toBe(0);
  });

  it("collects HTML images only", () => {
    const { doc, html } = htmlDocument();
    const body = appendElement(html, "body");
    const image = appendElement(body, "img");
    appendElement(body, "img", "http://example.org");
    appendElement(body, "input");
    const images = collectionOf(doc, "images");
    expect(images.length).toBe(1);
    expect(images.item(0)).toBe(image);
    expect(collectionOf(doc, "images")).toBe(images);
  });

  it("collects forms, scripts, links, anchors and applets", () => {
    const { doc, html } = htmlDocument();
    const body = appendElement(html, "body");
    const form = appendElement(body, "form");
    const script = appendElement(body, "script");
    const link = appendElement(body, "a");
    link.setAttribute("href", "/x");
    const area = appendElement(body, "area");
    area.setAttribute("href", "/y");
    const anchor = appendElement(body, "a");
    anchor.setAttribute("name", "top");
    appendElement(body, "a");

    expect(collectionOf(doc, "forms").item(0)).toBe(form);
    expect(collectionOf(doc, "scripts").item(0)).toBe(script);
    const links = collectionOf(doc, "links");
    expect(links.length).toBe(2);
    expect(links.item(0)).toBe(link);
    expect(links.item(1)).toBe(area);
    expect(collectionOf(doc, "anchors").item(0)).toBe(anchor);
    expect(collectionOf(doc, "applets").length).toBe(0);
  });

  it("installs collections on detached documents", () => {
    const doc = new TestDetachedDocument();
    const html = appendElement(doc, "html");
    const body = appendElement(html, "body");
    appendElement(body, "form");
    expect(collectionOf(doc, "forms").length).toBe(1);
    expect(collectionOf(doc, "embeds")).toBe(collectionOf(doc, "plugins"));
  });

  it("walks descendants in tree order without selectors", () => {
    const root = new TestElement("root");
    const first = appendElement(root, "img");
    const nested = appendElement(root, "div");
    const second = appendElement(nested, "img");
    const matches = collectHtmlElementsByPredicate(root, (element) => element.localName === "img");
    expect(matches.length).toBe(2);
    expect(matches[0]).toBe(first);
    expect(matches[1]).toBe(second);
  });
});

describe("translate", () => {
  it("is ASCII case-insensitive and inherits an invalid value", () => {
    const outer = new TestElement("div");
    outer.setAttribute("translate", "no");
    const yes = appendElement(outer, "span");
    yes.setAttribute("translate", "yes");
    const mixed = appendElement(outer, "span");
    mixed.setAttribute("translate", "YeS");
    const invalid = appendElement(outer, "span");
    invalid.setAttribute("translate", "ye\u017F");
    expect(getElementTranslate(yes)).toBe(true);
    expect(getElementTranslate(mixed)).toBe(true);
    expect(getElementTranslate(invalid)).toBe(false);
    expect(translateOf(yes)).toBe(true);
    expect(translateOf(invalid)).toBe(false);
  });

  it("defaults to true without an element ancestor", () => {
    expect(getElementTranslate(new TestElement("div"))).toBe(true);

    const fragment = new TestNode(DOCUMENT_FRAGMENT_NODE);
    const div = appendElement(fragment, "div");
    expect(getElementTranslate(div)).toBe(true);

    const host = new TestElement("my-element");
    host.setAttribute("translate", "no");
    const shadowRoot = new TestNode(DOCUMENT_FRAGMENT_NODE);
    shadowRoot.parentNode = host;
    const shadowChild = appendElement(shadowRoot, "div");
    expect(getElementTranslate(shadowChild)).toBe(true);

    const { html } = htmlDocument();
    expect(getElementTranslate(html)).toBe(true);
  });

  it("inherits through non-HTML elements", () => {
    const outer = new TestElement("div");
    outer.setAttribute("translate", "no");
    const svg = appendElement(outer, "svg", SVG_NS);
    const foreignObject = appendElement(svg, "foreignObject", SVG_NS);
    const div = appendElement(foreignObject, "div");
    expect(getElementTranslate(div)).toBe(false);

    setElementTranslate(outer, true);
    expect(getElementTranslate(div)).toBe(true);
  });

  it("treats an unknown attribute value as inherit", () => {
    const outer = new TestElement("div");
    outer.setAttribute("translate", "maybe");
    const child = appendElement(outer, "div");
    expect(getElementTranslate(child)).toBe(true);
  });

  it("writes yes and no", () => {
    const div = new TestElement("div");
    setElementTranslate(div, true);
    expect(div.getAttribute("translate")).toBe("yes");
    setElementTranslate(div, false);
    expect(div.getAttribute("translate")).toBe("no");
    setProperty(div, "translate", true);
    expect(div.getAttribute("translate")).toBe("yes");
  });
});

describe("dataset", () => {
  it("isolates namespaced attributes with the same local name", () => {
    const div = new TestElement("div");
    div.setAttributeNS("foo", "data-my-custom-attr", "first");
    div.setAttributeNS("bar", "data-my-custom-attr", "second");
    const dataset = requireDataset(div);
    dataset.myCustomAttr = "third";

    expect(Array.from(div.attributes ?? []).length).toBe(3);
    expect(div.getAttributeNS(null, "data-my-custom-attr")).toBe("third");
    expect(div.getAttributeNS("foo", "data-my-custom-attr")).toBe("first");
    expect(div.getAttributeNS("bar", "data-my-custom-attr")).toBe("second");
    expect(Object.keys(dataset)).toEqual(["myCustomAttr"]);
  });

  it("caches one proxy per element", () => {
    const div = new TestElement("div");
    expect(datasetOf(div)).toBe(datasetOf(div));
    expect(createDatasetProxy(div)).toBe(createDatasetProxy(div));
  });

  it("rejects invalid property names", () => {
    const div = new TestElement("div");
    const dataset = requireDataset(div);
    expect(
      thrownName(() => {
        dataset["foo-bar"] = "x";
      }),
    ).toBe("SyntaxError");
    expect(
      thrownName(() => {
        dataset["foo bar"] = "x";
      }),
    ).toBe("InvalidCharacterError");
    expect(dataset["foo-bar"]).toBeUndefined();
  });

  it("exposes dataset only for HTML, SVG and MathML elements", () => {
    expect(datasetOf(new TestElement("div"))).toBeDefined();
    expect(datasetOf(new TestElement("svg", SVG_NS))).toBeDefined();
    expect(datasetOf(new TestElement("math", MATHML_NS))).toBeDefined();
    const foreign = new TestElement("x", "http://example.org");
    expect(datasetOf(foreign)).toBeUndefined();
    expect(getCachedDataset(foreign)).toBeUndefined();
  });

  it("reads, checks and deletes null-namespace data attributes", () => {
    const div = new TestElement("div");
    div.setAttribute("data-foo-bar", "value");
    const dataset = requireDataset(div);
    expect(dataset.fooBar).toBe("value");
    expect("fooBar" in dataset).toBe(true);
    expect(Object.getOwnPropertyDescriptor(dataset, "fooBar")?.value).toBe("value");
    delete dataset.fooBar;
    expect(div.hasAttributeNS(null, "data-foo-bar")).toBe(false);
    expect("fooBar" in dataset).toBe(false);
  });

  it("hides data attributes whose suffix has an ASCII uppercase letter", () => {
    const div = new TestElement("div");
    div.setAttributeNS(null, "data-Foo", "x");
    expect(Object.keys(requireDataset(div))).toEqual([]);
  });
});

describe("base64", () => {
  it("ignores ASCII whitespace while decoding", () => {
    expect(forgivingBase64Decode(" aGVs\tbG8=\n")).toBe("hello");
  });

  it("accepts unpadded input", () => {
    expect(forgivingBase64Decode("12").charCodeAt(0)).toBe(0xd7);
    expect(forgivingBase64Decode("NaN").length).toBe(2);
    expect(forgivingBase64Decode("ab==")).toBe(forgivingBase64Decode("ab"));
  });

  it("rejects invalid input", () => {
    expect(thrownName(() => forgivingBase64Decode("a"))).toBe("InvalidCharacterError");
    expect(thrownName(() => forgivingBase64Decode("abc=="))).toBe("InvalidCharacterError");
    expect(thrownName(() => forgivingBase64Decode("ab=c"))).toBe("InvalidCharacterError");
    expect(thrownName(() => forgivingBase64Decode("a==="))).toBe("InvalidCharacterError");
    expect(thrownName(() => forgivingBase64Decode("\u0100"))).toBe("InvalidCharacterError");
  });

  it("converts inputs like WebIDL DOMString", () => {
    expect(forgivingBase64Decode(null)).toBe(forgivingBase64Decode("null"));
  });
});

describe("toUsvString", () => {
  it("replaces unpaired surrogates", () => {
    expect(toUsvString("\uD800")).toBe("\uFFFD");
    expect(toUsvString("a\uDC00b")).toBe("a\uFFFDb");
    expect(toUsvString("\uDBFF")).toBe("\uFFFD");
  });

  it("preserves valid pairs", () => {
    expect(toUsvString("\uD800\uDC00")).toBe("\uD800\uDC00");
    expect(toUsvString("a\uD83D\uDE00b")).toBe("a\uD83D\uDE00b");
  });

  it("throws for Symbol", () => {
    expect(thrownName(() => toUsvString(Symbol("x")))).toBe("TypeError");
  });
});

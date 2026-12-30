// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { DOCUMENT_FRAGMENT_NODE, HTML_NS, MATHML_NS, SVG_NS } from "../src/constants.js";
import type {
  Element,
  HTMLInputElement,
  HTMLOptionElement,
  HTMLSelectElement,
  HTMLTextAreaElement,
} from "../src/element/index.js";
import { buildDocument } from "../src/index.js";
import { KsEvent } from "../src/events/event.js";
import { type NodeBase } from "../src/node-base.js";
import { elemNs } from "../src/registries.js";
import { liveDocument } from "../src/state.js";
import { FakeDom } from "./fake-dom.js";

interface DialogElement extends Element {
  open: boolean;
  returnValue: string;
  show(): void;
  showModal(): void;
}

interface DetailsElement extends Element {
  open: boolean;
  name: string;
}

let page: PageDom;

class PageDom extends FakeDom {
  override setAttribute(id: number, name: string, value: string): boolean {
    return FakeDom.prototype.setAttribute.call(page, id, name, value);
  }
  override removeAttribute(id: number, name: string): boolean {
    return FakeDom.prototype.removeAttribute.call(page, id, name);
  }
}

function open(): void {
  page = new PageDom("<div></div>");
  // oxlint-disable-next-line kitesurf/no-chained-type-assertions -- partial DomHandle fixture.
  const handle = page as unknown as Parameters<typeof buildDocument>[0];
  buildDocument(handle, { pageUrl: "https://example.test/", initialCookieString: "" });
  vi.stubGlobal("document", liveDocument());
}

function errorName(run: () => unknown): string {
  try {
    run();
  } catch (error) {
    return String(Reflect.get(Object(error), "name"));
  }
  return "no error";
}

function cloneShadow(node: object): unknown {
  const clone: unknown = Reflect.get(node, "cloneNode");
  if (typeof clone !== "function") throw new TypeError("no cloneNode");
  return Reflect.apply(clone, node, [true]);
}

beforeEach(() => {
  open();
});

afterEach(() => {
  vi.unstubAllGlobals();
});

it("cloning a mixed tree resets select selectedness to the content attributes", () => {
  const doc = liveDocument();
  const root = doc.createElement("div");
  const span = doc.createElement("span");
  span.textContent = "label";
  root.append("text", span);

  const single = doc.createElement("select") as HTMLSelectElement;
  const a = doc.createElement("option") as HTMLOptionElement;
  a.value = "a";
  a.textContent = "a";
  const b = doc.createElement("option") as HTMLOptionElement;
  b.value = "b";
  b.textContent = "b";
  single.append(a, b);
  single.options[1].selected = true;

  const multiple = doc.createElement("select") as HTMLSelectElement;
  multiple.multiple = true;
  const x = doc.createElement("option") as HTMLOptionElement;
  x.value = "x";
  const y = doc.createElement("option") as HTMLOptionElement;
  y.value = "y";
  y.setAttribute("selected", "");
  multiple.append(x, y);
  x.selected = true;
  y.selected = false;

  root.append(single, multiple);
  const clone = root.cloneNode(true) as Element;
  const singleClone = clone.children[1] as HTMLSelectElement;
  const multipleClone = clone.children[2] as HTMLSelectElement;
  expect(singleClone.selectedIndex).toBe(0);
  expect(singleClone.value).toBe("a");
  expect(multipleClone.options[0].selected).toBe(false);
  expect(multipleClone.options[1].selected).toBe(true);
});

it("cloning a mixed tree copies control state without sharing it", () => {
  const doc = liveDocument();
  const root = doc.createElement("div");
  root.append(doc.createElement("span"), "text");
  const checkbox = doc.createElement("input") as HTMLInputElement;
  checkbox.type = "checkbox";
  checkbox.checked = true;
  checkbox.indeterminate = true;
  const textInput = doc.createElement("input") as HTMLInputElement;
  textInput.value = "typed";
  const area = doc.createElement("textarea") as HTMLTextAreaElement;
  area.value = "edited";
  root.append(checkbox, textInput, area);

  const clone = root.cloneNode(true) as Element;
  const checkboxClone = clone.children[1] as HTMLInputElement;
  const inputClone = clone.children[2] as HTMLInputElement;
  const areaClone = clone.children[3] as HTMLTextAreaElement;
  expect(checkboxClone.checked).toBe(true);
  expect(checkboxClone.indeterminate).toBe(true);
  expect(inputClone.value).toBe("typed");
  expect(areaClone.value).toBe("edited");

  checkboxClone.checked = false;
  checkboxClone.indeterminate = false;
  inputClone.value = "other";
  areaClone.value = "other";
  expect(checkbox.checked).toBe(true);
  expect(checkbox.indeterminate).toBe(true);
  expect(textInput.value).toBe("typed");
  expect(area.value).toBe("edited");
});

it("cloning dialog and details keeps open state and drops transient dialog state", () => {
  const doc = liveDocument();
  const root = doc.createElement("div");
  root.append(doc.createElement("span"), "x");
  const dialog = doc.createElement("dialog") as DialogElement;
  dialog.showModal();
  dialog.returnValue = "yes";
  const details = doc.createElement("details") as DetailsElement;
  details.open = true;
  details.name = "grp";
  root.append(dialog, details);

  const clone = root.cloneNode(true) as Element;
  const dialogClone = clone.children[1] as DialogElement;
  const detailsClone = clone.children[2] as DetailsElement;
  expect(dialogClone.open).toBe(true);
  expect(dialogClone.returnValue).toBe("");
  expect(() => dialogClone.show()).not.toThrow();
  expect(detailsClone.open).toBe(true);
  expect(detailsClone.name).toBe("grp");
});

it("cloning a mixed tree drops listeners, handlers, and expandos but keeps attributes", () => {
  const doc = liveDocument();
  const root = doc.createElement("div");
  root.append(doc.createElement("span"), "x");
  const button = doc.createElement("button");
  let calls = 0;
  button.addEventListener("click", () => calls++);
  Reflect.set(button, "onclick", () => calls++);
  Reflect.set(button, "pageTag", 42);
  const sibling = doc.createElement("button");
  sibling.setAttribute("onclick", "mark()");
  root.append(button, sibling);

  const clone = root.cloneNode(true) as Element;
  const buttonClone = clone.children[1];
  const siblingClone = clone.children[2];
  buttonClone.dispatchEvent(new KsEvent("click"));
  expect(calls).toBe(0);
  expect(Reflect.get(buttonClone, "pageTag")).toBeUndefined();
  expect(siblingClone.getAttribute("onclick")).toBe("mark()");
});

it("cloning inside a shadow root detaches the clone and rejects cloning the root", () => {
  const doc = liveDocument();
  const host = doc.createElement("div");
  const shadow = host.attachShadow({ mode: "open" });
  const box = doc.createElement("div");
  const span = doc.createElement("span");
  span.textContent = "a";
  const comment = doc.createComment("c");
  box.append(span, comment);
  shadow.append(box);

  const clone = box.cloneNode(true) as Element;
  expect(clone.parentNode).toBeNull();
  expect(clone.firstChild?.nodeName).toBe("SPAN");
  expect(clone.firstChild?.textContent).toBe("a");
  expect(clone.childNodes[1]?.nodeValue).toBe("c");
  expect(box.parentNode).toBe(shadow);
  expect(shadow.firstChild).toBe(box);
  expect(errorName(() => cloneShadow(shadow))).toBe("NotSupportedError");
});

it("cloning a mixed tree preserves comments and foreign namespaces", () => {
  const doc = liveDocument();
  const root = doc.createElement("div");
  const span = doc.createElement("span");
  span.textContent = "plain";
  const created = doc.createComment("created");
  const edited = doc.createComment("before");
  edited.data = "edited";
  const svg = doc.createElementNS(SVG_NS, "svg:rect");
  const gradient = doc.createElementNS(SVG_NS, "linearGradient");
  const math = doc.createElementNS(MATHML_NS, "math");
  root.append(span, "text", created, edited, svg, gradient, math);

  const clone = root.cloneNode(true) as Element;
  const comments = Array.from(clone.childNodes).filter((n) => n.nodeType === 8);
  expect(comments.map((n) => n.nodeValue)).toEqual(["created", "edited"]);
  const svgClone = clone.children[1];
  const gradientClone = clone.children[2];
  const mathClone = clone.children[3];
  expect(svgClone.namespaceURI).toBe(SVG_NS);
  expect(svgClone.prefix).toBe("svg");
  expect(svgClone.localName).toBe("rect");
  expect(gradientClone.namespaceURI).toBe(SVG_NS);
  expect(gradientClone.localName).toBe("linearGradient");
  expect(mathClone.namespaceURI).toBe(MATHML_NS);
  expect(mathClone.localName).toBe("math");
});

it("cloning a mixed tree copies materialized template contents and light children", () => {
  const doc = liveDocument();
  const root = doc.createElement("div");
  const lead = doc.createElement("span");
  lead.textContent = "lead";
  const tail = doc.createElement("span");
  tail.textContent = "tail";
  const tpl = doc.createElement("template");
  const content = tpl.content;
  if (!content) throw new Error("template has no content");
  const b = doc.createElement("b");
  b.textContent = "x";
  const inner = doc.createElement("template");
  const innerContent = inner.content;
  if (!innerContent) throw new Error("inner template has no content");
  const em = doc.createElement("em");
  em.textContent = "y";
  innerContent.append(em);
  const i = doc.createElement("i");
  content.append(b, inner, i);
  const light = doc.createElement("p");
  light.textContent = "light";
  tpl.append(light);
  root.append(lead, tpl, tail);

  const clone = root.cloneNode(true) as Element;
  expect(Array.from(clone.children, (child) => child.localName)).toEqual([
    "span",
    "template",
    "span",
  ]);
  expect(clone.children[0].textContent).toBe("lead");
  expect(clone.children[2].textContent).toBe("tail");
  const tplCopy = clone.children[1];
  const copyContent = tplCopy.content;
  if (!copyContent) throw new Error("template clone has no content");
  expect(Array.from(copyContent.children, (child) => child.localName)).toEqual([
    "b",
    "template",
    "i",
  ]);
  expect(copyContent.querySelector("b")?.textContent).toBe("x");
  const innerCopy = copyContent.querySelector("template");
  if (!innerCopy) throw new Error("missing nested template clone");
  const innerCopyContent = innerCopy.content;
  if (!innerCopyContent) throw new Error("inner template clone has no content");
  expect(Array.from(innerCopyContent.children, (child) => child.localName)).toEqual(["em"]);
  expect(innerCopyContent.querySelector("em")?.textContent).toBe("y");
  expect(Array.from(tplCopy.children, (child) => child.localName)).toEqual(["p"]);
  expect(tplCopy.children[0].textContent).toBe("light");

  copyContent.appendChild(doc.createElement("u"));
  expect(content.querySelector("u")).toBeNull();
  content.appendChild(doc.createElement("s"));
  expect(copyContent.querySelector("s")).toBeNull();

  const shallow = tpl.cloneNode(false) as Element;
  const shallowContent = shallow.content;
  if (!shallowContent) throw new Error("shallow template clone has no content");
  expect(shallowContent.childNodes.length).toBe(0);
});

it("importing and cloning mixed template contents keeps state and leaves elemNs empty", () => {
  const doc = liveDocument();
  const tpl = doc.createElement("template");
  const content = tpl.content;
  if (!content) throw new Error("template has no content");
  const span = doc.createElement("span");
  span.textContent = "ordinary";
  span.setAttributeNS("urn:test", "p:name", "yes");
  const text = doc.createTextNode("text");
  const lone = doc.createComment("\uD800");
  const svg = doc.createElementNS(SVG_NS, "svg:rect");
  const textInput = doc.createElement("input") as HTMLInputElement;
  textInput.value = "typed";
  const checkbox = doc.createElement("input") as HTMLInputElement;
  checkbox.type = "checkbox";
  checkbox.checked = true;
  checkbox.indeterminate = true;
  const area = doc.createElement("textarea") as HTMLTextAreaElement;
  area.value = "edited";
  const inner = doc.createElement("template");
  const innerContent = inner.content;
  if (!innerContent) throw new Error("inner template has no content");
  const em = doc.createElement("em");
  em.textContent = "y";
  innerContent.append(em);
  content.append(span, text, lone, svg, textInput, checkbox, area, inner);
  const htmlEntriesBefore = Array.from(elemNs.values()).filter((entry) => entry.ns === HTML_NS);

  const verify = (frag: Element) => {
    expect(frag.nodeType).toBe(DOCUMENT_FRAGMENT_NODE);
    expect(frag.childNodes.length).toBe(8);
    const kids = Array.from(frag.childNodes);
    const copiedSpan = kids[0] as Element;
    expect(copiedSpan.localName).toBe("span");
    expect(copiedSpan.textContent).toBe("ordinary");
    expect(copiedSpan.getAttributeNS("urn:test", "name")).toBe("yes");
    expect(kids[1]?.nodeValue).toBe("text");
    expect(kids[2]?.nodeValue).toBe("\uD800");
    const copiedSvg = kids[3] as Element;
    expect(copiedSvg.namespaceURI).toBe(SVG_NS);
    expect(copiedSvg.prefix).toBe("svg");
    expect(copiedSvg.localName).toBe("rect");
    const copiedText = kids[4] as HTMLInputElement;
    expect(copiedText.value).toBe("typed");
    const copiedCheckbox = kids[5] as HTMLInputElement;
    expect(copiedCheckbox.checked).toBe(true);
    expect(copiedCheckbox.indeterminate).toBe(true);
    const copiedArea = kids[6] as HTMLTextAreaElement;
    expect(copiedArea.value).toBe("edited");
    const copiedInner = kids[7] as Element;
    const copiedInnerContent = copiedInner.content;
    if (!copiedInnerContent) throw new Error("inner template clone has no content");
    expect(copiedInnerContent.children[0]?.localName).toBe("em");
    expect(copiedInnerContent.children[0]?.textContent).toBe("y");
  };

  const imported = doc.importNode(content, true) as Element;
  verify(imported);
  expect(imported.ownerDocument).toBe(doc);
  expect(Array.from(imported.childNodes).every((node) => node.ownerDocument === doc)).toBe(true);

  const cloned = content.cloneNode(true) as Element;
  verify(cloned);

  const htmlEntriesAfter = Array.from(elemNs.values()).filter((entry) => entry.ns === HTML_NS);
  expect(htmlEntriesAfter.length).toBe(htmlEntriesBefore.length);
});

it("importing XML and XHTML elements into the HTML document applies HTML tagName rules", () => {
  const doc = liveDocument();
  const asNode = (value: unknown): NodeBase => value as NodeBase;
  const nullDoc = doc.implementation.createDocument(null, "root");
  const nullEl = nullDoc.createElement("Foo");
  const importedNull = doc.importNode(asNode(nullEl), true) as Element;
  expect(importedNull.namespaceURI).toBeNull();
  expect(importedNull.localName).toBe("Foo");
  expect(importedNull.tagName).toBe("Foo");
  expect(importedNull.ownerDocument).toBe(doc);

  const xhtmlDoc = doc.implementation.createDocument(HTML_NS, "html");
  const xhtmlEl = xhtmlDoc.createElement("Foo");
  const importedXhtml = doc.importNode(asNode(xhtmlEl), true) as Element;
  expect(importedXhtml.namespaceURI).toBe(HTML_NS);
  expect(importedXhtml.localName).toBe("Foo");
  expect(importedXhtml.tagName).toBe("FOO");
  expect(importedXhtml.ownerDocument).toBe(doc);

  const div = xhtmlDoc.createElement("div");
  const importedDiv = doc.importNode(asNode(div), true) as Element;
  expect(importedDiv.localName).toBe("div");
  expect(importedDiv.tagName).toBe("DIV");
});

it("shallow fragment imports and clones return empty distinct fragments", () => {
  const doc = liveDocument();
  const frag = doc.createDocumentFragment();
  frag.appendChild(doc.createElement("span"));
  const imported = doc.importNode(frag, false) as Element;
  expect(imported.nodeType).toBe(DOCUMENT_FRAGMENT_NODE);
  expect(imported.childNodes.length).toBe(0);
  expect(imported).not.toBe(frag);
  const cloned = frag.cloneNode(false) as Element;
  expect(cloned.nodeType).toBe(DOCUMENT_FRAGMENT_NODE);
  expect(cloned.childNodes.length).toBe(0);
  expect(cloned).not.toBe(frag);
  expect(cloned).not.toBe(imported);
});

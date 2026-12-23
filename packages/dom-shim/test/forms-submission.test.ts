// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// form-data first: it starts the element/index cycle, so the classes it extends are already
// evaluated when it runs. Starting from element/index instead reaches web-events.ts through
// dialog.ts before html-element.ts has defined HTMLElement.
import { FormData } from "../src/form-data.js";
import { beforeEach, describe, expect, it, vi } from "vitest";
import {
  COMMENT_NODE,
  DOCUMENT_FRAGMENT_NODE,
  DOCUMENT_NODE,
  ELEMENT_NODE,
  HTML_NS,
  TEXT_NODE,
} from "../src/constants.js";
import { DocumentImpl } from "../src/document.js";
import {
  HTML_ELEMENT_INTERFACES,
  HTMLElement,
  InternalElementCtorToken,
  resolveElementClass,
} from "../src/element/index.js";
import type { Element } from "../src/element/index.js";
import { activateLabel } from "../src/element/element.js";
import { declaredElementNamespace } from "../src/element/html-tag.js";
import {
  collectFormEntries,
  encodeFormBody,
  normalizeLineBreaksCrlf,
  setFormDataEventConstructor,
  toUsvString,
} from "../src/element/forms/submission.js";
import { KsFormDataEvent } from "../src/events/web-events.js";
import type * as Idl from "../src/idl/types.generated.js";
import { CommentNode, GenericNode, TextNode, type WrapperInfo } from "../src/node-base.js";
import type { NodeBase } from "../src/node-base.js";
import {
  HtmlCollectionCls,
  makeDOMTokenList,
  makeHtmlCollection,
  makeNodeList,
  scopedQuerySelector,
  scopedQuerySelectorAll,
} from "../src/collections.js";
import { resetRegistries } from "../src/registries.js";
import { cache as wrapperCache } from "../src/registries.js";
import {
  setDocumentImpl,
  setMakeDOMTokenList,
  setMakeHtmlCollection,
  setMakeNodeList,
  setNodeFor,
  setNodePeek,
  setScopedQueries,
  setWindowObj,
  setWindowProxy,
} from "../src/state.js";
import { installWindow } from "../src/window.js";
import type { FakeNode } from "./fake-node.js";

const holder = vi.hoisted(() => ({ dom: null as FakeDom | null }));

vi.mock("../src/state.js", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../src/state.js")>();
  return {
    ...actual,
    get dom() {
      return holder.dom;
    },
  };
});

// The wasm DOM surface these tests touch: identities, child links, attributes, the ID lookup and
// a tag/attribute selector subset. It mirrors blitz's HTML lowercasing and namespace reporting.
class FakeDom {
  nodes: FakeNode[] = [];
  special = new Set<number>();
  bodyId = -1;
  focusId = -1;

  constructor() {
    this.reset();
  }

  reset(): void {
    this.nodes = [this.node(DOCUMENT_NODE, "#document", "")];
    this.special.clear();
    this.bodyId = -1;
    this.focusId = -1;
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
  childIds(id: number): number[] {
    return this.nodes[id]?.childIds.slice() ?? [];
  }
  childCount(id: number): number {
    return this.nodes[id]?.childIds.length ?? 0;
  }
  childIdAt(id: number, index: number): number {
    return this.nodes[id]?.childIds[index] ?? -1;
  }
  parentId(id: number): number {
    return this.nodes[id]?.parent ?? -1;
  }
  getElementById(id: string): number {
    for (let i = 0; i < this.nodes.length; i++) {
      const node = this.nodes[i];
      const at = node.attributes.indexOf("id");
      if (at >= 0 && node.attributes[at + 1] === id) return i;
    }
    return -1;
  }
  shadowRootId(): number {
    return -1;
  }
  containingShadowRootId(): number {
    return -1;
  }
  assignedSlotOf(): number {
    return -1;
  }
  textContent(id: number): string {
    const node = this.nodes[id];
    if (!node) return "";
    if (node.nodeType === TEXT_NODE) return node.nodeValue;
    if (node.nodeType === COMMENT_NODE) return "";
    let out = "";
    for (const child of node.childIds) out += this.textContent(child);
    return out;
  }
  querySelector(selector: string): number {
    const matches = this.querySelectorAll(selector);
    return matches.length > 0 ? matches[0] : -1;
  }
  querySelectorAll(selector: string): number[] {
    return this.descendantsOf(0).filter((id) => matchesSelector(this.nodes[id], selector));
  }
  querySelectorAllInSubtree(rootId: number, selector: string): number[] {
    return this.descendantsOf(rootId).filter((id) => matchesSelector(this.nodes[id], selector));
  }
  closestInTree(id: number, selector: string): number {
    for (let cur = id; cur >= 0; cur = this.nodes[cur]?.parent ?? -1) {
      if (matchesSelector(this.nodes[cur], selector)) return cur;
    }
    return -1;
  }
  createElement(tag: string): number {
    return this.push(this.node(ELEMENT_NODE, tag.toUpperCase(), tag));
  }
  createElementNS(ns: string, localName: string): number {
    const isHtml = ns === HTML_NS;
    return this.push(
      this.node(
        ELEMENT_NODE,
        isHtml ? localName.toUpperCase() : localName,
        localName,
        "",
        ns === "" || isHtml ? undefined : ns,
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
  setAttribute(id: number, name: string, value: string): boolean {
    const node = this.nodes[id];
    if (!node) return false;
    const at = node.attributes.indexOf(name);
    if (at < 0) node.attributes.push(name, value);
    else node.attributes[at + 1] = value;
    return true;
  }
  removeAttribute(id: number, name: string): boolean {
    const node = this.nodes[id];
    if (!node) return true;
    const at = node.attributes.indexOf(name);
    if (at < 0) return true;
    node.attributes.splice(at, 2);
    return true;
  }
  appendChildNode(parent: number, child: number): void {
    const parentNode = this.nodes[parent];
    const childNode = this.nodes[child];
    if (!parentNode || !childNode) return;
    this.detach(child);
    parentNode.childIds.push(child);
    childNode.parent = parent;
  }
  insertBeforeNode(parent: number, child: number, ref: number): boolean {
    const parentNode = this.nodes[parent];
    const childNode = this.nodes[child];
    if (!parentNode || !childNode) return false;
    this.detach(child);
    const at = ref >= 0 ? parentNode.childIds.indexOf(ref) : -1;
    if (at < 0) parentNode.childIds.push(child);
    else parentNode.childIds.splice(at, 0, child);
    childNode.parent = parent;
    return true;
  }
  removeNode(id: number): void {
    this.detach(id);
  }
  deepCloneNode(id: number): number {
    const source = this.nodes[id];
    if (!source) return 0;
    const copy = this.node(
      source.nodeType,
      source.nodeName,
      source.localName,
      source.nodeValue,
      source.namespaceURI,
    );
    copy.attributes = source.attributes.slice();
    const copyId = this.push(copy);
    for (const child of source.childIds) {
      this.appendChildNode(copyId, this.deepCloneNode(child));
    }
    return copyId;
  }
  insertedResourceDescendants(): number[] {
    return [];
  }
  descendantsOf(id: number): number[] {
    const out: number[] = [];
    const walk = (nodeId: number): void => {
      for (const child of this.nodes[nodeId]?.childIds ?? []) {
        out.push(child);
        walk(child);
      }
    };
    walk(id);
    return out;
  }
  fastpathMarkSpecial(id: number): void {
    this.special.add(id);
  }
  setInputText(): boolean {
    return false;
  }
  setCheckboxChecked(): boolean {
    return false;
  }
  setSelectLabel(): boolean {
    return false;
  }
  setFocus(id: number): void {
    this.focusId = id;
  }
  clearFocus(): void {
    this.focusId = -1;
  }
  baseURL(): string {
    return "about:blank";
  }
  baseEpoch(): number {
    return 0;
  }
  documentBaseURL(): string {
    return "about:blank";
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

// A comma-separated list of `tag`, `[attr]` and `tag[attr=value]` selectors is all the form,
// label and radio-group code queries.
function matchesSelector(node: FakeNode | undefined, selector: string): boolean {
  if (!node || node.nodeType !== ELEMENT_NODE) return false;
  return selector.split(",").some((simple) => matchesSimple(node, simple.trim()));
}

function matchesSimple(node: FakeNode, selector: string): boolean {
  let rest = selector;
  const tag = /^[a-zA-Z][a-zA-Z0-9-]*/.exec(rest);
  if (tag) {
    if (node.localName.toLowerCase() !== tag[0].toLowerCase()) return false;
    rest = rest.slice(tag[0].length);
  }
  while (rest.length > 0) {
    const attribute =
      /^\[\s*([a-zA-Z_:][-a-zA-Z0-9_:.]*)\s*(?:=\s*(?:"([^"]*)"|'([^']*)'|([^\]\s]*)))?\s*\]/.exec(
        rest,
      );
    if (!attribute) return false;
    rest = rest.slice(attribute[0].length);
    const at = node.attributes.indexOf(attribute[1]);
    if (at < 0) return false;
    const expected = attribute[2] ?? attribute[3] ?? attribute[4];
    if (expected !== undefined && node.attributes[at + 1] !== expected) return false;
  }
  return true;
}

const fakeDom = new FakeDom();
let page: DocumentImpl;
let body: HTMLElement;
let wrappers: Map<number, NodeBase>;

function nodeFor(id: number): NodeBase | null {
  if (id < 0) return null;
  // Production registers every live wrapper, and listener lookups read that registry only.
  if (id === 0) {
    wrapperCache.set(0, page);
    return page;
  }
  const cached = wrappers.get(id);
  if (cached) return cached;
  const info = fakeDom.nodeIdentity(id);
  if (!info) return null;
  let node: NodeBase;
  if (info.nodeType === ELEMENT_NODE) {
    const elemNsValue = declaredElementNamespace(id, info);
    const Cls = resolveElementClass(info.localName, elemNsValue);
    node = new Cls(id, info, InternalElementCtorToken);
    if (elemNsValue !== HTML_NS) fakeDom.fastpathMarkSpecial(id);
  } else if (info.nodeType === TEXT_NODE) {
    node = new TextNode(id, info);
  } else if (info.nodeType === COMMENT_NODE) {
    node = new CommentNode(id, info);
  } else {
    node = new GenericNode(id, info);
  }
  wrappers.set(id, node);
  wrapperCache.set(id, node);
  return node;
}

beforeEach(() => {
  resetRegistries();
  fakeDom.reset();
  holder.dom = fakeDom;
  wrappers = new Map();
  setNodeFor(nodeFor);
  setNodePeek((id) => wrappers.get(id) ?? null);
  setMakeHtmlCollection(makeHtmlCollection);
  setMakeDOMTokenList(makeDOMTokenList);
  setMakeNodeList(makeNodeList);
  setScopedQueries(scopedQuerySelector, scopedQuerySelectorAll);
  page = new DocumentImpl();
  setDocumentImpl(page);
  const built = installWindow(page);
  setWindowObj(built.windowObj);
  setWindowProxy(built.window);
  setFormDataEventConstructor(KsFormDataEvent);
  body = expectHtmlElement(page.createElement("body"));
  fakeDom.bodyId = body._id;
  fakeDom.appendChildNode(0, body._id);
});

function expectHtmlElement(value: unknown): HTMLElement {
  if (!(value instanceof HTMLElement)) throw new Error("expected an HTMLElement");
  return value;
}

function makeElement(tag: string): HTMLElement {
  return expectHtmlElement(page.createElement(tag));
}

function makeForm(): FormTarget {
  const form = makeElement("form");
  body.appendChild(form);
  return formOf(form);
}

function child(parent: Element, tag: string, attributes: Record<string, string> = {}): HTMLElement {
  const element = makeElement(tag);
  for (const [name, value] of Object.entries(attributes)) element.setAttribute(name, value);
  parent.appendChild(element);
  return element;
}

function html(element: unknown): HTMLElement {
  if (!(element instanceof HTMLElement)) throw new Error("expected an HTMLElement");
  return element;
}

function formOf(element: unknown): FormTarget {
  if (!(element instanceof HTML_ELEMENT_INTERFACES.HTMLFormElement)) {
    throw new Error("expected a form");
  }
  return element;
}

type FormTarget = InstanceType<typeof HTML_ELEMENT_INTERFACES.HTMLFormElement>;

// Entries a formdata listener observed, in dispatch order.
function recordFormData(form: Element): Array<[string, string | File]> {
  const captured: Array<[string, string | File]> = [];
  form.addEventListener("formdata", (event: Idl.Event) => {
    const formData: unknown = Reflect.get(event, "formData");
    if (!(formData instanceof FormData)) throw new Error("expected event.formData to be FormData");
    captured.length = 0;
    for (const entry of formData.entries()) captured.push(entry);
  });
  return captured;
}

function entriesOf(form: FormTarget): Array<[string, string | File]> {
  return Array.from(new FormData(form).entries());
}

describe("form.submit()", () => {
  it("skips the submit event and interactive validation but still builds the entry list", () => {
    const form = makeForm();
    child(form, "input", { name: "a", value: "1", required: "" });
    const events: string[] = [];
    form.addEventListener("submit", () => events.push("submit"));
    form.addEventListener("invalid", () => events.push("invalid"));
    form.addEventListener("formdata", () => events.push("formdata"));

    formOf(form).submit();

    expect(events).toEqual(["formdata"]);
  });

  it("performs submission from inside a submit listener instead of aborting", () => {
    const form = makeForm();
    child(form, "input", { name: "a", value: "1" });
    const formDataEvents: number[] = [];
    form.addEventListener("formdata", () => formDataEvents.push(formDataEvents.length));
    let observedInside = -1;
    let nested = 0;
    form.addEventListener("submit", () => {
      formOf(form).submit();
      // submit() runs the entry list synchronously, so formdata fired before this line.
      observedInside = formDataEvents.length;
      nested++;
    });

    formOf(form).requestSubmit();

    expect(nested).toBe(1);
    expect(observedInside).toBe(1);
  });
});

describe("form.requestSubmit()", () => {
  it("runs interactive validation and aborts when a control is invalid", () => {
    const form = makeForm();
    const input = child(form, "input", { name: "a", required: "" });
    const events: string[] = [];
    input.addEventListener("invalid", () => events.push("invalid"));
    form.addEventListener("submit", () => events.push("submit"));
    form.addEventListener("formdata", () => events.push("formdata"));

    formOf(form).requestSubmit();

    expect(events).toEqual(["invalid"]);
  });

  it("fires a bubbling cancelable SubmitEvent and aborts on preventDefault", () => {
    const form = makeForm();
    child(form, "input", { name: "a", value: "1" });
    const seen: Array<{ submitter: unknown; bubbles: boolean; cancelable: boolean }> = [];
    form.addEventListener("submit", (event: Idl.Event) => {
      seen.push({
        submitter: Reflect.get(event, "submitter"),
        bubbles: event.bubbles,
        cancelable: event.cancelable,
      });
      event.preventDefault();
    });
    const formDataEvents: number[] = [];
    form.addEventListener("formdata", () => formDataEvents.push(1));

    formOf(form).requestSubmit();

    expect(seen).toEqual([{ submitter: null, bubbles: true, cancelable: true }]);
    expect(formDataEvents).toHaveLength(0);
  });

  it("submits x/y coordinates for a nameless image submitter in FormData and form submission", () => {
    const form = makeForm();
    const img = child(form, "input", { type: "image" });
    const fd = new FormData(formOf(form), html(img));
    expect(Array.from(fd.entries())).toEqual([
      ["x", "0"],
      ["y", "0"],
    ]);
  });

  it("skips validation when the form is novalidate or the submitter is formnovalidate", () => {
    const noValidateForm = makeForm();
    noValidateForm.setAttribute("novalidate", "");
    child(noValidateForm, "input", { name: "a", required: "" });
    let submitted = 0;
    noValidateForm.addEventListener("submit", (event: Idl.Event) => {
      submitted++;
      event.preventDefault();
    });
    formOf(noValidateForm).requestSubmit();
    expect(submitted).toBe(1);

    const form = makeForm();
    child(form, "input", { name: "a", required: "" });
    const button = child(form, "button", { type: "submit", formnovalidate: "" });
    let submitter: unknown = null;
    form.addEventListener("submit", (event: Idl.Event) => {
      submitter = Reflect.get(event, "submitter");
      event.preventDefault();
    });
    formOf(form).requestSubmit(html(button));
    expect(submitter).toBe(button);
  });

  it("ignores a reentrant requestSubmit from the submit handler", () => {
    const form = makeForm();
    child(form, "input", { name: "a", value: "1" });
    let count = 0;
    form.addEventListener("submit", (event: Idl.Event) => {
      count++;
      formOf(form).requestSubmit();
      event.preventDefault();
    });

    formOf(form).requestSubmit();

    expect(count).toBe(1);
  });

  it("does nothing on a disconnected form", () => {
    const form = makeElement("form");
    child(form, "input", { name: "a", value: "1" });
    let count = 0;
    form.addEventListener("submit", () => count++);

    formOf(form).requestSubmit();

    expect(count).toBe(0);
  });

  it("throws a TypeError for a non-submitter and NotFoundError for a foreign submitter", () => {
    const form = makeForm();
    const other = makeForm();
    const foreign = child(other, "button", { type: "submit" });

    expect(() => formOf(form).requestSubmit(html(body))).toThrow(TypeError);
    let thrown: unknown = null;
    try {
      formOf(form).requestSubmit(html(foreign));
    } catch (error) {
      thrown = error;
    }
    expect(thrown).toBeInstanceOf(DOMException);
    expect((thrown as DOMException).name).toBe("NotFoundError");
  });
});

describe("form.elements", () => {
  it("excludes input[type=image] and keeps length equal to elements.length", () => {
    const form = makeForm();
    child(form, "input", { type: "image", name: "img" });
    child(form, "input", { name: "a", value: "1" });
    child(form, "button", { type: "submit" });

    expect(formOf(form).elements.length).toBe(2);
    expect(formOf(form).length).toBe(2);
    const tags = Array.from(formOf(form).elements).map((element) => element.nodeName);
    expect(tags).toEqual(["INPUT", "BUTTON"]);
  });

  it("still includes submit, reset and button inputs, fieldset, output and object", () => {
    const form = makeForm();
    child(form, "input", { type: "submit" });
    child(form, "input", { type: "reset" });
    child(form, "input", { type: "button" });
    child(form, "fieldset");
    child(form, "output");
    child(form, "object");

    const tags = Array.from(formOf(form).elements).map((element) => element.nodeName);
    expect(tags).toEqual(["INPUT", "INPUT", "INPUT", "FIELDSET", "OUTPUT", "OBJECT"]);
  });

  it("submits an image submitter's coordinates in tree order", () => {
    const form = makeForm();
    child(form, "input", { name: "first", value: "1" });
    const image = child(form, "input", { type: "image", name: "img" });
    child(form, "input", { name: "last", value: "2" });
    const captured = recordFormData(form);

    formOf(form).requestSubmit(html(image));

    expect(captured).toEqual([
      ["first", "1"],
      ["img.x", "0"],
      ["img.y", "0"],
      ["last", "2"],
    ]);
  });
});

describe("form data entries", () => {
  it("gives an empty file input an empty File of type application/octet-stream", () => {
    const form = makeForm();
    child(form, "input", { type: "file", name: "f" });
    const captured = recordFormData(form);

    const entries = entriesOf(form);
    const value = entries[0]?.[1];
    expect(entries[0]?.[0]).toBe("f");
    expect(value).toBeInstanceOf(File);
    const file = value as File;
    expect(file.name).toBe("");
    expect(file.size).toBe(0);
    expect(file.type).toBe("application/octet-stream");

    formOf(form).submit();
    const submitted = captured[0]?.[1];
    expect(submitted).toBeInstanceOf(File);
    expect((submitted as File).type).toBe("application/octet-stream");
  });

  it("converts lone surrogates in names and values to U+FFFD", () => {
    const form = makeForm();
    child(form, "input", { type: "hidden", name: "a\uDC01", value: "b\uDC01" });
    const captured = recordFormData(form);

    expect(entriesOf(form)).toEqual([["a\uFFFD", "b\uFFFD"]]);
    expect(collectFormEntries(formOf(form), null, "UTF-8")).toEqual([["a\uFFFD", "b\uFFFD"]]);

    formOf(form).submit();
    expect(captured).toEqual([["a\uFFFD", "b\uFFFD"]]);
  });

  it("keeps newlines in FormData and normalizes them only when encoding", () => {
    const form = makeForm();
    child(form, "input", { type: "hidden", name: "a\nb", value: "c\n\rd" });
    child(form, "input", { type: "hidden", name: "e", value: "f\rg" });

    expect(entriesOf(form)).toEqual([
      ["a\nb", "c\n\rd"],
      ["e", "f\rg"],
    ]);
    expect(collectFormEntries(formOf(form), null, "UTF-8")).toEqual([
      ["a\nb", "c\n\rd"],
      ["e", "f\rg"],
    ]);
  });

  it("excludes an option under a disabled optgroup from both paths", () => {
    const form = makeForm();
    const select = child(form, "select", { name: "s", multiple: "" });
    const disabledGroup = child(select, "optgroup", { disabled: "" });
    child(disabledGroup, "option", { value: "1", selected: "" });
    child(select, "option", { value: "2", selected: "" });
    const captured = recordFormData(form);

    expect(entriesOf(form)).toEqual([["s", "2"]]);

    formOf(form).submit();
    expect(captured).toEqual([["s", "2"]]);
  });
});

describe("FormData construction", () => {
  it("throws TypeError for a non-form argument and a non-submitter", () => {
    const form = makeForm();
    expect(() => new FormData(html(body) as never)).toThrow(TypeError);
    expect(() => new FormData(formOf(form), html(body))).toThrow(TypeError);
  });

  it("throws NotFoundError for a submitter owned by another form", () => {
    const form = makeForm();
    const other = makeForm();
    const foreign = child(other, "button", { type: "submit" });
    let thrown: unknown = null;
    try {
      new FormData(formOf(form), html(foreign));
    } catch (error) {
      thrown = error;
    }
    expect(thrown).toBeInstanceOf(DOMException);
    expect((thrown as DOMException).name).toBe("NotFoundError");
  });

  it("throws InvalidStateError when a formdata listener constructs another FormData", () => {
    const form = makeForm();
    child(form, "input", { name: "a", value: "1" });
    let caught: unknown = null;
    form.addEventListener("formdata", () => {
      try {
        new FormData(formOf(form));
      } catch (error) {
        caught = error;
      }
    });

    new FormData(formOf(form));

    expect(caught).toBeInstanceOf(DOMException);
    expect((caught as DOMException).name).toBe("InvalidStateError");
  });

  it("silently aborts a reentrant form.submit() from a formdata listener", () => {
    const form = makeForm();
    child(form, "input", { name: "a", value: "1" });
    let events = 0;
    let thrown: unknown = null;
    form.addEventListener("formdata", () => {
      events++;
      try {
        formOf(form).submit();
      } catch (error) {
        thrown = error;
      }
    });

    new FormData(formOf(form));

    expect(events).toBe(1);
    expect(thrown).toBeNull();
  });
});

describe("encoding", () => {
  it("converts unpaired surrogates and normalizes line breaks", () => {
    expect(toUsvString("a\uDC01b")).toBe("a\uFFFDb");
    expect(toUsvString("a\uD83D\uDCA9b")).toBe("a\uD83D\uDCA9b");
    expect(normalizeLineBreaksCrlf("a\nb\rc\r\nd\n\re")).toBe("a\r\nb\r\nc\r\nd\r\n\r\ne");
  });

  it("normalizes text/plain names, values and filenames", () => {
    const { body: encoded } = encodeFormBody(
      "text/plain",
      [
        ["a\nb", "c\n\rd"],
        ["f", new File([], "b\nc")],
      ],
      "UTF-8",
    );
    expect(encoded).toBe("a\r\nb=c\r\n\r\nd\r\nf=b\r\nc\r\n");
  });

  it("normalizes urlencoded names, values and filenames", () => {
    const { body: encoded } = encodeFormBody(
      "application/x-www-form-urlencoded",
      [
        ["a\nb", "c\nd"],
        ["f", new File([], "b\nc")],
      ],
      "UTF-8",
    );
    expect(encoded).toBe("a%0D%0Ab=c%0D%0Ad&f=b%0D%0Ac");
  });

  it("normalizes multipart names and values but not filenames", () => {
    const { body: encoded } = encodeFormBody(
      "multipart/form-data",
      [
        ["a\nb", "c\nd"],
        ["a\n\rb", "x"],
        ["f", new File([], "b\nc")],
      ],
      "UTF-8",
    );
    expect(encoded).toContain('name="a%0D%0Ab"');
    expect(encoded).toContain('name="a%0D%0A%0D%0Ab"');
    expect(encoded).toContain("c\r\nd\r\n");
    expect(encoded).toContain('filename="b%0Ac"');
    expect(encoded).not.toContain("b%0D%0Ac");
  });
});

describe("fieldset and label", () => {
  it("returns the same live elements collection on every read", () => {
    const fieldset = makeElement("fieldset");
    body.appendChild(fieldset);
    const legend = child(fieldset, "legend");
    const inLegend = child(legend, "input", { name: "a" });
    const direct = child(fieldset, "input", { name: "b" });
    const nested = child(fieldset, "fieldset");
    const deep = child(nested, "input", { name: "c" });

    const collection: unknown = Reflect.get(fieldset, "elements");
    expect(collection).toBeInstanceOf(HtmlCollectionCls);
    expect(Reflect.get(fieldset, "elements")).toBe(collection);
    expect(Array.from(collection as HtmlCollectionCls)).toEqual([inLegend, direct, nested, deep]);
  });

  it("reports a null form for labelable controls that are not form-associated", () => {
    const label = makeElement("label");
    label.setAttribute("for", "p");
    body.appendChild(label);
    const progress = child(body, "progress", { id: "p" });

    expect(Reflect.get(label, "control")).toBe(progress);
    expect(Reflect.get(label, "form")).toBeNull();
  });

  it("forwards a click from non-interactive content to the labelled control", () => {
    for (const tag of ["a", "object", "input"]) {
      const label = makeElement("label");
      label.setAttribute("for", "c");
      body.appendChild(label);
      const control = child(body, "input", { id: "c", type: "checkbox" });
      const attributes: Record<string, string> = tag === "input" ? { type: "hidden" } : {};
      if (tag === "object") attributes.tabindex = "0";
      const descendant = child(label, tag, attributes);

      activateLabel(descendant);

      expect(Reflect.get(control, "checked")).toBe(true);
      control.removeAttribute("id");
      label.remove();
      control.remove();
    }
  });

  it("does not forward a click from interactive content", () => {
    const cases: Array<{ tag: string; attributes: Record<string, string> }> = [
      { tag: "a", attributes: { href: "#" } },
      { tag: "button", attributes: {} },
      { tag: "label", attributes: {} },
    ];
    for (const testCase of cases) {
      const label = makeElement("label");
      label.setAttribute("for", "c");
      body.appendChild(label);
      const control = child(body, "input", { id: "c", type: "checkbox" });
      const descendant = child(label, testCase.tag, testCase.attributes);

      activateLabel(descendant);

      expect(Reflect.get(control, "checked")).toBe(false);
      control.removeAttribute("id");
      label.remove();
      control.remove();
    }
  });

  it("does not activate or focus a disabled labelled control", () => {
    const label = makeElement("label");
    label.setAttribute("for", "c");
    body.appendChild(label);
    const descendant = child(label, "span");
    const control = child(body, "input", { id: "c", type: "checkbox", disabled: "" });
    let focused = 0;
    control.addEventListener("focus", () => focused++);

    activateLabel(descendant);

    expect(Reflect.get(control, "checked")).toBe(false);
    expect(focused).toBe(0);
  });

  it("focuses text controls it activates without triggering focus-visible on checkboxes", () => {
    const label = makeElement("label");
    label.setAttribute("for", "c");
    body.appendChild(label);
    const descendant = child(label, "span");
    const checkbox = child(body, "input", { id: "c", type: "checkbox" });
    let checkboxFocused = 0;
    checkbox.addEventListener("focus", () => checkboxFocused++);

    activateLabel(descendant);

    expect(Reflect.get(checkbox, "checked")).toBe(true);
    expect(checkboxFocused).toBe(0);

    const textLabel = makeElement("label");
    textLabel.setAttribute("for", "t");
    body.appendChild(textLabel);
    const textInput = child(body, "input", { id: "t", type: "text" });
    let textFocused = 0;
    textInput.addEventListener("focus", () => textFocused++);

    activateLabel(textLabel);
    expect(textFocused).toBe(1);
  });
});

describe("form.reset()", () => {
  it("restores the current value attribute and textContent, not a cached default", () => {
    const form = makeForm();
    const input = child(form, "input", { name: "a", value: "first" });
    const textarea = child(form, "textarea", { name: "t" });

    input.setAttribute("value", "changed");
    Reflect.set(input, "value", "typed");
    Reflect.set(textarea, "value", "typed");
    textarea.textContent = "reset-text";

    formOf(form).reset();

    expect(Reflect.get(input, "value")).toBe("changed");
    expect(Reflect.get(textarea, "value")).toBe("reset-text");
  });
});

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { beforeEach, describe, expect, it, vi } from "vitest";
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
import {
  HtmlCollectionCls,
  makeDOMTokenList,
  makeHtmlCollection,
  makeNodeList,
} from "../src/collections.js";
import {
  HTMLElement,
  HTMLInputElement,
  HTMLOptGroupElement,
  HTMLOptionElement,
  HTMLSelectElement,
  HTMLTextAreaElement,
  InternalElementCtorToken,
  resolveElementClass,
  type Element,
} from "../src/element/index.js";
import { declaredElementNamespace } from "../src/element/html-tag.js";
import {
  isSelectValueMissing,
  onSelectTreeMutation,
  placeholderLabelOptionOf,
} from "../src/element/forms/select-options.js";
import {
  CommentNode,
  GenericNode,
  NodeBase,
  TextNode,
  type WrapperInfo,
} from "../src/node-base.js";
import { resetRegistries } from "../src/registries.js";
import {
  setDocumentImpl,
  setMakeDOMTokenList,
  setMakeHtmlCollection,
  setMakeNodeList,
  setNodeFor,
  setNodePeek,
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

// The wasm DOM surface these tests touch: identities, child links, attributes, text, and the
// create calls the shim makes. Namespace reporting mirrors blitz, which omits the HTML
// namespace and keeps every other one.
class FakeDom {
  nodes: FakeNode[] = [];
  bodyId = -1;
  constructor() {
    this.reset();
  }
  reset(): void {
    this.nodes = [this.node(DOCUMENT_NODE, "#document", "")];
    this.bodyId = -1;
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
    return selector === "body" ? this.bodyId : -1;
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
  insertBeforeNode(parent: number, child: number, reference: number): void {
    const parentNode = this.nodes[parent];
    const childNode = this.nodes[child];
    if (!parentNode || !childNode) return;
    this.detach(child);
    const at = parentNode.childIds.indexOf(reference);
    if (at < 0) parentNode.childIds.push(child);
    else parentNode.childIds.splice(at, 0, child);
    childNode.parent = parent;
  }
  removeNode(id: number): void {
    this.detach(id);
  }
  dropNode(id: number): boolean {
    this.detach(id);
    return true;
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
  querySelectorAllInSubtree(): number[] {
    return [];
  }
  insertedResourceDescendants(): number[] {
    return [];
  }
  querySelectorAll(): number[] {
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
  fastpathMarkSpecial(): void {}
  setSelectLabel(): boolean {
    return false;
  }
  setInputText(): boolean {
    return false;
  }
  setInputSelection(): boolean {
    return false;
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

const fakeDom = new FakeDom();
let page: DocumentImpl;
let wrappers: Map<number, NodeBase>;

function nodeFor(id: number): NodeBase | null {
  if (id < 0) return null;
  if (id === 0) return page;
  const cached = wrappers.get(id);
  if (cached) return cached;
  const info = fakeDom.nodeIdentity(id);
  if (!info) return null;
  let node: NodeBase;
  if (info.nodeType === ELEMENT_NODE) {
    const elemNsValue = declaredElementNamespace(id, info);
    const Cls = resolveElementClass(info.localName, elemNsValue);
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

beforeEach(() => {
  resetRegistries();
  fakeDom.reset();
  holder.dom = fakeDom;
  wrappers = new Map();
  setNodeFor(nodeFor);
  setNodePeek((id) => wrappers.get(id) ?? null);
  setMakeHtmlCollection(makeHtmlCollection);
  setMakeNodeList(makeNodeList);
  setMakeDOMTokenList(makeDOMTokenList);
  page = new DocumentImpl();
  setDocumentImpl(page);
  const built = installWindow(page);
  setWindowObj(built.windowObj);
  setWindowProxy(built.window);
  const body = page.createElement("body");
  fakeDom.bodyId = body._id;
  fakeDom.appendChildNode(0, body._id);
});

// The hub wiring calls the select tree-mutation hook on the mutated parent; the tests do the
// same so option insertion and removal run the selectedness setting algorithm.
function sync(select: Element): void {
  if (select instanceof NodeBase) onSelectTreeMutation(select);
}

function asSelect(value: unknown): HTMLSelectElement {
  if (!(value instanceof HTMLSelectElement)) throw new Error("expected an HTMLSelectElement");
  return value;
}
function asOption(value: unknown): HTMLOptionElement {
  if (!(value instanceof HTMLOptionElement)) throw new Error("expected an HTMLOptionElement");
  return value;
}
function asOptGroup(value: unknown): HTMLOptGroupElement {
  if (!(value instanceof HTMLOptGroupElement)) throw new Error("expected an HTMLOptGroupElement");
  return value;
}
function asTextArea(value: unknown): HTMLTextAreaElement {
  if (!(value instanceof HTMLTextAreaElement)) throw new Error("expected an HTMLTextAreaElement");
  return value;
}
function asInput(value: unknown): HTMLInputElement {
  if (!(value instanceof HTMLInputElement)) throw new Error("expected an HTMLInputElement");
  return value;
}

function createSelect(): HTMLSelectElement {
  return asSelect(page.createElement("select"));
}
function createOption(): HTMLOptionElement {
  return asOption(page.createElement("option"));
}
function createOptGroup(): HTMLOptGroupElement {
  return asOptGroup(page.createElement("optgroup"));
}
function createTextArea(): HTMLTextAreaElement {
  return asTextArea(page.createElement("textarea"));
}
function createInput(type?: string): HTMLInputElement {
  const input = asInput(page.createElement("input"));
  if (type !== undefined) input.setAttribute("type", type);
  return input;
}

function makeOption(text: string, attributes: Record<string, string> = {}): HTMLOptionElement {
  const option = createOption();
  for (const [name, value] of Object.entries(attributes)) option.setAttribute(name, value);
  option.textContent = text;
  return option;
}

function appendOption(
  select: HTMLSelectElement,
  text: string,
  attributes: Record<string, string> = {},
): HTMLOptionElement {
  const option = makeOption(text, attributes);
  select.appendChild(option);
  return option;
}

function call(target: object, name: string, args: readonly unknown[] = []): unknown {
  const method: unknown = Reflect.get(target, name);
  if (typeof method !== "function") throw new Error(`expected ${name} to be a method`);
  return Reflect.apply(method, target, args);
}

function thrownName(fn: () => void): string {
  try {
    fn();
  } catch (error) {
    return error instanceof DOMException ? error.name : String(error);
  }
  throw new Error("expected the call to throw");
}

const NON_APPLICABLE_INPUT_TYPES = [
  "hidden",
  "email",
  "date",
  "month",
  "week",
  "time",
  "datetime-local",
  "number",
  "range",
  "color",
  "checkbox",
  "radio",
  "file",
  "submit",
  "image",
  "reset",
  "button",
] as const;

const APPLICABLE_INPUT_TYPES = [
  "text",
  "search",
  "tel",
  "url",
  "password",
  "aninvalidtype",
] as const;

describe("HTMLOptionElement text, value and label", () => {
  it("strips and collapses ASCII whitespace", () => {
    const option = createOption();
    option.textContent = " \t\n\f\r before \t\n\f\r after \t\n\f\r ";
    expect(option.text).toBe("before after");
  });

  it("preserves NBSP and vertical tab", () => {
    const option = createOption();
    option.textContent = "\u00a0text\u00a0";
    expect(option.text).toBe("\u00a0text\u00a0");
    option.textContent = "before\u000bafter";
    expect(option.text).toBe("before\u000bafter");
    option.textContent = "before\u2000\u2000after";
    expect(option.text).toBe("before\u2000\u2000after");
  });

  it("recurses into element descendants", () => {
    const option = createOption();
    const span = page.createElement("span");
    span.textContent = " Some ";
    option.appendChild(span);
    option.appendChild(page.createTextNode(" Text "));
    expect(option.text).toBe("Some Text");
  });

  it("skips HTML and SVG script subtrees but recurses into others", () => {
    const option = createOption();
    option.appendChild(page.createTextNode(" before "));
    const htmlScript = page.createElement("script");
    htmlScript.textContent = " script ";
    option.appendChild(htmlScript);
    const svgScript = page.createElementNS(SVG_NS, "script");
    svgScript.textContent = " svg ";
    option.appendChild(svgScript);
    const mathScript = page.createElementNS(MATHML_NS, "script");
    mathScript.textContent = " math ";
    option.appendChild(mathScript);
    const nullScript = page.createElementNS(null, "script");
    nullScript.textContent = " null ";
    option.appendChild(nullScript);
    option.appendChild(page.createTextNode(" after "));
    expect(option.text).toBe("before math null after");
  });

  it("ignores comment children", () => {
    const option = createOption();
    option.appendChild(page.createTextNode("te"));
    option.appendChild(page.createComment("comment"));
    option.appendChild(page.createTextNode("xt"));
    expect(option.text).toBe("text");
  });

  it("ignores namespaced value and label attributes", () => {
    const option = createOption();
    option.appendChild(page.createTextNode(" child "));
    option.setAttributeNS("http://www.example.com/", "value", "value");
    option.setAttributeNS("http://www.example.com/", "label", "label");
    expect(option.value).toBe("child");
    expect(option.label).toBe("child");
  });

  it("keeps empty value and label attributes instead of falling back to text", () => {
    const emptyValue = createOption();
    emptyValue.appendChild(page.createTextNode(" child "));
    emptyValue.setAttribute("value", "");
    expect(emptyValue.value).toBe("");

    const emptyLabel = createOption();
    emptyLabel.appendChild(page.createTextNode(" child "));
    emptyLabel.setAttribute("label", "");
    expect(emptyLabel.label).toBe("");
  });

  it("falls back to text when value and label are absent", () => {
    const option = makeOption(" child ");
    expect(option.value).toBe("child");
    expect(option.label).toBe("child");
  });
});

describe("HTMLSelectElement selectedOptions", () => {
  it("returns the same live collection", () => {
    const select = createSelect();
    const first = appendOption(select, "One");
    const second = appendOption(select, "Two");
    sync(select);
    const collection = select.selectedOptions;
    expect(select).toBeInstanceOf(HTMLElement);
    expect(select.selectedOptions).toBe(collection);
    expect(collection).toBeInstanceOf(HtmlCollectionCls);
    expect(Array.from(collection)).toEqual([first]);

    second.selected = true;
    expect(Array.from(collection)).toEqual([second]);
    expect(select.value).toBe("Two");
  });

  it("excludes options under option, hr, select and a nested optgroup", () => {
    const select = createSelect();
    const outer = appendOption(select, "1");
    const nestedInOption = makeOption("2", { selected: "" });
    outer.appendChild(nestedInOption);

    const hr = page.createElement("hr");
    select.appendChild(hr);
    hr.appendChild(makeOption("3", { selected: "" }));

    const innerSelect = createSelect();
    select.appendChild(innerSelect);
    innerSelect.appendChild(makeOption("4", { selected: "" }));

    const group = createOptGroup();
    select.appendChild(group);
    const nestedGroup = createOptGroup();
    group.appendChild(nestedGroup);
    nestedGroup.appendChild(makeOption("5", { selected: "" }));

    const wrapper = page.createElement("div");
    select.appendChild(wrapper);
    const wrapped = makeOption("6");
    wrapper.appendChild(wrapped);

    sync(select);
    expect(select.options.length).toBe(2);
    expect(select.options[0]).toBe(outer);
    expect(select.options[1]).toBe(wrapped);
    expect(Array.from(select.selectedOptions)).toEqual([outer]);
  });

  it("runs the insertion algorithm when the hook receives the inserted option", () => {
    const select = createSelect();
    const first = appendOption(select, "a");
    sync(select);

    const second = makeOption("b", { selected: "" });
    select.appendChild(second);
    onSelectTreeMutation(second);
    expect(second.selected).toBe(true);
    expect(first.selected).toBe(false);
  });

  it("stays live when the selected option is removed", () => {
    const select = createSelect();
    const first = appendOption(select, "a");
    const second = appendOption(select, "b");
    sync(select);
    select.selectedIndex = 1;
    const collection = select.selectedOptions;
    expect(Array.from(collection)).toEqual([second]);

    second.remove();
    sync(select);
    expect(Array.from(collection)).toEqual([first]);
  });
});

describe("HTMLSelectElement attribute changes reset selectedness", () => {
  it("selects the first enabled option when size drops to 1", () => {
    const select = createSelect();
    select.setAttribute("size", "2");
    const option = appendOption(select, "A");
    sync(select);
    expect(select.value).toBe("");

    select.size = 1;
    expect(option.selected).toBe(true);
    expect(select.value).toBe("A");
  });

  it("keeps the first selected option when multiple is removed", () => {
    const select = createSelect();
    select.setAttribute("multiple", "");
    const first = appendOption(select, "L", { selected: "" });
    const second = appendOption(select, "M", { selected: "" });
    sync(select);
    expect(select.selectedOptions.length).toBe(2);

    select.removeAttribute("multiple");
    expect(first.selected).toBe(true);
    expect(second.selected).toBe(false);
    expect(select.value).toBe("L");
  });

  it("selects an option when its disabled attribute is removed", () => {
    const select = createSelect();
    const first = appendOption(select, "C", { disabled: "" });
    appendOption(select, "D", { disabled: "" });
    sync(select);
    expect(select.value).toBe("");

    first.disabled = false;
    expect(first.selected).toBe(true);
    expect(select.value).toBe("C");
  });

  it("selects the option when its optgroup is enabled", () => {
    const select = createSelect();
    const group = createOptGroup();
    group.setAttribute("disabled", "");
    const option = makeOption("E");
    group.appendChild(option);
    select.appendChild(group);
    sync(select);
    expect(select.value).toBe("");

    group.disabled = false;
    expect(option.selected).toBe(true);
    expect(select.value).toBe("E");
  });

  it("deselects the other option when the selected attribute is added", () => {
    const select = createSelect();
    const first = appendOption(select, "F");
    const second = appendOption(select, "G");
    sync(select);
    expect(first.selected).toBe(true);

    second.setAttribute("selected", "");
    expect(second.selected).toBe(true);
    expect(first.selected).toBe(false);
    expect(select.value).toBe("G");
  });

  it("falls back to the first enabled option when the selected attribute is removed", () => {
    const select = createSelect();
    const first = appendOption(select, "H");
    const second = appendOption(select, "I", { selected: "" });
    sync(select);
    expect(second.selected).toBe(true);

    second.removeAttribute("selected");
    expect(second.selected).toBe(false);
    expect(first.selected).toBe(true);
    expect(select.value).toBe("H");
  });

  it("leaves a dirty option selected when its selected attribute is removed", () => {
    const select = createSelect();
    const first = appendOption(select, "J", { selected: "" });
    const second = appendOption(select, "K");
    sync(select);

    first.selected = true;
    first.removeAttribute("selected");
    expect(first.selected).toBe(true);
    expect(second.selected).toBe(false);
    expect(select.value).toBe("J");
  });

  it("keeps a selected option selected when it becomes disabled", () => {
    // The selectedness setting algorithm never deselects a selected option, even a disabled one.
    const select = createSelect();
    const first = appendOption(select, "A");
    appendOption(select, "B");
    sync(select);
    expect(first.selected).toBe(true);

    first.disabled = true;
    expect(first.selected).toBe(true);
    expect(select.value).toBe("A");
  });

  it("keeps a selected option selected when its optgroup becomes disabled", () => {
    const select = createSelect();
    const group = createOptGroup();
    const first = makeOption("A");
    group.appendChild(first);
    select.appendChild(group);
    sync(select);
    expect(first.selected).toBe(true);

    group.disabled = true;
    expect(first.selected).toBe(true);
    expect(select.value).toBe("A");
  });
});

describe("HTMLSelectElement placeholder and value missing", () => {
  it("treats the first empty option as the placeholder", () => {
    const select = createSelect();
    select.setAttribute("required", "");
    const placeholder = appendOption(select, "Pick", { value: "" });
    appendOption(select, "One", { value: "1" });
    sync(select);

    expect(placeholderLabelOptionOf(select)).toBe(placeholder);
    expect(isSelectValueMissing(select)).toBe(true);

    select.value = "1";
    expect(isSelectValueMissing(select)).toBe(false);

    select.value = "";
    expect(isSelectValueMissing(select)).toBe(true);
  });

  it("does not treat an option inside an optgroup as the placeholder", () => {
    const select = createSelect();
    select.setAttribute("required", "");
    const group = createOptGroup();
    group.appendChild(makeOption("A", { value: "" }));
    select.appendChild(group);
    sync(select);

    expect(placeholderLabelOptionOf(select)).toBeNull();
    expect(isSelectValueMissing(select)).toBe(false);
  });

  it("does not give a multiple select a placeholder", () => {
    const select = createSelect();
    select.setAttribute("required", "");
    select.setAttribute("multiple", "");
    appendOption(select, "A", { value: "", selected: "" });
    sync(select);

    expect(placeholderLabelOptionOf(select)).toBeNull();
    expect(isSelectValueMissing(select)).toBe(false);
  });

  it("treats an option inside a wrapper as the placeholder", () => {
    const select = createSelect();
    select.setAttribute("required", "");
    const wrapper = page.createElement("div");
    select.appendChild(wrapper);
    const placeholder = makeOption("placeholder", { value: "" });
    wrapper.appendChild(placeholder);
    wrapper.appendChild(makeOption("a", { value: "a" }));
    sync(select);

    expect(placeholderLabelOptionOf(select)).toBe(placeholder);
    expect(isSelectValueMissing(select)).toBe(true);
  });
});

describe("HTMLSelectElement.add", () => {
  it("inserts before an option inside an optgroup", () => {
    const select = createSelect();
    const group = createOptGroup();
    const existing = makeOption("1");
    group.appendChild(existing);
    select.appendChild(group);

    const added = makeOption("new");
    select.add(added, existing);
    expect(added.parentNode).toBe(group);
    expect(group.firstChild).toBe(added);
    expect(select.options.length).toBe(2);
  });

  it("rejects a non-option element with a TypeError", () => {
    const select = createSelect();
    const div = page.createElement("div");
    expect(() => call(select, "add", [div])).toThrow(TypeError);
  });

  it("appends when before is omitted", () => {
    const select = createSelect();
    const added = makeOption("a");
    select.add(added);
    expect(select.options[0]).toBe(added);
  });
});

describe("HTMLTextAreaElement value and defaultValue", () => {
  it("clears the value when assigned null", () => {
    const textarea = createTextArea();
    textarea.value = "content";
    Reflect.set(textarea, "value", null);
    expect(textarea.value).toBe("");
  });

  it("normalizes CRLF and CR to LF in the API value only", () => {
    const textarea = createTextArea();
    textarea.textContent = "foo\r\nbar\rbaz\nqux";
    expect(textarea.defaultValue).toBe("foo\r\nbar\rbaz\nqux");
    expect(textarea.value).toBe("foo\nbar\nbaz\nqux");
    expect(textarea.textLength).toBe("foo\nbar\nbaz\nqux".length);
  });

  it("updates a clean value from defaultValue without moving the cursor", () => {
    const textarea = createTextArea();
    expect(textarea.selectionStart).toBe(0);
    textarea.defaultValue = "123";
    expect(textarea.value).toBe("123");
    expect(textarea.selectionStart).toBe(0);
    expect(textarea.selectionEnd).toBe(0);
  });

  it("moves the cursor to the end when the value setter changes the text", () => {
    const textarea = createTextArea();
    textarea.value = "abcdef";
    expect(textarea.selectionStart).toBe(6);
    expect(textarea.selectionEnd).toBe(6);

    textarea.defaultValue = "123";
    expect(textarea.value).toBe("abcdef");
    expect(textarea.selectionStart).toBe(6);
    expect(textarea.selectionEnd).toBe(6);
  });

  it("reads defaultValue from child text content, not element descendants", () => {
    const textarea = createTextArea();
    textarea.appendChild(page.createTextNode("foo bar"));
    const span = page.createElement("span");
    span.textContent = "baz";
    textarea.appendChild(span);
    expect(textarea.textContent).toBe("foo barbaz");
    expect(textarea.defaultValue).toBe("foo bar");
    expect(textarea.value).toBe("foo bar");
  });

  it("clamps the selection when a clean value shrinks", () => {
    const textarea = createTextArea();
    textarea.textContent = "foobar";
    textarea.selectionStart = 3;
    textarea.selectionEnd = 5;
    textarea.firstChild?.remove();
    expect(textarea.selectionStart).toBe(0);
    expect(textarea.selectionEnd).toBe(0);
  });
});

describe("text field selection", () => {
  it.each(NON_APPLICABLE_INPUT_TYPES)("input[type=%s] has no selection API", (type) => {
    const input = createInput(type);
    expect(input.selectionStart).toBeNull();
    expect(input.selectionEnd).toBeNull();
    expect(input.selectionDirection).toBeNull();
    expect(thrownName(() => Reflect.set(input, "selectionStart", 0))).toBe("InvalidStateError");
    expect(thrownName(() => Reflect.set(input, "selectionEnd", 0))).toBe("InvalidStateError");
    expect(thrownName(() => Reflect.set(input, "selectionDirection", "none"))).toBe(
      "InvalidStateError",
    );
    expect(thrownName(() => call(input, "setSelectionRange", [0, 1]))).toBe("InvalidStateError");
    expect(thrownName(() => call(input, "setRangeText", ["foobar"]))).toBe("InvalidStateError");
  });

  it.each(APPLICABLE_INPUT_TYPES)("input[type=%s] supports selection", (type) => {
    const input = createInput(type);
    expect(input.selectionStart).toBe(0);
    expect(input.selectionEnd).toBe(0);
    expect(["forward", "none"]).toContain(input.selectionDirection);

    input.value = "foobar";
    input.setSelectionRange(1, 3);
    expect(input.selectionStart).toBe(1);
    expect(input.selectionEnd).toBe(3);

    input.setRangeText("X");
    expect(input.value).toBe("fXbar");
    expect(input.selectionStart).toBe(1);
    expect(input.selectionEnd).toBe(2);
  });

  it("setRangeText rejects two arguments and invalid selection modes", () => {
    const input = createInput("text");
    input.value = "foobar";
    expect(() => call(input, "setRangeText", ["x", 1])).toThrow(TypeError);
    expect(() => call(input, "setRangeText", [])).toThrow(TypeError);
    expect(() => call(input, "setRangeText", ["x", 0, 1, "bogus"])).toThrow(TypeError);
  });

  it("setRangeText rejects start greater than end", () => {
    const input = createInput("text");
    input.value = "foobar";
    expect(thrownName(() => call(input, "setRangeText", ["x", 2, 1]))).toBe("IndexSizeError");
  });

  it("setRangeText converts null with the DOMString rules", () => {
    const input = createInput("text");
    input.value = "abc";
    input.setSelectionRange(1, 1);
    call(input, "setRangeText", [null]);
    expect(input.value).toBe("anullbc");
  });

  it("setSelectionRange requires two arguments", () => {
    const input = createInput("text");
    input.value = "abc";
    expect(() => call(input, "setSelectionRange", [1])).toThrow(TypeError);
  });
});

describe("negative controls", () => {
  it("selecting an option does not dirty its siblings", () => {
    const select = createSelect();
    appendOption(select, "a");
    const second = appendOption(select, "b");
    const third = appendOption(select, "c");
    sync(select);

    second.selected = true;
    expect(second.selected).toBe(true);

    // A sibling left dirty would ignore this attribute change and keep 'b' selected.
    third.setAttribute("selected", "");
    expect(third.selected).toBe(true);
    expect(second.selected).toBe(false);
    expect(select.value).toBe("c");
  });

  it("keeps an explicit empty selection until the option list changes", () => {
    const select = createSelect();
    appendOption(select, "a");
    appendOption(select, "b");
    sync(select);

    select.selectedIndex = -1;
    expect(select.selectedIndex).toBe(-1);
    expect(select.value).toBe("");
    expect(select.selectedOptions.length).toBe(0);

    select.appendChild(makeOption("c"));
    sync(select);
    expect(select.selectedIndex).toBe(0);
    expect(select.value).toBe("a");
  });

  it("select() does not throw on a textarea or an email input", () => {
    const textarea = createTextArea();
    textarea.textContent = "abc";
    expect(() => textarea.select()).not.toThrow();
    expect(textarea.selectionStart).toBe(0);
    expect(textarea.selectionEnd).toBe(3);

    const email = createInput("email");
    email.value = "a@b.c";
    expect(() => email.select()).not.toThrow();
    expect(email.selectionStart).toBeNull();
  });
});

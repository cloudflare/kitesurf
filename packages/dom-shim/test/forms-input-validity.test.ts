// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Constraint validation, input value sanitization, and HTMLInputElement.showPicker behavior.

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
import { makeDOMTokenList, makeHtmlCollection, makeNodeList } from "../src/collections.js";
import { InternalElementCtorToken, resolveElementClass } from "../src/element/index.js";
import { declaredElementNamespace, isHtmlTag } from "../src/element/html-tag.js";
import type { HTMLInputElement } from "../src/element/forms/input.js";
import type { HTMLSelectElement } from "../src/element/forms/select.js";
import type { HTMLTextAreaElement } from "../src/element/forms/textarea.js";
import { getInternalState } from "../src/internal-state.js";
import { isStepMismatchExact, resolvedStep, sanitizeValue } from "../src/input-types.js";
import { bumpMutationSeq } from "../src/mutations/seq.js";
import {
  CommentNode,
  GenericNode,
  type NodeBase,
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
} from "../src/state.js";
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

// The wasm DOM surface these tests touch: identities, child links, attributes, and the ID lookup
// resolveFormOwner uses. Insertion steps are skipped, so trees are linked through appendChildNode.
// One instance serves every test: the shim binds its attribute functions once per module.
class FakeDom {
  nodes: FakeNode[] = [];
  constructor() {
    this.reset();
  }
  reset(): void {
    this.nodes = [this.node(DOCUMENT_NODE, "#document", "")];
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
      if (!node) continue;
      const at = node.attributes.indexOf("id");
      if (at >= 0 && node.attributes[at + 1] === id) return i;
    }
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
        isHtml ? undefined : ns,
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
  setInputText(): boolean {
    return false;
  }
  setCheckboxChecked(): boolean {
    return false;
  }
  setInputSelection(): boolean {
    return false;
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
  querySelector(): number {
    return -1;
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
    const Cls = resolveElementClass(info.localName, declaredElementNamespace(id, info));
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

// The user-activation hooks page-script installs on the shared internal state.
const activation = { active: false, consumed: 0 };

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
  activation.active = false;
  activation.consumed = 0;
  Reflect.set(getInternalState(), "hasTransientUserActivation", () => activation.active);
  Reflect.set(getInternalState(), "consumeTransientUserActivation", () => {
    activation.consumed += 1;
    const wasActive = activation.active;
    activation.active = false;
    return wasActive;
  });
});

function makeInput(): HTMLInputElement {
  const el = page.createElement("input");
  if (!isHtmlTag(el, "input")) throw new Error("expected an input element");
  return el;
}

function makeTypedInput(type: string): HTMLInputElement {
  const input = makeInput();
  input.setAttribute("type", type);
  return input;
}

function makeTextArea(): HTMLTextAreaElement {
  const el = page.createElement("textarea");
  if (!isHtmlTag(el, "textarea")) throw new Error("expected a textarea element");
  return el;
}

function makeSelect(): HTMLSelectElement {
  const el = page.createElement("select");
  if (!isHtmlTag(el, "select")) throw new Error("expected a select element");
  return el;
}

// Links two nodes without running insertion steps, then advances the child sequence the
// parentNode cache keys on.
function link(parent: HTMLElementLike, child: HTMLElementLike): void {
  fakeDom.appendChildNode(parent._id, child._id);
  bumpMutationSeq();
}

interface HTMLElementLike {
  readonly _id: number;
}

function appendOption(select: HTMLSelectElement, value: string, selected = false): void {
  const option = page.createElement("option");
  option.setAttribute("value", value);
  if (selected) option.setAttribute("selected", "");
  link(select, option);
}

function appendOptgroupOption(select: HTMLSelectElement, value: string): void {
  const group = page.createElement("optgroup");
  link(select, group);
  const option = page.createElement("option");
  option.setAttribute("value", value);
  link(group, option);
}

function disabledFieldsetWith(child: HTMLElementLike, insideFirstLegend: boolean) {
  const fieldset = page.createElement("fieldset");
  fieldset.setAttribute("disabled", "");
  if (insideFirstLegend) {
    const legend = page.createElement("legend");
    link(fieldset, legend);
    link(legend, child);
  } else {
    link(fieldset, child);
  }
  return fieldset;
}

describe("step alignment", () => {
  it("compares number steps as exact decimals", () => {
    expect(isStepMismatchExact("number", "17", null, null, "3e-15")).toBe(true);
    expect(isStepMismatchExact("number", "-12345678.9", null, null, "1e-12")).toBe(false);
    expect(isStepMismatchExact("number", "3.6", null, null, "0.003")).toBe(false);
  });

  it("reads step=any case-insensitively", () => {
    expect(isStepMismatchExact("number", "1.23", null, null, "ANY")).toBe(false);
    expect(isStepMismatchExact("number", "1.23", null, null, "Any")).toBe(false);
    expect(resolvedStep("number", "ANY")).toBeNull();
    expect(resolvedStep("date", "any")).toBeNull();
  });

  it("falls back to the default step when step is invalid or not positive", () => {
    expect(isStepMismatchExact("number", "1.5", null, null, "-1")).toBe(true);
    expect(isStepMismatchExact("number", "1", null, null, "0")).toBe(false);
    expect(isStepMismatchExact("number", "1.5", null, null, "nonsense")).toBe(true);
  });

  it("takes the step base from min, then the value attribute", () => {
    expect(isStepMismatchExact("number", "3", null, "1", "2")).toBe(false);
    expect(isStepMismatchExact("number", "2", null, "1", "2")).toBe(true);
    expect(isStepMismatchExact("number", "3", "1", "2", "2")).toBe(false);
  });

  it("aligns date steps against the scaled day count", () => {
    expect(isStepMismatchExact("date", "2014-01-03", "2014-01-01", null, "2")).toBe(false);
    expect(isStepMismatchExact("date", "2014-01-02", "2014-01-01", null, "2")).toBe(true);
    expect(isStepMismatchExact("time", "12:00:00", null, null, "any")).toBe(false);
    expect(isStepMismatchExact("time", "12:00:30", null, null, "60")).toBe(true);
  });

  it("stays bounded on hostile exponents", () => {
    expect(() => isStepMismatchExact("number", "1e100000", null, null, "1e-100000")).not.toThrow();
    expect(isStepMismatchExact("number", "1e100000", null, null, "1e-100000")).toBe(false);
  });
});

describe("value sanitization", () => {
  it("normalizes datetime-local values", () => {
    expect(sanitizeValue("datetime-local", "2014-01-01 11:11:11.111")).toBe(
      "2014-01-01T11:11:11.111",
    );
    expect(sanitizeValue("datetime-local", "2014-01-01 00:00:00.000")).toBe("2014-01-01T00:00");
    expect(sanitizeValue("datetime-local", "2014-01-01 11:11:11.100")).toBe(
      "2014-01-01T11:11:11.1",
    );
    expect(sanitizeValue("datetime-local", "not a date")).toBe("");
  });

  it("keeps a valid time string exactly as written", () => {
    expect(sanitizeValue("time", "12:00:00")).toBe("12:00:00");
    expect(sanitizeValue("time", "12:00")).toBe("12:00");
    expect(sanitizeValue("time", "nope")).toBe("");
  });

  it("strips newlines before splitting multiple emails", () => {
    expect(sanitizeValue("email", " a@b.com \r\n , \n c@d.com ", { multiple: true })).toBe(
      "a@b.com,c@d.com",
    );
    expect(sanitizeValue("email", " a@b.com \r\n")).toBe("a@b.com");
  });

  it("parses hex, named, and functional colors", () => {
    expect(sanitizeValue("color", "#fff")).toBe("#ffffff");
    expect(sanitizeValue("color", " #ABCDEF ")).toBe("#abcdef");
    expect(sanitizeValue("color", "crimson")).toBe("#dc143c");
    expect(sanitizeValue("color", "rgb(1,1,1)")).toBe("#010101");
    expect(sanitizeValue("color", "hsl(150deg 100 53.5)")).toBe("#12ff88");
    expect(sanitizeValue("color", "ActiveBorder")).toBe("#b4b4b4");
  });

  it("converts display-p3 colors to sRGB", () => {
    expect(sanitizeValue("color", "color(display-p3 .5 0 0)")).toBe("#8c0000");
    expect(sanitizeValue("color", "color(display-p3 1 0 0)")).toBe("#ff0000");
  });

  it("rejects values that are not a valid simple color", () => {
    expect(sanitizeValue("color", "transparent")).toBe("#000000");
    expect(sanitizeValue("color", "currentColor")).toBe("#000000");
    expect(sanitizeValue("color", "inherit")).toBe("#000000");
    expect(sanitizeValue("color", "#ffffff\u0000")).toBe("#000000");
    expect(sanitizeValue("color", "#ffffff80")).toBe("#000000");
    expect(sanitizeValue("color", "rgba(0, 0, 0, 0.5)")).toBe("#000000");
  });

  it("serializes alpha and display-p3 targets", () => {
    expect(sanitizeValue("color", "transparent", { alpha: true })).toBe("rgba(0, 0, 0, 0)");
    expect(sanitizeValue("color", "crimson", { alpha: true })).toBe("rgb(220, 20, 60)");
    expect(sanitizeValue("color", "color(display-p3 1 0 0)", { colorSpace: "display-p3" })).toBe(
      "color(display-p3 1 0 0)",
    );
    expect(sanitizeValue("color", "nope", { colorSpace: "display-p3" })).toBe(
      "color(display-p3 0 0 0)",
    );
  });
});

describe("valueMissing mutability", () => {
  const cases = ["text", "search", "url", "tel", "email", "password", "date", "number"];

  it.each(cases)("reports a required empty %s input as missing only when mutable", (type) => {
    const input = makeTypedInput(type);
    input.setAttribute("required", "");
    expect(input.validity.valueMissing).toBe(true);

    input.setAttribute("disabled", "");
    expect(input.validity.valueMissing).toBe(false);
    input.removeAttribute("disabled");

    input.setAttribute("readonly", "");
    expect(input.validity.valueMissing).toBe(false);
  });

  it("reports a required empty datetime-local input as missing only when mutable", () => {
    const input = makeTypedInput("datetime-local");
    input.setAttribute("required", "");
    expect(input.validity.valueMissing).toBe(true);
    input.setAttribute("readonly", "");
    expect(input.validity.valueMissing).toBe(false);
  });

  it("reports a required empty textarea as missing only when mutable", () => {
    const textarea = makeTextArea();
    textarea.setAttribute("required", "");
    expect(textarea.validity.valueMissing).toBe(true);

    textarea.setAttribute("disabled", "");
    expect(textarea.validity.valueMissing).toBe(false);
    textarea.removeAttribute("disabled");

    textarea.setAttribute("readonly", "");
    expect(textarea.validity.valueMissing).toBe(false);
  });

  it("never reports a named-less radio as missing", () => {
    const radio = makeTypedInput("radio");
    radio.setAttribute("name", "");
    radio.setAttribute("required", "");
    expect(radio.validity.valueMissing).toBe(false);
  });

  it("still reports a required radio in a named group as missing", () => {
    const radio = makeTypedInput("radio");
    radio.setAttribute("name", "choice");
    radio.setAttribute("required", "");
    expect(radio.validity.valueMissing).toBe(true);
  });
});

describe("range validity", () => {
  it("treats a reversed time range as wrapping midnight", () => {
    const input = makeTypedInput("time");
    input.setAttribute("min", "14:00:00");
    input.setAttribute("max", "12:00:00");
    input.value = "13:00:00";
    expect(input.validity.rangeUnderflow).toBe(true);
    expect(input.validity.rangeOverflow).toBe(true);

    for (const value of ["12:00:00", "14:00:00", "15:00:00", "11:00:00"]) {
      input.value = value;
      expect(input.validity.rangeUnderflow).toBe(false);
      expect(input.validity.rangeOverflow).toBe(false);
    }
  });

  it("keeps independent bounds for a non-time reversed range", () => {
    const input = makeTypedInput("number");
    input.setAttribute("min", "10");
    input.setAttribute("max", "5");

    input.value = "7";
    expect(input.validity.rangeUnderflow).toBe(true);
    expect(input.validity.rangeOverflow).toBe(true);

    input.value = "12";
    expect(input.validity.rangeUnderflow).toBe(false);
    expect(input.validity.rangeOverflow).toBe(true);
  });
});

describe("select valueMissing", () => {
  it("reports a required select with no options as missing", () => {
    const select = makeSelect();
    select.setAttribute("required", "");
    expect(select.validity.valueMissing).toBe(true);
  });

  it("reports a required select resting on the placeholder option as missing", () => {
    const select = makeSelect();
    select.setAttribute("required", "");
    appendOption(select, "");
    appendOption(select, "x");
    expect(select.validity.valueMissing).toBe(true);
  });

  it("does not treat an optgroup option as the placeholder", () => {
    const select = makeSelect();
    select.setAttribute("required", "");
    appendOptgroupOption(select, "");
    expect(select.validity.valueMissing).toBe(false);
  });

  it("does not treat a later empty option as the placeholder", () => {
    const select = makeSelect();
    select.setAttribute("required", "");
    appendOption(select, "x");
    appendOption(select, "", true);
    expect(select.validity.valueMissing).toBe(false);
  });

  it("reports a required select with a real first option as satisfied", () => {
    const select = makeSelect();
    select.setAttribute("required", "");
    appendOption(select, "x");
    expect(select.validity.valueMissing).toBe(false);
  });
});

describe("willValidate", () => {
  it("validates submit and image inputs", () => {
    expect(makeTypedInput("submit").willValidate).toBe(true);
    expect(makeTypedInput("image").willValidate).toBe(true);
  });

  it("bars hidden, reset, and button inputs", () => {
    expect(makeTypedInput("hidden").willValidate).toBe(false);
    expect(makeTypedInput("reset").willValidate).toBe(false);
    expect(makeTypedInput("button").willValidate).toBe(false);
  });

  it("bars disabled and readonly inputs", () => {
    const disabled = makeTypedInput("submit");
    disabled.setAttribute("disabled", "");
    expect(disabled.willValidate).toBe(false);

    const readonly = makeTypedInput("submit");
    readonly.setAttribute("readonly", "");
    expect(readonly.willValidate).toBe(false);

    const readonlyCheckbox = makeTypedInput("checkbox");
    readonlyCheckbox.setAttribute("readonly", "");
    expect(readonlyCheckbox.willValidate).toBe(false);
  });

  it("bars an input inside a datalist", () => {
    const datalist = page.createElement("datalist");
    const input = makeInput();
    link(datalist, input);
    expect(input.willValidate).toBe(false);
  });

  it("bars an input in a disabled fieldset outside its first legend", () => {
    const input = makeInput();
    disabledFieldsetWith(input, false);
    expect(input.willValidate).toBe(false);
  });

  it("validates an input inside the first legend of a disabled fieldset", () => {
    const input = makeInput();
    disabledFieldsetWith(input, true);
    expect(input.willValidate).toBe(true);
  });
});

describe("showPicker", () => {
  it("succeeds on every input type and consumes user activation", () => {
    for (const type of ["text", "button", "hidden", "date", "color", "file"]) {
      const input = makeTypedInput(type);
      activation.active = true;
      activation.consumed = 0;
      expect(() => input.showPicker()).not.toThrow();
      expect(activation.consumed).toBe(1);
      expect(activation.active).toBe(false);
      expect(page.activeElement).toBeNull();
    }
  });

  it("throws NotAllowedError without transient user activation", () => {
    const input = makeTypedInput("date");
    expect(() => input.showPicker()).toThrowError(
      expect.objectContaining({ name: "NotAllowedError" }),
    );
    expect(activation.consumed).toBe(0);
  });

  it("throws InvalidStateError for an immutable control without consuming activation", () => {
    const disabled = makeTypedInput("date");
    disabled.setAttribute("disabled", "");
    activation.active = true;
    expect(() => disabled.showPicker()).toThrowError(
      expect.objectContaining({ name: "InvalidStateError" }),
    );
    expect(activation.consumed).toBe(0);

    const readonly = makeTypedInput("date");
    readonly.setAttribute("readonly", "");
    expect(() => readonly.showPicker()).toThrowError(
      expect.objectContaining({ name: "InvalidStateError" }),
    );
    expect(activation.consumed).toBe(0);
    expect(activation.active).toBe(true);
  });

  it("ignores readonly where the readonly attribute does not apply", () => {
    for (const type of ["checkbox", "color", "file", "button"]) {
      const input = makeTypedInput(type);
      input.setAttribute("readonly", "");
      activation.active = true;
      expect(() => input.showPicker()).not.toThrow();
    }
  });
});

describe("defaultValue", () => {
  it("reflects the value content attribute instead of a stale cache", () => {
    const input = makeInput();
    input.setAttribute("value", "attr");
    expect(input.defaultValue).toBe("attr");

    input.value = "dirty";
    expect(input.value).toBe("dirty");
    expect(input.defaultValue).toBe("attr");

    input.defaultValue = "next";
    expect(input.defaultValue).toBe("next");
    expect(input.value).toBe("dirty");
  });

  it("preserves a dirty value and user bad input when defaultValue changes", () => {
    const input = makeTypedInput("number");
    input.value = "1";
    input.ksSetUserBadInput(true);
    expect(input.validity.badInput).toBe(true);

    input.defaultValue = "5";
    expect(input.value).toBe("1");
    expect(input.validity.badInput).toBe(true);
  });
});

describe("badInput", () => {
  it("reports user-entered unparsable number text", () => {
    const input = makeTypedInput("number");
    input.setAttribute("required", "");
    input.ksSetUserBadInput(true);
    expect(input.value).toBe("");
    expect(input.validity.badInput).toBe(true);
    expect(input.validity.valid).toBe(false);
    expect(input.validity.valueMissing).toBe(true);
  });

  it("clears bad input on a programmatic value write", () => {
    const input = makeTypedInput("number");
    input.ksSetUserBadInput(true);
    input.value = "1.e";
    expect(input.value).toBe("");
    expect(input.validity.badInput).toBe(false);
  });

  it("clears bad input when the type changes", () => {
    const input = makeTypedInput("number");
    input.ksSetUserBadInput(true);
    input.setAttribute("type", "text");
    expect(input.validity.badInput).toBe(false);
  });
});

describe("negative controls", () => {
  it("keeps checkbox, radio, file, and select missing while disabled", () => {
    const checkbox = makeTypedInput("checkbox");
    checkbox.setAttribute("required", "");
    checkbox.setAttribute("disabled", "");
    expect(checkbox.validity.valueMissing).toBe(true);
    expect(checkbox.willValidate).toBe(false);
    expect(checkbox.validationMessage).toBe("");

    const radio = makeTypedInput("radio");
    radio.setAttribute("name", "group");
    radio.setAttribute("required", "");
    radio.setAttribute("disabled", "");
    expect(radio.validity.valueMissing).toBe(true);
    expect(radio.willValidate).toBe(false);
    expect(radio.validationMessage).toBe("");

    const file = makeTypedInput("file");
    file.setAttribute("required", "");
    file.setAttribute("disabled", "");
    expect(file.validity.valueMissing).toBe(true);
    expect(file.willValidate).toBe(false);

    const select = makeSelect();
    select.setAttribute("required", "");
    select.setAttribute("disabled", "");
    appendOption(select, "");
    expect(select.validity.valueMissing).toBe(true);
    expect(select.willValidate).toBe(false);
    expect(select.validationMessage).toBe("");
  });

  it("leaves typeMismatch, patternMismatch, range, step, and customError alone", () => {
    const input = makeTypedInput("number");
    input.setAttribute("min", "5");
    input.setAttribute("step", "2");
    input.value = "4";
    expect(input.validity.rangeUnderflow).toBe(true);
    expect(input.validity.stepMismatch).toBe(true);

    input.setAttribute("disabled", "");
    expect(input.validity.rangeUnderflow).toBe(true);
    expect(input.validity.stepMismatch).toBe(true);
    input.removeAttribute("disabled");

    input.setAttribute("readonly", "");
    expect(input.validity.rangeUnderflow).toBe(true);
    expect(input.validity.stepMismatch).toBe(true);
    input.removeAttribute("readonly");

    input.setCustomValidity("bad");
    expect(input.validity.customError).toBe(true);
    input.setAttribute("disabled", "");
    expect(input.validity.customError).toBe(true);

    const email = makeTypedInput("email");
    email.value = "nope";
    expect(email.validity.typeMismatch).toBe(true);
    email.setAttribute("disabled", "");
    expect(email.validity.typeMismatch).toBe(true);

    const patterned = makeTypedInput("text");
    patterned.setAttribute("pattern", "[0-9]+");
    patterned.value = "abc";
    expect(patterned.validity.patternMismatch).toBe(true);
    patterned.setAttribute("readonly", "");
    expect(patterned.validity.patternMismatch).toBe(true);
  });
});

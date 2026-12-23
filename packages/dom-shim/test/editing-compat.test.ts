// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { describe, expect, it, vi } from "vitest";
import {
  createCompatEditingEngine,
  getDocumentDesignMode,
  getElementContentEditable,
  isElementContentEditable,
  setDocumentDesignMode,
  setElementContentEditable,
} from "../src/editing/compat.js";
import type { EditingEngine } from "../src/editing/implementation.js";

class FakeElement {
  readonly attributes = new Map<string, string>();
  parentElement: FakeElement | null = null;
  ownerDocument: object | null = null;
  root: object | null = null;

  get contentEditable(): string {
    const value = this.attributes.get("contenteditable");
    if (value === undefined) return "inherit";
    const mode = value.toLowerCase();
    return mode === "" || mode === "true"
      ? "true"
      : mode === "false" || mode === "plaintext-only"
        ? mode
        : "inherit";
  }

  getAttribute(name: string): string | null {
    return this.attributes.get(name) ?? null;
  }

  setAttribute(name: string, value: string): void {
    this.attributes.set(name, value);
  }

  removeAttribute(name: string): void {
    this.attributes.delete(name);
  }

  getRootNode(): unknown {
    if (this.root !== null) return this.root;
    let node: FakeElement = this;
    while (node.parentElement) node = node.parentElement;
    return node;
  }
}

class FakeTextControl {
  type = "text";
  selectionStart: number | null = null;
  selectionEnd: number | null = null;
  disabled = false;
  readOnly = false;
  isConnected = true;

  constructor(
    readonly tagName: "INPUT" | "TEXTAREA",
    public value: string,
  ) {}

  select(): void {
    this.selectionStart = 0;
    this.selectionEnd = this.value.length;
  }

  setSelectionRange(start: number, end: number): void {
    this.selectionStart = start;
    this.selectionEnd = end;
  }
}

function fakeEngine(overrides: Partial<EditingEngine> = {}): EditingEngine {
  return {
    execCommand: () => false,
    queryCommandEnabled: () => false,
    queryCommandIndeterm: () => false,
    queryCommandState: () => false,
    queryCommandSupported: () => false,
    queryCommandValue: () => "",
    ...overrides,
  };
}

function engineFor(control: FakeTextControl | null, overrides: Partial<EditingEngine> = {}) {
  const base = fakeEngine(overrides);
  return { engine: createCompatEditingEngine({ activeElement: control }, () => null, base), base };
}

function caret(control: FakeTextControl, start: number, end = start): FakeTextControl {
  control.selectionStart = start;
  control.selectionEnd = end;
  return control;
}

function thrownName(fn: () => void): string {
  try {
    fn();
  } catch (error) {
    return error instanceof DOMException ? error.name : String(error);
  }
  throw new Error("expected the call to throw");
}

describe("document designMode", () => {
  it("defaults to off, accepts on/off case-insensitively and ignores other values", () => {
    const doc = {};
    expect(getDocumentDesignMode(doc)).toBe("off");
    setDocumentDesignMode(doc, "ON");
    expect(getDocumentDesignMode(doc)).toBe("on");
    setDocumentDesignMode(doc, "bogus");
    setDocumentDesignMode(doc, 1);
    expect(getDocumentDesignMode(doc)).toBe("on");
    setDocumentDesignMode(doc, "Off");
    expect(getDocumentDesignMode(doc)).toBe("off");
  });
});

describe("contenteditable attribute", () => {
  it("maps attribute values and writes canonical values", () => {
    const el = new FakeElement();
    expect(getElementContentEditable(el)).toBe("inherit");
    for (const [raw, want] of [
      ["", "true"],
      ["TRUE", "true"],
      ["FALSE", "false"],
      ["PlainText-Only", "plaintext-only"],
      ["bogus", "inherit"],
    ] as const) {
      el.setAttribute("contenteditable", raw);
      expect(getElementContentEditable(el), raw).toBe(want);
    }
    setElementContentEditable(el, "plaintext-only");
    expect(el.getAttribute("contenteditable")).toBe("plaintext-only");
    setElementContentEditable(el, "");
    expect(el.getAttribute("contenteditable")).toBe("true");
    setElementContentEditable(el, "FALSE");
    expect(el.getAttribute("contenteditable")).toBe("false");
    setElementContentEditable(el, "inherit");
    expect(el.getAttribute("contenteditable")).toBeNull();
  });

  it("throws SyntaxError for an unrecognized value without writing", () => {
    const el = new FakeElement();
    el.setAttribute("contenteditable", "true");
    expect(thrownName(() => setElementContentEditable(el, "invalid"))).toBe("SyntaxError");
    expect(el.getAttribute("contenteditable")).toBe("true");
  });
});

describe("isElementContentEditable", () => {
  it("follows the nearest contenteditable state and designMode on a document root", () => {
    const doc = {};
    setDocumentDesignMode(doc, "on");
    const light = new FakeElement();
    light.ownerDocument = doc;
    light.root = doc;
    expect(isElementContentEditable(light)).toBe(true);
    const shadow = new FakeElement();
    shadow.ownerDocument = doc;
    shadow.root = { nodeType: 11 };
    expect(isElementContentEditable(shadow)).toBe(false);
    shadow.setAttribute("contenteditable", "true");
    expect(isElementContentEditable(shadow)).toBe(true);
    const parent = new FakeElement();
    parent.ownerDocument = doc;
    parent.root = doc;
    parent.setAttribute("contenteditable", "true");
    const child = new FakeElement();
    child.ownerDocument = doc;
    child.root = doc;
    child.parentElement = parent;
    child.setAttribute("contenteditable", "false");
    expect(isElementContentEditable(child)).toBe(false);
    child.removeAttribute("contenteditable");
    expect(isElementContentEditable(child)).toBe(true);
    const detached = new FakeElement();
    detached.ownerDocument = doc;
    detached.setAttribute("contenteditable", "true");
    expect(isElementContentEditable(detached)).toBe(true);
    detached.removeAttribute("contenteditable");
    expect(isElementContentEditable(detached)).toBe(false);
  });
});

describe("text-control routing", () => {
  it("edits a focused control's value and caret", () => {
    const cases: Array<
      [string, "INPUT" | "TEXTAREA", string, number, number, string, string, number]
    > = [
      ["insertText", "INPUT", "abc", 1, 1, "hi", "ahibc", 3],
      ["insertText", "TEXTAREA", "abcd", 1, 3, "X", "aXd", 2],
      ["delete", "INPUT", "abcd", 1, 3, "", "ad", 1],
      ["delete", "INPUT", "abcd", 2, 2, "", "acd", 1],
      ["forwardDelete", "INPUT", "abcd", 2, 2, "", "abd", 2],
      ["forwardDelete", "INPUT", "abcd", 4, 4, "", "abcd", 4],
      ["delete", "INPUT", "a\u{1f600}b", 3, 3, "", "ab", 1],
      ["forwardDelete", "INPUT", "a\u{1f600}b", 1, 1, "", "ab", 1],
    ];
    for (const [cmd, tag, value, start, end, arg, want, caretPos] of cases) {
      const control = caret(new FakeTextControl(tag, value), start, end);
      const { engine, base } = engineFor(control);
      const spy = vi.spyOn(base, "execCommand");
      expect(engine.execCommand(cmd, false, arg), cmd).toBe(true);
      expect(control.value, cmd).toBe(want);
      expect(control.selectionStart, cmd).toBe(caretPos);
      expect(spy).not.toHaveBeenCalled();
    }
  });

  it("selects all, inserts a newline only in a textarea, and refuses rich text on a control", () => {
    const select = caret(new FakeTextControl("TEXTAREA", "abc"), 1);
    expect(engineFor(select).engine.execCommand("selectAll", false, "")).toBe(true);
    expect([select.selectionStart, select.selectionEnd]).toEqual([0, 3]);
    const area = caret(new FakeTextControl("TEXTAREA", "ab"), 1);
    expect(engineFor(area).engine.execCommand("insertParagraph", false, "")).toBe(true);
    expect([area.value, area.selectionStart]).toEqual(["a\nb", 2]);
    const input = caret(new FakeTextControl("INPUT", "ab"), 1);
    const rich = engineFor(input);
    const spy = vi.spyOn(rich.base, "execCommand");
    expect(rich.engine.execCommand("insertParagraph", false, "")).toBe(false);
    expect(rich.engine.execCommand("bold", false, "")).toBe(false);
    expect(input.value).toBe("ab");
    expect(spy).not.toHaveBeenCalled();
  });

  it("delegates unrouted commands and non-text inputs keeping casing", () => {
    const input = caret(new FakeTextControl("INPUT", "abc"), 1);
    const { engine, base } = engineFor(input, { execCommand: () => true });
    const spy = vi.spyOn(base, "execCommand");
    expect(engine.execCommand("copy", false, "")).toBe(true);
    expect(spy).toHaveBeenCalledWith("copy", false, "");
    const checkbox = new FakeTextControl("INPUT", "");
    checkbox.type = "checkbox";
    const other = engineFor(checkbox, { execCommand: () => true });
    const otherSpy = vi.spyOn(other.base, "execCommand");
    expect(other.engine.execCommand("insertText", false, "x")).toBe(true);
    expect(otherSpy).toHaveBeenCalled();
  });

  it("routes queryCommandEnabled for controls, rich text and delegation", () => {
    const input = engineFor(new FakeTextControl("INPUT", "")).engine;
    for (const cmd of ["insertText", "delete", "forwardDelete", "selectAll"])
      expect(input.queryCommandEnabled(cmd), cmd).toBe(true);
    expect(input.queryCommandEnabled("insertParagraph")).toBe(false);
    expect(input.queryCommandEnabled("insertLineBreak")).toBe(false);
    const area = engineFor(new FakeTextControl("TEXTAREA", "")).engine;
    expect(area.queryCommandEnabled("insertParagraph")).toBe(true);
    expect(area.queryCommandEnabled("insertLineBreak")).toBe(true);
    const { engine, base } = engineFor(new FakeTextControl("INPUT", ""), {
      queryCommandEnabled: (cmd) => cmd === "copy",
    });
    const spy = vi.spyOn(base, "queryCommandEnabled");
    expect(engine.queryCommandEnabled("bold")).toBe(false);
    expect(engine.queryCommandEnabled("createLink")).toBe(false);
    expect(engine.queryCommandEnabled("copy")).toBe(true);
    expect(spy).toHaveBeenCalledWith("copy");
    expect(
      engineFor(null, { queryCommandEnabled: () => true }).engine.queryCommandEnabled("insertText"),
    ).toBe(true);
  });

  it("refuses rich text in a plaintext-only host and delegates plain text", () => {
    const plain = new FakeElement();
    plain.setAttribute("contenteditable", "plaintext-only");
    const make = (selection: unknown, overrides: Partial<EditingEngine> = {}) => {
      const base = fakeEngine({
        execCommand: () => true,
        queryCommandEnabled: () => true,
        ...overrides,
      });
      return {
        engine: createCompatEditingEngine({ activeElement: null }, () => selection, base),
        base,
      };
    };
    const host = make({ rangeCount: 0, anchorNode: plain });
    const spy = vi.spyOn(host.base, "execCommand");
    expect(host.engine.execCommand("bold", false, "")).toBe(false);
    expect(host.engine.queryCommandEnabled("italic")).toBe(false);
    expect(host.engine.execCommand("insertText", false, "abc")).toBe(true);
    expect(spy).toHaveBeenCalledWith("insertText", false, "abc");
    const text = { parentElement: plain };
    expect(
      make({
        rangeCount: 1,
        anchorNode: null,
        getRangeAt: () => ({ startContainer: text }),
      }).engine.execCommand("bold", false, ""),
    ).toBe(false);
    const normal = new FakeElement();
    normal.setAttribute("contenteditable", "true");
    const allowed = make({ rangeCount: 0, anchorNode: normal });
    const allowedSpy = vi.spyOn(allowed.base, "execCommand");
    expect(allowed.engine.execCommand("bold", false, "")).toBe(true);
    expect(allowedSpy).toHaveBeenCalledWith("bold", false, "");
  });
});

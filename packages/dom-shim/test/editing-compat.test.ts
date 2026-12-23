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
  type CompatTextControl,
  type EditingDocumentLike,
  type ElementAttrLike,
  type EditableNodeLike,
} from "../src/editing/compat.js";
import type { EditingEngine } from "../src/editing/implementation.js";

const SHADOW_ROOT = { nodeType: 11 };

// The attribute surface compat.ts reads; the getter mirrors the shim's
// contentEditable so isElementContentEditable sees the same state as the DOM.
class FakeElement implements ElementAttrLike, EditableNodeLike {
  readonly attributes = new Map<string, string>();
  parentElement: FakeElement | null = null;
  ownerDocument: object | null = null;
  root: object | null = null;

  get contentEditable(): string {
    const value = this.attributes.get("contenteditable");
    if (value === undefined) return "inherit";
    const mode = value.toLowerCase();
    if (mode === "" || mode === "true") return "true";
    if (mode === "false") return "false";
    if (mode === "plaintext-only") return "plaintext-only";
    return "inherit";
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

class FakeTextControl implements CompatTextControl {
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

function engineFor(
  control: CompatTextControl | null,
  overrides: Partial<EditingEngine> = {},
): { engine: EditingEngine; base: EditingEngine } {
  const doc: EditingDocumentLike = { activeElement: control };
  const base = fakeEngine(overrides);
  return { engine: createCompatEditingEngine(doc, () => null, base), base };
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
  it("defaults to off", () => {
    expect(getDocumentDesignMode({})).toBe("off");
  });

  it("accepts on and off case-insensitively", () => {
    const doc = {};
    setDocumentDesignMode(doc, "ON");
    expect(getDocumentDesignMode(doc)).toBe("on");
    setDocumentDesignMode(doc, "Off");
    expect(getDocumentDesignMode(doc)).toBe("off");
  });

  it("ignores unrecognized values", () => {
    const doc = {};
    setDocumentDesignMode(doc, "on");
    setDocumentDesignMode(doc, "bogus");
    expect(getDocumentDesignMode(doc)).toBe("on");
    setDocumentDesignMode(doc, 1);
    expect(getDocumentDesignMode(doc)).toBe("on");
  });
});

describe("contenteditable attribute", () => {
  it("reports inherit when the attribute is missing", () => {
    expect(getElementContentEditable(new FakeElement())).toBe("inherit");
  });

  it("maps the recognized values and falls back to inherit", () => {
    const el = new FakeElement();
    el.setAttribute("contenteditable", "");
    expect(getElementContentEditable(el)).toBe("true");
    el.setAttribute("contenteditable", "TRUE");
    expect(getElementContentEditable(el)).toBe("true");
    el.setAttribute("contenteditable", "FALSE");
    expect(getElementContentEditable(el)).toBe("false");
    el.setAttribute("contenteditable", "PlainText-Only");
    expect(getElementContentEditable(el)).toBe("plaintext-only");
    el.setAttribute("contenteditable", "bogus");
    expect(getElementContentEditable(el)).toBe("inherit");
  });

  it("writes the canonical attribute values", () => {
    const el = new FakeElement();
    setElementContentEditable(el, "plaintext-only");
    expect(el.getAttribute("contenteditable")).toBe("plaintext-only");
    setElementContentEditable(el, "");
    expect(el.getAttribute("contenteditable")).toBe("true");
    setElementContentEditable(el, "FALSE");
    expect(el.getAttribute("contenteditable")).toBe("false");
    setElementContentEditable(el, "inherit");
    expect(el.getAttribute("contenteditable")).toBeNull();
  });

  it("throws SyntaxError for an unrecognized value", () => {
    const el = new FakeElement();
    el.setAttribute("contenteditable", "true");
    expect(thrownName(() => setElementContentEditable(el, "invalid"))).toBe("SyntaxError");
    expect(el.getAttribute("contenteditable")).toBe("true");
  });
});

describe("isElementContentEditable", () => {
  it("is true for a light-DOM element while designMode is on", () => {
    const doc = {};
    const el = new FakeElement();
    el.ownerDocument = doc;
    el.root = doc;
    setDocumentDesignMode(doc, "on");
    expect(isElementContentEditable(el)).toBe(true);
  });

  it("is false in a shadow tree without its own contenteditable", () => {
    const doc = {};
    const el = new FakeElement();
    el.ownerDocument = doc;
    el.root = SHADOW_ROOT;
    setDocumentDesignMode(doc, "on");
    expect(isElementContentEditable(el)).toBe(false);
  });

  it("is true inside a shadow tree that sets contenteditable itself", () => {
    const doc = {};
    const el = new FakeElement();
    el.ownerDocument = doc;
    el.root = SHADOW_ROOT;
    el.setAttribute("contenteditable", "true");
    setDocumentDesignMode(doc, "on");
    expect(isElementContentEditable(el)).toBe(true);
  });

  it("lets contenteditable=false override an editable ancestor", () => {
    const doc = {};
    const parent = new FakeElement();
    parent.ownerDocument = doc;
    parent.root = doc;
    parent.setAttribute("contenteditable", "true");
    const child = new FakeElement();
    child.ownerDocument = doc;
    child.root = doc;
    child.parentElement = parent;
    child.setAttribute("contenteditable", "false");
    setDocumentDesignMode(doc, "on");
    expect(isElementContentEditable(child)).toBe(false);
    child.removeAttribute("contenteditable");
    expect(isElementContentEditable(child)).toBe(true);
  });

  it("is false for a detached editable element", () => {
    const doc = {};
    const el = new FakeElement();
    el.ownerDocument = doc;
    el.setAttribute("contenteditable", "true");
    setDocumentDesignMode(doc, "on");
    expect(isElementContentEditable(el)).toBe(true);
    el.removeAttribute("contenteditable");
    expect(isElementContentEditable(el)).toBe(false);
  });
});

describe("text-control execCommand routing", () => {
  it("inserts text into a focused input and moves the caret", () => {
    const control = caret(new FakeTextControl("INPUT", "abc"), 1);
    const { engine, base } = engineFor(control);
    const baseExec = vi.spyOn(base, "execCommand");
    expect(engine.execCommand("insertText", false, "hi")).toBe(true);
    expect(control.value).toBe("ahibc");
    expect(control.selectionStart).toBe(3);
    expect(control.selectionEnd).toBe(3);
    expect(baseExec).not.toHaveBeenCalled();
  });

  it("replaces the selected text in a focused textarea", () => {
    const control = caret(new FakeTextControl("TEXTAREA", "abcd"), 1, 3);
    const { engine } = engineFor(control);
    expect(engine.execCommand("insertText", false, "X")).toBe(true);
    expect(control.value).toBe("aXd");
    expect(control.selectionStart).toBe(2);
  });

  it("deletes backward over a selection and over a character", () => {
    const selected = caret(new FakeTextControl("INPUT", "abcd"), 1, 3);
    expect(engineFor(selected).engine.execCommand("delete", false, "")).toBe(true);
    expect(selected.value).toBe("ad");
    expect(selected.selectionStart).toBe(1);

    const collapsed = caret(new FakeTextControl("INPUT", "abcd"), 2);
    expect(engineFor(collapsed).engine.execCommand("delete", false, "")).toBe(true);
    expect(collapsed.value).toBe("acd");
    expect(collapsed.selectionStart).toBe(1);
  });

  it("deletes forward over a character and stops at the end", () => {
    const control = caret(new FakeTextControl("INPUT", "abcd"), 2);
    expect(engineFor(control).engine.execCommand("forwardDelete", false, "")).toBe(true);
    expect(control.value).toBe("abd");
    expect(control.selectionStart).toBe(2);

    const atEnd = caret(new FakeTextControl("INPUT", "abcd"), 4);
    expect(engineFor(atEnd).engine.execCommand("forwardDelete", false, "")).toBe(true);
    expect(atEnd.value).toBe("abcd");
  });

  it("never splits a surrogate pair", () => {
    const backward = caret(new FakeTextControl("INPUT", "a\u{1f600}b"), 3);
    expect(engineFor(backward).engine.execCommand("delete", false, "")).toBe(true);
    expect(backward.value).toBe("ab");
    expect(backward.selectionStart).toBe(1);

    const forward = caret(new FakeTextControl("INPUT", "a\u{1f600}b"), 1);
    expect(engineFor(forward).engine.execCommand("forwardDelete", false, "")).toBe(true);
    expect(forward.value).toBe("ab");
    expect(forward.selectionStart).toBe(1);
  });

  it("selects all text in the control", () => {
    const control = caret(new FakeTextControl("TEXTAREA", "abc"), 1);
    expect(engineFor(control).engine.execCommand("selectAll", false, "")).toBe(true);
    expect(control.selectionStart).toBe(0);
    expect(control.selectionEnd).toBe(3);
  });

  it("inserts a newline for a paragraph command in a textarea only", () => {
    const textarea = caret(new FakeTextControl("TEXTAREA", "ab"), 1);
    expect(engineFor(textarea).engine.execCommand("insertParagraph", false, "")).toBe(true);
    expect(textarea.value).toBe("a\nb");
    expect(textarea.selectionStart).toBe(2);

    const input = caret(new FakeTextControl("INPUT", "ab"), 1);
    const { engine, base } = engineFor(input);
    const baseExec = vi.spyOn(base, "execCommand");
    expect(engine.execCommand("insertParagraph", false, "")).toBe(false);
    expect(input.value).toBe("ab");
    expect(baseExec).not.toHaveBeenCalled();
  });

  it("refuses rich-text commands while a text control is focused", () => {
    const input = caret(new FakeTextControl("INPUT", "abc"), 1);
    const { engine, base } = engineFor(input);
    const baseExec = vi.spyOn(base, "execCommand");
    expect(engine.execCommand("bold", false, "")).toBe(false);
    expect(input.value).toBe("abc");
    expect(baseExec).not.toHaveBeenCalled();
  });

  it("delegates commands it does not route, keeping the caller's casing", () => {
    const input = caret(new FakeTextControl("INPUT", "abc"), 1);
    const { engine, base } = engineFor(input, { execCommand: () => true });
    const baseExec = vi.spyOn(base, "execCommand");
    expect(engine.execCommand("copy", false, "")).toBe(true);
    expect(baseExec).toHaveBeenCalledWith("copy", false, "");
  });

  it("ignores a non-text input and delegates", () => {
    const checkbox = new FakeTextControl("INPUT", "");
    checkbox.type = "checkbox";
    const { engine, base } = engineFor(checkbox, { execCommand: () => true });
    const baseExec = vi.spyOn(base, "execCommand");
    expect(engine.execCommand("insertText", false, "x")).toBe(true);
    expect(checkbox.value).toBe("");
    expect(baseExec).toHaveBeenCalledOnce();
  });
});

describe("text-control queryCommandEnabled", () => {
  it("enables plain-text commands on a text control", () => {
    const { engine } = engineFor(new FakeTextControl("INPUT", ""));
    expect(engine.queryCommandEnabled("insertText")).toBe(true);
    expect(engine.queryCommandEnabled("delete")).toBe(true);
    expect(engine.queryCommandEnabled("forwardDelete")).toBe(true);
    expect(engine.queryCommandEnabled("selectAll")).toBe(true);
  });

  it("enables paragraph commands on a textarea only", () => {
    const input = engineFor(new FakeTextControl("INPUT", "")).engine;
    expect(input.queryCommandEnabled("insertParagraph")).toBe(false);
    expect(input.queryCommandEnabled("insertLineBreak")).toBe(false);

    const textarea = engineFor(new FakeTextControl("TEXTAREA", "")).engine;
    expect(textarea.queryCommandEnabled("insertParagraph")).toBe(true);
    expect(textarea.queryCommandEnabled("insertLineBreak")).toBe(true);
  });

  it("disables rich-text commands and delegates the rest", () => {
    const { engine, base } = engineFor(new FakeTextControl("INPUT", ""), {
      queryCommandEnabled: (command) => command === "copy",
    });
    const baseQuery = vi.spyOn(base, "queryCommandEnabled");
    expect(engine.queryCommandEnabled("bold")).toBe(false);
    expect(engine.queryCommandEnabled("createLink")).toBe(false);
    expect(engine.queryCommandEnabled("copy")).toBe(true);
    expect(baseQuery).toHaveBeenCalledWith("copy");
  });

  it("delegates everything when no text control is focused", () => {
    const { engine } = engineFor(null, { queryCommandEnabled: () => true });
    expect(engine.queryCommandEnabled("insertText")).toBe(true);
  });
});

describe("plaintext-only editing host", () => {
  function plaintextHost(mode: string): FakeElement {
    const host = new FakeElement();
    host.setAttribute("contenteditable", mode);
    return host;
  }

  it("refuses rich-text formatting from the selection's host", () => {
    const host = plaintextHost("plaintext-only");
    const base = fakeEngine({ execCommand: () => true });
    const baseExec = vi.spyOn(base, "execCommand");
    const engine = createCompatEditingEngine(
      { activeElement: null },
      () => ({ rangeCount: 0, anchorNode: host }),
      base,
    );
    expect(engine.execCommand("bold", false, "")).toBe(false);
    expect(engine.queryCommandEnabled("italic")).toBe(false);
    expect(baseExec).not.toHaveBeenCalled();
  });

  it("still delegates plain-text commands to the engine", () => {
    const host = plaintextHost("plaintext-only");
    const base = fakeEngine({ execCommand: () => true, queryCommandEnabled: () => true });
    const baseExec = vi.spyOn(base, "execCommand");
    const engine = createCompatEditingEngine(
      { activeElement: null },
      () => ({ rangeCount: 0, anchorNode: host }),
      base,
    );
    expect(engine.execCommand("insertText", false, "abc")).toBe(true);
    expect(baseExec).toHaveBeenCalledWith("insertText", false, "abc");
  });

  it("uses the range's start container when the anchor is unset", () => {
    const host = plaintextHost("plaintext-only");
    const text = { parentElement: host };
    const base = fakeEngine({ execCommand: () => true });
    const engine = createCompatEditingEngine(
      { activeElement: null },
      () => ({
        rangeCount: 1,
        anchorNode: null,
        getRangeAt: () => ({ startContainer: text }),
      }),
      base,
    );
    expect(engine.execCommand("bold", false, "")).toBe(false);
  });

  it("allows formatting in a normal editing host", () => {
    const host = plaintextHost("true");
    const base = fakeEngine({ execCommand: () => true });
    const baseExec = vi.spyOn(base, "execCommand");
    const engine = createCompatEditingEngine(
      { activeElement: null },
      () => ({ rangeCount: 0, anchorNode: host }),
      base,
    );
    expect(engine.execCommand("bold", false, "")).toBe(true);
    expect(baseExec).toHaveBeenCalledWith("bold", false, "");
  });
});

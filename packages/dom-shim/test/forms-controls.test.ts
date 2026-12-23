// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Form controls: option/select/textarea state, constraint validation, input types and form
// submission, all sharing one fake DOM instance.

// form-data first: it starts the element/index cycle, so the classes it extends are already
// evaluated when it runs. Starting from element/index instead reaches web-events.ts through
// dialog.ts before html-element.ts has defined HTMLElement.
import { FormData } from "../src/form-data.js";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { HtmlCollectionCls } from "../src/collections.js";
import { MATHML_NS, SVG_NS } from "../src/constants.js";
import type { DocumentImpl } from "../src/document.js";
import { activateLabel } from "../src/element/element.js";
import {
  HTML_ELEMENT_INTERFACES,
  HTMLElement,
  HTMLInputElement,
  HTMLOptGroupElement,
  HTMLOptionElement,
  HTMLSelectElement,
  HTMLTextAreaElement,
  type Element,
} from "../src/element/index.js";
import {
  isSelectValueMissing,
  onSelectTreeMutation,
  placeholderLabelOptionOf,
} from "../src/element/forms/select-options.js";
import {
  collectFormEntries,
  encodeFormBody,
  normalizeLineBreaksCrlf,
  setFormDataEventConstructor,
  toUsvString,
} from "../src/element/forms/submission.js";
import { KsFormDataEvent } from "../src/form-data.js";
import type * as Idl from "../src/idl/types.generated.js";
import { getInternalState } from "../src/internal-state.js";
import {
  isStepMismatch,
  resolvedStep,
  sanitizeValue,
  type SanitizeOpts,
} from "../src/input-types.js";
import { bumpMutationSeq } from "../src/mutations/seq.js";
import { FakeDom, resetTestDom } from "./media-dom-harness.js";

const holder = vi.hoisted(() => ({ dom: null as FakeDom | null }));

vi.mock("../src/state.js", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../src/state.js")>();
  return {
    ...actual,
    get dom() {
      return holder.dom;
    },
    // The collection classes are assigned after this snapshot is taken.
    get AttrCls() {
      return actual.AttrCls;
    },
    get HTMLFormControlsCollectionCls() {
      return actual.HTMLFormControlsCollectionCls;
    },
    get HTMLOptionsCollectionCls() {
      return actual.HTMLOptionsCollectionCls;
    },
    get OPTIONS_OWNER_SYM() {
      return actual.OPTIONS_OWNER_SYM;
    },
    get filterByQualifiedName() {
      return actual.filterByQualifiedName;
    },
    get makeStyleSheetStub() {
      return actual.makeStyleSheetStub;
    },
  };
});

const fakeDom = new FakeDom();
let page: DocumentImpl;
let body: HTMLElement;

// The user-activation hooks page-script installs on the shared internal state.
const activation = { active: false, consumed: 0 };

beforeEach(() => {
  const dom = resetTestDom(fakeDom, { holder, scopedQueries: true });
  page = dom.page;
  body = dom.makeElement("body");
  fakeDom.bodyId = body._id;
  fakeDom.appendChildNode(0, body._id);
  setFormDataEventConstructor(KsFormDataEvent);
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

function makeElement(tag: string): HTMLElement {
  const element = page.createElement(tag);
  if (!(element instanceof HTMLElement)) throw new Error(`expected ${tag} to be an HTMLElement`);
  return element;
}

function child(parent: Element, tag: string, attributes: Record<string, string> = {}): HTMLElement {
  const element = makeElement(tag);
  for (const [name, value] of Object.entries(attributes)) element.setAttribute(name, value);
  parent.appendChild(element);
  return element;
}

type FormTarget = InstanceType<typeof HTML_ELEMENT_INTERFACES.HTMLFormElement>;

function makeForm(): FormTarget {
  const form = makeElement("form");
  body.appendChild(form);
  if (!(form instanceof HTML_ELEMENT_INTERFACES.HTMLFormElement)) {
    throw new Error("expected a form");
  }
  return form;
}

function makeSelect(): HTMLSelectElement {
  const select = page.createElement("select");
  if (!(select instanceof HTMLSelectElement)) throw new Error("expected a select");
  return select;
}

function makeOptGroup(): HTMLOptGroupElement {
  const group = page.createElement("optgroup");
  if (!(group instanceof HTMLOptGroupElement)) throw new Error("expected an optgroup");
  return group;
}

function makeOption(text: string, attributes: Record<string, string> = {}): HTMLOptionElement {
  const option = page.createElement("option");
  if (!(option instanceof HTMLOptionElement)) throw new Error("expected an option");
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

function makeTextArea(): HTMLTextAreaElement {
  const el = page.createElement("textarea");
  if (!(el instanceof HTMLTextAreaElement)) throw new Error("expected a textarea");
  return el;
}

function makeInput(type?: string): HTMLInputElement {
  const input = page.createElement("input");
  if (!(input instanceof HTMLInputElement)) throw new Error("expected an input");
  if (type !== undefined) input.setAttribute("type", type);
  return input;
}

// The hub wiring calls the select tree-mutation hook on the mutated parent; the tests do the
// same so option insertion and removal run the selectedness setting algorithm.
function sync(select: HTMLSelectElement): void {
  onSelectTreeMutation(select);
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

// Links two nodes without running insertion steps, then advances the child sequence the
// parentNode cache keys on.
function link(parent: { _id: number }, childNode: { _id: number }): void {
  fakeDom.appendChildNode(parent._id, childNode._id);
  bumpMutationSeq();
}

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

describe("HTMLOptionElement text, value and label", () => {
  it("collapses ASCII whitespace but keeps NBSP and other spaces", () => {
    const option = makeOption(" \t\n\f\r before \t\n\f\r after \t\n\f\r ");
    expect(option.text).toBe("before after");
    for (const kept of ["\u00a0text\u00a0", "before\u000bafter", "before\u2000\u2000after"]) {
      option.textContent = kept;
      expect(option.text).toBe(kept);
    }
  });

  it("walks element descendants, skipping HTML and SVG script subtrees and comments", () => {
    const option = makeOption("");
    option.appendChild(page.createTextNode(" before "));
    const scripts: Array<[string | null | undefined, string]> = [
      [undefined, " script "],
      [SVG_NS, " svg "],
      [MATHML_NS, " math "],
      [null, " null "],
    ];
    for (const [ns, text] of scripts) {
      const script =
        ns === undefined ? page.createElement("script") : page.createElementNS(ns, "script");
      script.textContent = text;
      option.appendChild(script);
    }
    option.appendChild(page.createTextNode(" after "));
    expect(option.text).toBe("before math null after");

    const nested = makeOption("");
    const span = page.createElement("span");
    span.textContent = " Some ";
    nested.appendChild(span);
    nested.appendChild(page.createComment("comment"));
    nested.appendChild(page.createTextNode(" Text "));
    expect(nested.text).toBe("Some Text");
  });

  it("reads value and label from unnamespaced attributes only, keeping empty ones", () => {
    const option = makeOption(" child ");
    expect(option.value).toBe("child");
    expect(option.label).toBe("child");

    option.setAttributeNS("http://www.example.com/", "value", "value");
    option.setAttributeNS("http://www.example.com/", "label", "label");
    expect(option.value).toBe("child");
    expect(option.label).toBe("child");

    // The IDL setters reflect into the null-namespace attribute, so the namespaced ones stay
    // separate and the empty values are kept.
    option.value = "";
    option.label = "";
    expect(option.value).toBe("");
    expect(option.label).toBe("");
    expect(option.getAttributeNS("http://www.example.com/", "value")).toBe("value");
    expect(option.attributes).toHaveLength(4);
  });

  it("setAttribute changes the first attribute with that qualified name, namespaced or not", () => {
    const div = makeElement("div");
    div.setAttributeNS("urn:x", "foo", "1");
    div.setAttribute("foo", "2");
    expect(div.attributes).toHaveLength(1);
    expect(div.getAttributeNS("urn:x", "foo")).toBe("2");
    expect(div.getAttributeNS(null, "foo")).toBeNull();
    // setAttributeNS(null, ...) adds the null-namespace attribute beside the namespaced one.
    div.setAttributeNS(null, "foo", "3");
    expect(div.attributes).toHaveLength(2);
    expect(div.getAttributeNS("urn:x", "foo")).toBe("2");
    expect(div.getAttributeNS(null, "foo")).toBe("3");
  });
});

describe("HTMLSelectElement selectedOptions", () => {
  it("returns the same live collection", () => {
    const select = makeSelect();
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

    second.remove();
    sync(select);
    expect(Array.from(collection)).toEqual([first]);
  });

  it("excludes options under option, hr, select and a nested optgroup", () => {
    const select = makeSelect();
    const outer = appendOption(select, "1");
    outer.appendChild(makeOption("2", { selected: "" }));

    const hr = page.createElement("hr");
    select.appendChild(hr);
    hr.appendChild(makeOption("3", { selected: "" }));

    const innerSelect = makeSelect();
    select.appendChild(innerSelect);
    innerSelect.appendChild(makeOption("4", { selected: "" }));

    const group = makeOptGroup();
    select.appendChild(group);
    const nestedGroup = makeOptGroup();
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
    const select = makeSelect();
    const first = appendOption(select, "a");
    sync(select);

    const second = makeOption("b", { selected: "" });
    select.appendChild(second);
    onSelectTreeMutation(second);
    expect(second.selected).toBe(true);
    expect(first.selected).toBe(false);
  });
});

type SelectednessCase = [string, string, (select: HTMLSelectElement) => void];

const SELECTEDNESS_CASES: SelectednessCase[] = [
  [
    "size drops to 1",
    "A",
    (s) => {
      s.setAttribute("size", "2");
      appendOption(s, "A");
      sync(s);
      expect(s.value).toBe("");
      s.size = 1;
    },
  ],
  [
    "multiple is removed",
    "L",
    (s) => {
      s.setAttribute("multiple", "");
      appendOption(s, "L", { selected: "" });
      appendOption(s, "M", { selected: "" });
      sync(s);
      expect(s.selectedOptions.length).toBe(2);
      s.removeAttribute("multiple");
      expect(s.options[1].selected).toBe(false);
    },
  ],
  [
    "an option's disabled attribute is removed",
    "C",
    (s) => {
      appendOption(s, "C", { disabled: "" });
      appendOption(s, "D", { disabled: "" });
      sync(s);
      expect(s.value).toBe("");
      s.options[0].disabled = false;
    },
  ],
  [
    "an optgroup is enabled",
    "E",
    (s) => {
      const group = makeOptGroup();
      group.setAttribute("disabled", "");
      group.appendChild(makeOption("E"));
      s.appendChild(group);
      sync(s);
      expect(s.value).toBe("");
      group.disabled = false;
    },
  ],
  [
    "the selected attribute is added",
    "G",
    (s) => {
      appendOption(s, "F");
      appendOption(s, "G");
      sync(s);
      s.options[1].setAttribute("selected", "");
      expect(s.options[0].selected).toBe(false);
    },
  ],
  [
    "the selected attribute is removed",
    "H",
    (s) => {
      appendOption(s, "H");
      appendOption(s, "I", { selected: "" });
      sync(s);
      s.options[1].removeAttribute("selected");
      expect(s.options[1].selected).toBe(false);
    },
  ],
  [
    "a dirty option's selected attribute is removed",
    "J",
    (s) => {
      appendOption(s, "J", { selected: "" });
      appendOption(s, "K");
      sync(s);
      s.options[0].selected = true;
      s.options[0].removeAttribute("selected");
      expect(s.options[1].selected).toBe(false);
    },
  ],
  [
    "a selected option or its optgroup becomes disabled",
    "A",
    (s) => {
      const group = makeOptGroup();
      group.appendChild(makeOption("A"));
      s.appendChild(group);
      sync(s);
      expect(s.options[0].selected).toBe(true);
      group.disabled = true;
      expect(s.value).toBe("A");
      s.options[0].disabled = true;
    },
  ],
];

describe("HTMLSelectElement attribute changes reset selectedness", () => {
  it.each(SELECTEDNESS_CASES)("%s", (_name, expectedValue, run) => {
    const select = makeSelect();
    run(select);
    expect(select.value).toBe(expectedValue);
  });
});

describe("HTMLSelectElement placeholder and value missing", () => {
  it("treats the first empty option as the placeholder", () => {
    const select = makeSelect();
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

  it("gives no placeholder to an optgroup option, a wrapped option or a multiple select", () => {
    const grouped = makeSelect();
    grouped.setAttribute("required", "");
    const group = makeOptGroup();
    group.appendChild(makeOption("A", { value: "" }));
    grouped.appendChild(group);
    sync(grouped);
    expect(placeholderLabelOptionOf(grouped)).toBeNull();
    expect(isSelectValueMissing(grouped)).toBe(false);

    const wrapped = makeSelect();
    wrapped.setAttribute("required", "");
    const wrapper = page.createElement("div");
    wrapped.appendChild(wrapper);
    wrapper.appendChild(makeOption("placeholder", { value: "" }));
    wrapper.appendChild(makeOption("a", { value: "a" }));
    sync(wrapped);
    expect(placeholderLabelOptionOf(wrapped)).toBeNull();
    expect(isSelectValueMissing(wrapped)).toBe(false);

    const multiple = makeSelect();
    multiple.setAttribute("required", "");
    multiple.setAttribute("multiple", "");
    appendOption(multiple, "A", { value: "", selected: "" });
    sync(multiple);
    expect(placeholderLabelOptionOf(multiple)).toBeNull();
    expect(isSelectValueMissing(multiple)).toBe(false);
  });
});

describe("HTMLSelectElement.add", () => {
  it("inserts before a descendant, appends without a reference, and rejects other nodes", () => {
    const select = makeSelect();
    const group = makeOptGroup();
    const existing = makeOption("1");
    group.appendChild(existing);
    select.appendChild(group);

    const added = makeOption("new");
    select.add(added, existing);
    expect(added.parentNode).toBe(group);
    expect(group.firstChild).toBe(added);
    expect(select.options.length).toBe(2);

    const appended = makeOption("a");
    select.add(appended);
    expect(select.options[2]).toBe(appended);
    expect(() => call(select, "add", [page.createElement("div")])).toThrow(TypeError);
  });
});

describe("HTMLTextAreaElement value and defaultValue", () => {
  it("clears null, normalizes line breaks in the value only, and reads child text content", () => {
    const textarea = makeTextArea();
    textarea.textContent = "foo\r\nbar\rbaz\nqux";
    expect(textarea.defaultValue).toBe("foo\r\nbar\rbaz\nqux");
    expect(textarea.value).toBe("foo\nbar\nbaz\nqux");
    expect(textarea.textLength).toBe("foo\nbar\nbaz\nqux".length);

    textarea.value = "content";
    Reflect.set(textarea, "value", null);
    expect(textarea.value).toBe("");

    const nested = makeTextArea();
    nested.appendChild(page.createTextNode("foo bar"));
    const span = page.createElement("span");
    span.textContent = "baz";
    nested.appendChild(span);
    expect(nested.textContent).toBe("foo barbaz");
    expect(nested.defaultValue).toBe("foo bar");
    expect(nested.value).toBe("foo bar");
  });

  it("keeps a clean value in step with defaultValue and moves the cursor on a write only", () => {
    const clean = makeTextArea();
    expect(clean.selectionStart).toBe(0);
    clean.defaultValue = "123";
    expect(clean.value).toBe("123");
    expect(clean.selectionStart).toBe(0);
    expect(clean.selectionEnd).toBe(0);

    const dirty = makeTextArea();
    dirty.value = "abcdef";
    expect(dirty.selectionStart).toBe(6);
    expect(dirty.selectionEnd).toBe(6);
    dirty.defaultValue = "123";
    expect(dirty.value).toBe("abcdef");
    expect(dirty.selectionStart).toBe(6);
    expect(dirty.selectionEnd).toBe(6);
  });

  it("clamps the selection when a clean value shrinks", () => {
    const textarea = makeTextArea();
    textarea.textContent = "foobar";
    textarea.selectionStart = 3;
    textarea.selectionEnd = 5;
    textarea.firstChild?.remove();
    expect(textarea.selectionStart).toBe(0);
    expect(textarea.selectionEnd).toBe(0);
  });
});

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
];

const APPLICABLE_INPUT_TYPES = ["text", "search", "tel", "url", "password", "aninvalidtype"];

describe("text field selection", () => {
  it.each(NON_APPLICABLE_INPUT_TYPES)("input[type=%s] has no selection API", (type) => {
    const input = makeInput(type);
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
    const input = makeInput(type);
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

  it("setRangeText and setSelectionRange enforce their arguments", () => {
    const input = makeInput("text");
    input.value = "foobar";
    expect(() => call(input, "setRangeText", ["x", 1])).toThrow(TypeError);
    expect(() => call(input, "setRangeText", [])).toThrow(TypeError);
    expect(() => call(input, "setRangeText", ["x", 0, 1, "bogus"])).toThrow(TypeError);
    expect(thrownName(() => call(input, "setRangeText", ["x", 2, 1]))).toBe("IndexSizeError");
    expect(() => call(input, "setSelectionRange", [1])).toThrow(TypeError);

    input.value = "abc";
    input.setSelectionRange(1, 1);
    call(input, "setRangeText", [null]);
    expect(input.value).toBe("anullbc");
  });

  it("select() does not throw on a textarea or an email input", () => {
    const textarea = makeTextArea();
    textarea.textContent = "abc";
    expect(() => textarea.select()).not.toThrow();
    expect(textarea.selectionStart).toBe(0);
    expect(textarea.selectionEnd).toBe(3);

    const email = makeInput("email");
    email.value = "a@b.c";
    expect(() => email.select()).not.toThrow();
    expect(email.selectionStart).toBeNull();
  });
});

describe("negative controls", () => {
  it("selecting an option does not dirty its siblings", () => {
    const select = makeSelect();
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
    const select = makeSelect();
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
});

type StepCase = [string, string, string | null, string | null, string, boolean];

const STEP_CASES: StepCase[] = [
  ["number", "6e-15", null, null, "3e-15", false],
  ["number", "7e-15", null, null, "3e-15", true],
  ["number", "0.3", null, null, "0.1", false],
  ["number", "0.35", null, null, "0.1", true],
  ["number", "1.005", null, null, "0.01", true],
  ["number", "1", null, null, "1e-400", false],
  ["number", "-12345678.9", null, null, "1e-12", false],
  ["number", "3.6", null, null, "0.003", false],
  ["number", "1.23", null, null, "ANY", false],
  ["number", "1.23", null, null, "Any", false],
  ["number", "1.5", null, null, "-1", true],
  ["number", "1", null, null, "0", false],
  ["number", "1.5", null, null, "nonsense", true],
  ["number", "3", null, "1", "2", false],
  ["number", "2", null, "1", "2", true],
  ["number", "3", "1", "2", "2", false],
  ["date", "2014-01-03", "2014-01-01", null, "2", false],
  ["date", "2014-01-02", "2014-01-01", null, "2", true],
  ["time", "12:00:00", null, null, "any", false],
  ["time", "12:00:30", null, null, "60", true],
];

describe("step alignment", () => {
  it.each(STEP_CASES)(
    "stepMismatch(%s, %s, min %s, value %s, step %s) is %s",
    (type, value, min, valueAttr, step, want) => {
      expect(isStepMismatch(type, value, min, valueAttr, step)).toBe(want);
    },
  );

  it("reads step=any case-insensitively and stays bounded on hostile exponents", () => {
    expect(resolvedStep("number", "ANY")).toBeNull();
    expect(resolvedStep("date", "any")).toBeNull();
    expect(isStepMismatch("number", "1e100000", null, null, "1e-100000")).toBe(false);
  });
});

type SanitizeCase = [string, string, SanitizeOpts | undefined, string];

const SANITIZE_CASES: SanitizeCase[] = [
  ["datetime-local", "2014-01-01 11:11:11.111", undefined, "2014-01-01T11:11:11.111"],
  ["datetime-local", "2014-01-01 00:00:00.000", undefined, "2014-01-01T00:00"],
  ["datetime-local", "2014-01-01 11:11:11.100", undefined, "2014-01-01T11:11:11.1"],
  ["datetime-local", "not a date", undefined, ""],
  ["time", "12:00:00", undefined, "12:00:00"],
  ["time", "12:00", undefined, "12:00"],
  ["time", "nope", undefined, ""],
  ["email", " a@b.com \r\n , \n c@d.com ", { multiple: true }, "a@b.com,c@d.com"],
  ["email", " a@b.com \r\n", undefined, "a@b.com"],
  ["color", "red", undefined, "#ff0000"],
  ["color", "#F00", undefined, "#ff0000"],
  ["color", "#fff", undefined, "#ffffff"],
  ["color", "#ABCDEF", undefined, "#abcdef"],
  ["color", "rgb(1,2,3)", undefined, "#010203"],
  ["color", "rgb(1 2 3 / 50%)", undefined, "#010203"],
  ["color", "hsl(120 100% 50%)", undefined, "#00ff00"],
  ["color", "color(display-p3 1 0 0)", undefined, "#ff0000"],
  ["color", "color(srgb 1 0 0)", undefined, "#ff0000"],
  ["color", "lab(50 0 0)", undefined, "#777777"],
  ["color", "oklch(0.7 0.1 200)", undefined, "#40b1b7"],
  ["color", "canvastext", undefined, "#000000"],
  ["color", "ButtonFace", undefined, "#efefef"],
  ["color", "transparent", undefined, "#000000"],
  ["color", "currentcolor", undefined, "#000000"],
  ["color", "bogus", undefined, "#000000"],
  ["color", " red ", undefined, "#000000"],
  ["color", "#ffffff\u0000", undefined, "#000000"],
  ["color", "rgba(0, 0, 0, 0.5)", undefined, "#000000"],
];

describe("value sanitization", () => {
  it.each(SANITIZE_CASES)("sanitizeValue(%s, %s)", (type, value, opts, want) => {
    expect(sanitizeValue(type, value, opts)).toBe(want);
  });
});

const MUTABLE_KINDS = [
  "text",
  "search",
  "url",
  "tel",
  "email",
  "password",
  "date",
  "number",
  "datetime-local",
  "textarea",
];

describe("valueMissing mutability", () => {
  it.each(MUTABLE_KINDS)("reports a required empty %s as missing only when mutable", (kind) => {
    const control = kind === "textarea" ? makeTextArea() : makeInput(kind);
    control.setAttribute("required", "");
    expect(control.validity.valueMissing).toBe(true);

    control.setAttribute("disabled", "");
    expect(control.validity.valueMissing).toBe(false);
    control.removeAttribute("disabled");

    control.setAttribute("readonly", "");
    expect(control.validity.valueMissing).toBe(false);
  });

  it("groups radios by name, so a nameless required radio is never missing", () => {
    const nameless = makeInput("radio");
    nameless.setAttribute("name", "");
    nameless.setAttribute("required", "");
    expect(nameless.validity.valueMissing).toBe(false);

    const named = makeInput("radio");
    named.setAttribute("name", "choice");
    named.setAttribute("required", "");
    expect(named.validity.valueMissing).toBe(true);
  });
});

describe("range validity", () => {
  it("treats a reversed time range as wrapping midnight", () => {
    const input = makeInput("time");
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
    const input = makeInput("number");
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

function appendLinkedOption(select: HTMLSelectElement, value: string, selected = false): void {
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

type SelectCase = [string, (select: HTMLSelectElement) => void, boolean];

const SELECT_CASES: SelectCase[] = [
  ["no options", () => {}, true],
  [
    "the placeholder option",
    (select) => {
      appendLinkedOption(select, "");
      appendLinkedOption(select, "x");
    },
    true,
  ],
  ["an optgroup option", (select) => appendOptgroupOption(select, ""), false],
  [
    "a later empty selected option",
    (select) => {
      appendLinkedOption(select, "x");
      appendLinkedOption(select, "", true);
    },
    false,
  ],
  ["a real first option", (select) => appendLinkedOption(select, "x"), false],
];

describe("select valueMissing", () => {
  it.each(SELECT_CASES)("a required select with %s is missing: %s", (_name, build, missing) => {
    const select = makeSelect();
    select.setAttribute("required", "");
    build(select);
    expect(select.validity.valueMissing).toBe(missing);
  });
});

const WILL_VALIDATE: [string, boolean][] = [
  ["submit", true],
  ["image", true],
  ["hidden", false],
  ["reset", false],
  ["button", false],
];

function disabledFieldsetWith(childNode: { _id: number }, insideFirstLegend: boolean) {
  const fieldset = page.createElement("fieldset");
  fieldset.setAttribute("disabled", "");
  if (insideFirstLegend) {
    const legend = page.createElement("legend");
    link(fieldset, legend);
    link(legend, childNode);
  } else {
    link(fieldset, childNode);
  }
  return fieldset;
}

describe("willValidate", () => {
  it.each(WILL_VALIDATE)("input[type=%s] willValidate is %s", (type, want) => {
    expect(makeInput(type).willValidate).toBe(want);
  });

  it("bars disabled, readonly, datalist and disabled-fieldset controls", () => {
    const disabled = makeInput("submit");
    disabled.setAttribute("disabled", "");
    expect(disabled.willValidate).toBe(false);

    const readonly = makeInput("submit");
    readonly.setAttribute("readonly", "");
    expect(readonly.willValidate).toBe(false);

    const readonlyCheckbox = makeInput("checkbox");
    readonlyCheckbox.setAttribute("readonly", "");
    expect(readonlyCheckbox.willValidate).toBe(false);

    const datalist = page.createElement("datalist");
    const listed = makeInput();
    link(datalist, listed);
    expect(listed.willValidate).toBe(false);

    const outside = makeInput();
    disabledFieldsetWith(outside, false);
    expect(outside.willValidate).toBe(false);

    const inside = makeInput();
    disabledFieldsetWith(inside, true);
    expect(inside.willValidate).toBe(true);
  });
});

describe("showPicker", () => {
  it("succeeds on every input type and consumes user activation", () => {
    for (const type of ["text", "button", "hidden", "date", "color", "file"]) {
      const input = makeInput(type);
      activation.active = true;
      activation.consumed = 0;
      expect(() => input.showPicker()).not.toThrow();
      expect(activation.consumed).toBe(1);
      expect(activation.active).toBe(false);
      // showPicker() does not move focus, so the document keeps its default active element.
      expect(page.activeElement).toBe(body);
    }
  });

  it("throws without activation or on an immutable control", () => {
    const input = makeInput("date");
    expect(() => input.showPicker()).toThrowError(
      expect.objectContaining({ name: "NotAllowedError" }),
    );
    expect(activation.consumed).toBe(0);

    const disabled = makeInput("date");
    disabled.setAttribute("disabled", "");
    activation.active = true;
    expect(() => disabled.showPicker()).toThrowError(
      expect.objectContaining({ name: "InvalidStateError" }),
    );
    expect(activation.consumed).toBe(0);

    const readonly = makeInput("date");
    readonly.setAttribute("readonly", "");
    expect(() => readonly.showPicker()).toThrowError(
      expect.objectContaining({ name: "InvalidStateError" }),
    );
    expect(activation.consumed).toBe(0);
    expect(activation.active).toBe(true);

    // The readonly attribute does not apply to these types, so they stay mutable.
    for (const type of ["checkbox", "color", "file", "button"]) {
      const applicable = makeInput(type);
      applicable.setAttribute("readonly", "");
      activation.active = true;
      expect(() => applicable.showPicker()).not.toThrow();
    }
  });
});

describe("defaultValue and badInput", () => {
  it("reflects the value content attribute and preserves a dirty value when it changes", () => {
    const input = makeInput();
    input.setAttribute("value", "attr");
    expect(input.defaultValue).toBe("attr");

    input.value = "dirty";
    expect(input.value).toBe("dirty");
    expect(input.defaultValue).toBe("attr");

    input.defaultValue = "next";
    expect(input.defaultValue).toBe("next");
    expect(input.value).toBe("dirty");

    const number = makeInput("number");
    number.value = "1";
    number.ksSetUserBadInput(true);
    expect(number.validity.badInput).toBe(true);

    number.defaultValue = "5";
    expect(number.value).toBe("1");
    expect(number.validity.badInput).toBe(true);
  });

  it("reports user-entered unparsable number text", () => {
    const input = makeInput("number");
    input.setAttribute("required", "");
    input.ksSetUserBadInput(true);
    expect(input.value).toBe("");
    expect(input.validity.badInput).toBe(true);
    expect(input.validity.valid).toBe(false);
    expect(input.validity.valueMissing).toBe(true);
  });

  it("clears bad input on a programmatic value write or a type change", () => {
    const written = makeInput("number");
    written.ksSetUserBadInput(true);
    written.value = "1.e";
    expect(written.value).toBe("");
    expect(written.validity.badInput).toBe(false);

    const retyped = makeInput("number");
    retyped.ksSetUserBadInput(true);
    retyped.setAttribute("type", "text");
    expect(retyped.validity.badInput).toBe(false);
  });
});

describe("negative controls", () => {
  it("keeps checkbox, radio, file, and select missing while disabled", () => {
    for (const type of ["checkbox", "radio", "file"]) {
      const input = makeInput(type);
      if (type === "radio") input.setAttribute("name", "group");
      input.setAttribute("required", "");
      input.setAttribute("disabled", "");
      expect(input.validity.valueMissing).toBe(true);
      expect(input.willValidate).toBe(false);
      expect(input.validationMessage).toBe("");
    }

    const select = makeSelect();
    select.setAttribute("required", "");
    select.setAttribute("disabled", "");
    appendLinkedOption(select, "");
    expect(select.validity.valueMissing).toBe(true);
    expect(select.willValidate).toBe(false);
    expect(select.validationMessage).toBe("");
  });

  it("leaves typeMismatch, patternMismatch, range, step, and customError alone", () => {
    const input = makeInput("number");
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

    const email = makeInput("email");
    email.value = "nope";
    expect(email.validity.typeMismatch).toBe(true);
    email.setAttribute("disabled", "");
    expect(email.validity.typeMismatch).toBe(true);

    const patterned = makeInput("text");
    patterned.setAttribute("pattern", "[0-9]+");
    patterned.value = "abc";
    expect(patterned.validity.patternMismatch).toBe(true);
    patterned.setAttribute("readonly", "");
    expect(patterned.validity.patternMismatch).toBe(true);
  });
});

describe("form.submit()", () => {
  it("skips the submit event and interactive validation but still builds the entry list", () => {
    const form = makeForm();
    child(form, "input", { name: "a", value: "1", required: "" });
    const events: string[] = [];
    form.addEventListener("submit", () => events.push("submit"));
    form.addEventListener("invalid", () => events.push("invalid"));
    form.addEventListener("formdata", () => events.push("formdata"));

    form.submit();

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
      form.submit();
      // submit() runs the entry list synchronously, so formdata fired before this line.
      observedInside = formDataEvents.length;
      nested++;
    });

    form.requestSubmit();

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

    form.requestSubmit();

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
    let formDataEvents = 0;
    form.addEventListener("formdata", () => formDataEvents++);

    form.requestSubmit();

    expect(seen).toEqual([{ submitter: null, bubbles: true, cancelable: true }]);
    expect(formDataEvents).toBe(0);
  });

  const skipCases: Array<[string, boolean, boolean]> = [
    ["a novalidate form", true, false],
    ["a formnovalidate submitter", false, true],
  ];

  it.each(skipCases)("skips validation with %s", (_name, formNoValidate, submitterNoValidate) => {
    const form = makeForm();
    if (formNoValidate) form.setAttribute("novalidate", "");
    child(form, "input", { name: "a", required: "" });
    let submitted = 0;
    let submitter: unknown = null;
    form.addEventListener("submit", (event: Idl.Event) => {
      submitted++;
      submitter = Reflect.get(event, "submitter");
      event.preventDefault();
    });
    const button = submitterNoValidate
      ? child(form, "button", { type: "submit", formnovalidate: "" })
      : null;

    form.requestSubmit(button);

    expect(submitted).toBe(1);
    expect(submitter).toBe(button);
  });

  it("ignores a reentrant requestSubmit and does nothing on a disconnected form", () => {
    const form = makeForm();
    child(form, "input", { name: "a", value: "1" });
    let count = 0;
    form.addEventListener("submit", (event: Idl.Event) => {
      count++;
      form.requestSubmit();
      event.preventDefault();
    });
    form.requestSubmit();
    expect(count).toBe(1);

    const disconnected = makeForm();
    disconnected.remove();
    child(disconnected, "input", { name: "a", value: "1" });
    let fired = 0;
    disconnected.addEventListener("submit", () => fired++);
    disconnected.requestSubmit();
    expect(fired).toBe(0);
  });

  it("throws a TypeError for a non-submitter and NotFoundError for a foreign submitter", () => {
    const form = makeForm();
    const other = makeForm();
    const foreign = child(other, "button", { type: "submit" });

    expect(() => form.requestSubmit(body)).toThrow(TypeError);
    let thrown: unknown = null;
    try {
      form.requestSubmit(foreign);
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

    expect(form.elements.length).toBe(2);
    expect(form.length).toBe(2);
    const tags = Array.from(form.elements).map((element) => element.nodeName);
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

    const tags = Array.from(form.elements).map((element) => element.nodeName);
    expect(tags).toEqual(["INPUT", "INPUT", "INPUT", "FIELDSET", "OUTPUT", "OBJECT"]);
  });

  it("submits an image submitter's coordinates in tree order", () => {
    const form = makeForm();
    child(form, "input", { name: "first", value: "1" });
    const image = child(form, "input", { type: "image", name: "img" });
    child(form, "input", { name: "last", value: "2" });
    const captured = recordFormData(form);

    form.requestSubmit(image);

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

    form.submit();
    const submitted = captured[0]?.[1];
    expect(submitted).toBeInstanceOf(File);
    expect((submitted as File).type).toBe("application/octet-stream");
  });

  it("converts lone surrogates in names and values to U+FFFD", () => {
    const form = makeForm();
    child(form, "input", { type: "hidden", name: "a\uDC01", value: "b\uDC01" });
    const captured = recordFormData(form);

    expect(entriesOf(form)).toEqual([["a\uFFFD", "b\uFFFD"]]);
    expect(collectFormEntries(form, null, "UTF-8")).toEqual([["a\uFFFD", "b\uFFFD"]]);

    form.submit();
    expect(captured).toEqual([["a\uFFFD", "b\uFFFD"]]);
  });

  it("keeps newlines in FormData and normalizes them only when encoding", () => {
    const form = makeForm();
    child(form, "input", { type: "hidden", name: "a\nb", value: "c\n\rd" });
    child(form, "input", { type: "hidden", name: "e", value: "f\rg" });
    const expected = [
      ["a\nb", "c\n\rd"],
      ["e", "f\rg"],
    ];

    expect(entriesOf(form)).toEqual(expected);
    expect(collectFormEntries(form, null, "UTF-8")).toEqual(expected);
  });

  it("excludes an option under a disabled optgroup from both paths", () => {
    const form = makeForm();
    const select = child(form, "select", { name: "s", multiple: "" });
    const disabledGroup = child(select, "optgroup", { disabled: "" });
    child(disabledGroup, "option", { value: "1", selected: "" });
    child(select, "option", { value: "2", selected: "" });
    const captured = recordFormData(form);

    expect(entriesOf(form)).toEqual([["s", "2"]]);

    form.submit();
    expect(captured).toEqual([["s", "2"]]);
  });

  it("submits x/y coordinates for a nameless image submitter", () => {
    const form = makeForm();
    const img = child(form, "input", { type: "image" });
    const fd = new FormData(form, img);
    expect(Array.from(fd.entries())).toEqual([
      ["x", "0"],
      ["y", "0"],
    ]);
  });
});

describe("FormData construction", () => {
  it("throws TypeError for a bad argument or submitter, NotFoundError for a foreign one", () => {
    const form = makeForm();
    expect(() => new FormData(body as never)).toThrow(TypeError);
    expect(() => new FormData(form, body)).toThrow(TypeError);

    const other = makeForm();
    const foreign = child(other, "button", { type: "submit" });
    let thrown: unknown = null;
    try {
      new FormData(form, foreign);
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
        new FormData(form);
      } catch (error) {
        caught = error;
      }
    });

    new FormData(form);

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
        form.submit();
      } catch (error) {
        thrown = error;
      }
    });

    new FormData(form);

    expect(events).toBe(1);
    expect(thrown).toBeNull();
  });
});

type EncodeCase = [string, Array<[string, string | File]>, string | string[]];

const ENCODE_CASES: EncodeCase[] = [
  [
    "text/plain",
    [
      ["a\nb", "c\n\rd"],
      ["f", new File([], "b\nc")],
    ],
    "a\r\nb=c\r\n\r\nd\r\nf=b\r\nc\r\n",
  ],
  [
    "application/x-www-form-urlencoded",
    [
      ["a\nb", "c\nd"],
      ["f", new File([], "b\nc")],
    ],
    "a%0D%0Ab=c%0D%0Ad&f=b%0D%0Ac",
  ],
  [
    "multipart/form-data",
    [
      ["a\nb", "c\nd"],
      ["a\n\rb", "x"],
      ["f", new File([], "b\nc")],
    ],
    ['name="a%0D%0Ab"', 'name="a%0D%0A%0D%0Ab"', "c\r\nd\r\n"],
  ],
];

describe("encoding", () => {
  it("converts unpaired surrogates and normalizes line breaks", () => {
    expect(toUsvString("a\uDC01b")).toBe("a\uFFFDb");
    expect(toUsvString("a\uD83D\uDCA9b")).toBe("a\uD83D\uDCA9b");
    expect(normalizeLineBreaksCrlf("a\nb\rc\r\nd\n\re")).toBe("a\r\nb\r\nc\r\nd\r\n\r\ne");
  });

  it.each(ENCODE_CASES)("encodeFormBody(%s) normalizes breaks", (enctype, entries, expected) => {
    const { body } = encodeFormBody(enctype, entries, "UTF-8");
    if (typeof expected === "string") {
      expect(body).toBe(expected);
      return;
    }
    for (const part of expected) expect(body).toContain(part);
  });

  it("leaves a multipart filename unnormalized", () => {
    const entries: Array<[string, string | File]> = [["f", new File([], "b\nc")]];
    const { body } = encodeFormBody("multipart/form-data", entries, "UTF-8");
    expect(body).toContain('filename="b%0Ac"');
    expect(body).not.toContain("b%0D%0Ac");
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

  it("forwards a click from non-interactive content but not from interactive content", () => {
    const cases: Array<{ tag: string; attributes: Record<string, string>; forwards: boolean }> = [
      { tag: "a", attributes: {}, forwards: true },
      { tag: "object", attributes: { tabindex: "0" }, forwards: true },
      { tag: "input", attributes: { type: "hidden" }, forwards: true },
      { tag: "a", attributes: { href: "#" }, forwards: false },
      { tag: "button", attributes: {}, forwards: false },
      { tag: "label", attributes: {}, forwards: false },
    ];
    for (const testCase of cases) {
      const label = makeElement("label");
      label.setAttribute("for", "c");
      body.appendChild(label);
      const control = child(body, "input", { id: "c", type: "checkbox" });
      const descendant = child(label, testCase.tag, testCase.attributes);

      activateLabel(descendant);

      expect(Reflect.get(control, "checked")).toBe(testCase.forwards);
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

    // An enabled label activates and focuses its text control, but not a checkbox.
    const enabledLabel = makeElement("label");
    enabledLabel.setAttribute("for", "e");
    body.appendChild(enabledLabel);
    const enabledDescendant = child(enabledLabel, "span");
    const checkbox = child(body, "input", { id: "e", type: "checkbox" });
    let checkboxFocused = 0;
    checkbox.addEventListener("focus", () => checkboxFocused++);

    activateLabel(enabledDescendant);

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

    form.reset();

    expect(Reflect.get(input, "value")).toBe("changed");
    expect(Reflect.get(textarea, "value")).toBe("reset-text");
  });
});

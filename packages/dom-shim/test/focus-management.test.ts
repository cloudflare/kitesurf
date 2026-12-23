// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { describe, expect, it } from "vitest";
import {
  DOCUMENT_FRAGMENT_NODE,
  DOCUMENT_NODE,
  ELEMENT_NODE,
  HTML_NS,
  SVG_NS,
} from "../src/constants.js";
import {
  createFocusEventInit,
  defaultTabIndex,
  documentHasFocus,
  findFirstFocusableInShadowTree,
  getTabIndex,
  installFocusManagement,
  isFocusable,
  isInert,
  parseTabIndexAttribute,
  resolveFocusTarget,
  retargetActiveElement,
  setTabIndex,
  type FocusableNodeLike,
  type FocusContextHooks,
} from "../src/focus-management.js";
import type * as Idl from "../src/idl/types.generated.js";

class StubNode {
  readonly nodeType: number;
  parentNode: StubNode | null = null;
  readonly children: StubNode[] = [];
  readonly attributes = new Map<string, string>();

  constructor(nodeType: number) {
    this.nodeType = nodeType;
  }

  get parentElement(): StubElement | null {
    return this.parentNode instanceof StubElement ? this.parentNode : null;
  }

  get childNodes(): readonly StubNode[] {
    return this.children;
  }

  get ownerDocument(): StubDocument | null {
    const r = this.getRootNode({ composed: true });
    return r instanceof StubDocument ? r : null;
  }

  get isConnected(): boolean {
    return this.getRootNode({ composed: true }).nodeType === DOCUMENT_NODE;
  }

  hasAttribute(name: string): boolean {
    return this.attributes.has(name);
  }

  getAttribute(name: string): string | null {
    return this.attributes.get(name) ?? null;
  }

  setAttribute(name: string, value: string): void {
    this.attributes.set(name, String(value));
  }

  getRootNode(options?: { composed?: boolean }): StubNode {
    let node: StubNode = this;
    for (let i = 0; i < 4096; i++) {
      if (node.parentNode !== null) {
        node = node.parentNode;
        continue;
      }
      if (options?.composed === true && node instanceof StubShadowRoot) {
        node = node.host;
        continue;
      }
      return node;
    }
    return node;
  }

  appendChild<T extends StubNode>(child: T): T {
    child.parentNode = this;
    this.children.push(child);
    return child;
  }
}

class StubElement extends StubNode {
  readonly localName: string;
  readonly namespaceURI: string;
  style: { display: string; visibility: string } | null = null;
  isContentEditable = false;
  shadowRoot: StubShadowRoot | null = null;

  constructor(localName: string, namespaceURI: string = HTML_NS) {
    super(ELEMENT_NODE);
    this.localName = localName;
    this.namespaceURI = namespaceURI;
  }

  attachShadow(
    options: { delegatesFocus?: boolean; mode?: "open" | "closed" } = {},
  ): StubShadowRoot {
    const root = new StubShadowRoot(this, options.delegatesFocus === true);
    if ((options.mode ?? "open") === "open") this.shadowRoot = root;
    return root;
  }
}

class StubShadowRoot extends StubNode {
  readonly host: StubElement;
  readonly delegatesFocus: boolean;

  constructor(host: StubElement, delegatesFocus: boolean) {
    super(DOCUMENT_FRAGMENT_NODE);
    this.host = host;
    this.delegatesFocus = delegatesFocus;
  }
}

class StubDocument extends StubNode {
  body: StubElement | null = null;
  documentElement: StubElement | null = null;
  defaultView: Idl.Window | null;

  constructor(view: Idl.Window | null = null) {
    super(DOCUMENT_NODE);
    this.defaultView = view;
  }

  override get ownerDocument(): null {
    return null;
  }
}

function makeDocument(view: Idl.Window | null = null): { doc: StubDocument; body: StubElement } {
  const doc = new StubDocument(view);
  const html = doc.appendChild(new StubElement("html"));
  const body = html.appendChild(new StubElement("body"));
  doc.documentElement = html;
  doc.body = body;
  return { doc, body };
}

function makeElement(
  localName: string,
  attrs: Record<string, string> = {},
  namespaceURI: string = HTML_NS,
): StubElement {
  const el = new StubElement(localName, namespaceURI);
  for (const [name, value] of Object.entries(attrs)) el.setAttribute(name, value);
  return el;
}

function expectFocusTarget(
  resolution: ReturnType<typeof resolveFocusTarget>,
  target: FocusableNodeLike,
): void {
  expect(resolution.kind === "focus" && resolution.target === target).toBe(true);
}

describe("tabindex helpers", () => {
  it("parses HTML integers, matches defaults, reflects and coerces values", () => {
    const cases: Array<[string | null | undefined, number | null]> = [
      [null, null],
      [undefined, null],
      ["", null],
      ["invalid", null],
      ["-", null],
      ["+", null],
      ["0", 0],
      ["-1", -1],
      ["  +2 ", 2],
      ["\t\n\f\r 42", 42],
      ["1.5", 1],
      ["10abc", 10],
      ["-0", 0],
      ["2147483647", 2147483647],
      ["-2147483648", -2147483648],
      ["2147483648", null],
      ["-2147483649", null],
      ["99999999999999999999", null],
    ];
    for (const [raw, expected] of cases) expect(parseTabIndexAttribute(raw)).toBe(expected);
    const { body } = makeDocument();
    const details = body.appendChild(makeElement("details"));
    const firstSummary = details.appendChild(makeElement("summary"));
    const secondSummary = details.appendChild(makeElement("summary"));
    const zero = [
      makeElement("input"),
      makeElement("input", { type: "hidden" }),
      makeElement("button"),
      makeElement("a"),
      makeElement("a", { href: "#" }),
      makeElement("a", {}, SVG_NS),
      makeElement("textarea"),
      makeElement("select"),
      makeElement("iframe"),
      makeElement("object"),
      makeElement("frame"),
      firstSummary,
    ];
    const minusOne = [
      makeElement("option"),
      makeElement("optgroup"),
      makeElement("embed"),
      makeElement("span"),
      makeElement("div"),
      makeElement("link"),
      makeElement("link", { href: "#" }),
      details,
      secondSummary,
      makeElement("div", { contenteditable: "" }),
      makeElement("fieldset"),
      makeElement("output"),
      makeElement("slot"),
      makeElement("summary"),
      makeElement("frame"),
    ];
    for (const el of zero) {
      expect(defaultTabIndex(el)).toBe(0);
      expect(getTabIndex(el)).toBe(0);
    }
    for (const el of minusOne.slice(0, -1)) {
      expect(defaultTabIndex(el)).toBe(-1);
      expect(getTabIndex(el)).toBe(-1);
    }
    expect(defaultTabIndex(minusOne[minusOne.length - 1])).toBe(0);
    const div = body.appendChild(makeElement("div"));
    for (const [raw, expected] of [
      ["-1", -1],
      ["0", 0],
      ["1", 1],
      ["  +5 ", 5],
      ["invalid", -1],
      ["", -1],
    ] as const) {
      div.setAttribute("tabindex", raw);
      expect(getTabIndex(div), raw).toBe(expected);
    }
    expect(getTabIndex(body.appendChild(makeElement("button", { tabindex: "invalid" })))).toBe(0);
    for (const [value, expected] of [
      [3, "3"],
      [1.9, "1"],
      [-1, "-1"],
      [2147483648, "-2147483648"],
      ["2", "2"],
    ] as const) {
      setTabIndex(div, value);
      expect(div.getAttribute("tabindex")).toBe(expected);
    }
  });
});

describe("isFocusable and isInert", () => {
  it("inherits visibility hidden from ancestors unless a descendant overrides it", () => {
    const { body } = makeDocument();
    const hidden = body.appendChild(makeElement("div"));
    hidden.style = { display: "", visibility: "hidden" };
    const inner = hidden.appendChild(makeElement("div"));
    const child = inner.appendChild(makeElement("button"));
    expect(isFocusable(child)).toBe(false);
    inner.style = { display: "", visibility: "visible" };
    expect(isFocusable(child)).toBe(true);
  });

  it("matches focusability rules, tabindex overrides, fieldset legend and modal inertness", () => {
    const { body } = makeDocument();
    const details = body.appendChild(makeElement("details"));
    const firstSummary = details.appendChild(makeElement("summary"));
    const secondSummary = details.appendChild(makeElement("summary"));
    const editable = body.appendChild(makeElement("div", { contenteditable: "" }));
    editable.isContentEditable = true;
    const focusable = [
      body.appendChild(makeElement("a", { href: "#" })),
      body.appendChild(makeElement("button")),
      body.appendChild(makeElement("input", { type: "button" })),
      body.appendChild(makeElement("select")),
      body.appendChild(makeElement("textarea")),
      firstSummary,
      editable,
      body.appendChild(makeElement("iframe")),
    ];
    const unfocusable = [
      body.appendChild(makeElement("a")),
      body.appendChild(makeElement("input", { type: "hidden" })),
      body.appendChild(makeElement("summary")),
      secondSummary,
      body.appendChild(makeElement("a", {}, SVG_NS)),
      body.appendChild(makeElement("text", {}, SVG_NS)),
      body.appendChild(makeElement("img")),
    ];
    for (const el of focusable) expect(isFocusable(el)).toBe(true);
    for (const el of unfocusable) expect(isFocusable(el)).toBe(false);
    for (const el of [
      body.appendChild(makeElement("a")),
      body.appendChild(makeElement("a", {}, SVG_NS)),
      body.appendChild(makeElement("text", {}, SVG_NS)),
      body.appendChild(makeElement("img")),
      body.appendChild(makeElement("div")),
      details.appendChild(makeElement("summary")),
    ]) {
      el.setAttribute("tabindex", "invalid");
      expect(isFocusable(el)).toBe(false);
      el.setAttribute("tabindex", "0");
      expect(isFocusable(el)).toBe(true);
      el.setAttribute("tabindex", "-1");
      expect(isFocusable(el)).toBe(true);
    }
    expect(
      isFocusable(body.appendChild(makeElement("a", { href: "#", tabindex: "invalid" }))),
    ).toBe(true);
    expect(
      isFocusable(body.appendChild(makeElement("a", { href: "#", tabindex: "invalid" }, SVG_NS))),
    ).toBe(true);
    expect(
      isFocusable(body.appendChild(makeElement("input", { type: "hidden", tabindex: "0" }))),
    ).toBe(false);
    for (const el of [
      makeElement("button", { disabled: "", tabindex: "0" }),
      makeElement("input", { disabled: "" }),
      makeElement("select", { disabled: "" }),
      makeElement("textarea", { disabled: "" }),
    ]) {
      expect(isFocusable(body.appendChild(el))).toBe(false);
    }
    const hiddenDiv = body.appendChild(makeElement("div", { hidden: "" }));
    expect(isFocusable(hiddenDiv.appendChild(makeElement("button")))).toBe(false);
    expect(isFocusable(body.appendChild(makeElement("button", { hidden: "" })))).toBe(false);
    expect(isFocusable(makeElement("button"))).toBe(false);
    const displayNone = body.appendChild(makeElement("div"));
    displayNone.style = { display: "none", visibility: "" };
    expect(isFocusable(displayNone.appendChild(makeElement("button")))).toBe(false);
    const visibilityHidden = body.appendChild(makeElement("button"));
    visibilityHidden.style = { display: "", visibility: "hidden" };
    expect(isFocusable(visibilityHidden)).toBe(false);
    const fieldset = body.appendChild(makeElement("fieldset", { disabled: "" }));
    const legend = fieldset.appendChild(makeElement("legend"));
    expect(isFocusable(legend.appendChild(makeElement("input")))).toBe(true);
    expect(isFocusable(fieldset.appendChild(makeElement("input")))).toBe(false);
    const twoLegends = body.appendChild(makeElement("fieldset", { disabled: "" }));
    const firstLegend = twoLegends.appendChild(makeElement("legend"));
    const secondLegend = twoLegends.appendChild(makeElement("legend"));
    expect(isFocusable(firstLegend.appendChild(makeElement("input")))).toBe(true);
    expect(isFocusable(secondLegend.appendChild(makeElement("input")))).toBe(false);
    const host = body.appendChild(makeElement("div", { contenteditable: "" }));
    host.isContentEditable = true;
    const child = host.appendChild(makeElement("span"));
    child.isContentEditable = true;
    expect(isFocusable(host)).toBe(true);
    expect(isFocusable(child)).toBe(false);
    const modal = body.appendChild(makeElement("dialog"));
    const modalInput = modal.appendChild(makeElement("input"));
    const outside = body.appendChild(makeElement("button"));
    const modalHost = modal.appendChild(makeElement("div"));
    const modalRoot = modalHost.attachShadow({ mode: "open" });
    const shadowInput = modalRoot.appendChild(makeElement("input"));
    const hooks: FocusContextHooks = { getActiveModalDialog: () => modal };
    expect([
      isInert(outside, hooks),
      isFocusable(outside, hooks),
      isInert(modalInput, hooks),
      isFocusable(modalInput, hooks),
      isInert(shadowInput, hooks),
      isFocusable(outside),
    ]).toEqual([true, false, false, true, false, true]);
    const inertDiv = body.appendChild(makeElement("div", { inert: "" }));
    const inertButton = inertDiv.appendChild(makeElement("button"));
    const inertSpan = inertDiv.appendChild(makeElement("span"));
    expect([
      isInert(inertDiv),
      isInert(inertButton),
      isInert(inertSpan),
      isInert(body.appendChild(makeElement("button"))),
      inertSpan.getAttribute("inert"),
      isFocusable(inertButton),
    ]).toEqual([true, true, true, false, null, false]);
    const inertHost = body.appendChild(makeElement("div", { inert: "" }));
    expect(
      isFocusable(inertHost.attachShadow({ mode: "open" }).appendChild(makeElement("button"))),
    ).toBe(false);
    const a = new StubElement("div");
    const b = new StubElement("div");
    a.parentNode = b;
    b.parentNode = a;
    expect(isInert(b)).toBe(false);
  });
});

describe("retargetActiveElement and findFirstFocusableInShadowTree", () => {
  it("retargets document and shadow trees and finds focusable descendants", () => {
    const { doc, body } = makeDocument();
    const button = body.appendChild(makeElement("button"));
    expect(retargetActiveElement(doc, button)).toBe(button);
    expect(retargetActiveElement(doc, null)).toBe(body);
    expect(retargetActiveElement(doc, makeElement("button"))).toBe(body);
    const openHost = body.appendChild(makeElement("div"));
    const openRoot = openHost.attachShadow({ mode: "open" });
    const openInner = openRoot.appendChild(makeElement("button"));
    expect([
      retargetActiveElement(doc, openInner),
      retargetActiveElement(openRoot, openInner),
      retargetActiveElement(openRoot, button),
    ]).toEqual([openHost, openInner, null]);
    const closedHost = body.appendChild(makeElement("div"));
    const closedRoot = closedHost.attachShadow({ mode: "closed" });
    const closedInner = closedRoot.appendChild(makeElement("button"));
    expect([
      closedHost.shadowRoot,
      retargetActiveElement(doc, closedInner),
      retargetActiveElement(closedRoot, closedInner),
    ]).toEqual([null, closedHost, closedInner]);
    const slotHost = body.appendChild(makeElement("div"));
    const slotRoot = slotHost.attachShadow({ mode: "open" });
    const lightChild = slotHost.appendChild(makeElement("button"));
    expect([
      retargetActiveElement(doc, lightChild),
      retargetActiveElement(slotRoot, lightChild),
    ]).toEqual([lightChild, null]);
    const outerHost = body.appendChild(makeElement("div"));
    const outerRoot = outerHost.attachShadow({ mode: "open" });
    const nestedHost = outerRoot.appendChild(makeElement("div"));
    const nestedRoot = nestedHost.attachShadow({ mode: "open" });
    const inner = nestedRoot.appendChild(makeElement("button"));
    expect([
      retargetActiveElement(doc, inner),
      retargetActiveElement(outerRoot, inner),
      retargetActiveElement(nestedRoot, inner),
    ]).toEqual([outerHost, nestedHost, inner]);
    expect(retargetActiveElement(doc, makeDocument().body.appendChild(makeElement("button")))).toBe(
      body,
    );
    const host = body.appendChild(makeElement("div"));
    const root = host.attachShadow({ mode: "open" });
    root.appendChild(makeElement("div"));
    const first = root.appendChild(makeElement("button"));
    root.appendChild(makeElement("button"));
    expect(findFirstFocusableInShadowTree(root)).toBe(first);
    const emptyRoot = body.appendChild(makeElement("div")).attachShadow({ mode: "open" });
    emptyRoot.appendChild(makeElement("div"));
    expect(findFirstFocusableInShadowTree(emptyRoot)).toBeNull();
    const focusHost = body.appendChild(makeElement("div"));
    const focusRoot = focusHost.attachShadow({ mode: "open" });
    const nested = focusRoot.appendChild(makeElement("div"));
    const nestedFocusRoot = nested.attachShadow({ mode: "open", delegatesFocus: true });
    const deep = nestedFocusRoot.appendChild(makeElement("button"));
    expect(findFirstFocusableInShadowTree(focusRoot)).toBe(deep);
    const plainRoot = body.appendChild(makeElement("div")).attachShadow({ mode: "open" });
    const plainNestedRoot = plainRoot
      .appendChild(makeElement("div"))
      .attachShadow({ mode: "open" });
    plainNestedRoot.appendChild(makeElement("button"));
    const laterButton = plainRoot.appendChild(makeElement("button"));
    expect(findFirstFocusableInShadowTree(plainRoot)).toBe(laterButton);
    const boundedRoot = body.appendChild(makeElement("div")).attachShadow({ mode: "open" });
    for (let i = 0; i < 5000; i++) boundedRoot.appendChild(makeElement("div"));
    expect(findFirstFocusableInShadowTree(boundedRoot)).toBeNull();
  });
});

describe("resolveFocusTarget", () => {
  it("resolves focusable, inert, delegatesFocus and label targets", () => {
    const { body } = makeDocument();
    const button = body.appendChild(makeElement("button"));
    expectFocusTarget(resolveFocusTarget(button, null), button);
    expect(resolveFocusTarget(body.appendChild(makeElement("div")), null)).toEqual({
      kind: "noop",
    });
    const inertDiv = body.appendChild(makeElement("div", { inert: "" }));
    expect(resolveFocusTarget(inertDiv.appendChild(makeElement("button")), null)).toEqual({
      kind: "noop",
    });
    const host = body.appendChild(makeElement("div"));
    const root = host.attachShadow({ mode: "open", delegatesFocus: true });
    root.appendChild(makeElement("div"));
    const shadowButton = root.appendChild(makeElement("button"));
    expectFocusTarget(resolveFocusTarget(host, null), shadowButton);
    const negativeHost = body.appendChild(makeElement("div", { tabindex: "-1" }));
    const negativeButton = negativeHost
      .attachShadow({ mode: "open", delegatesFocus: true })
      .appendChild(makeElement("button"));
    expectFocusTarget(resolveFocusTarget(negativeHost, null), negativeButton);
    const emptyHost = body.appendChild(makeElement("div", { tabindex: "0" }));
    emptyHost.attachShadow({ mode: "open", delegatesFocus: true });
    expect(resolveFocusTarget(emptyHost, null)).toEqual({ kind: "noop" });
    root.appendChild(makeElement("button"));
    const second = root.appendChild(makeElement("button"));
    expect(resolveFocusTarget(host, second)).toEqual({ kind: "noop" });
    const nestedHost = body.appendChild(makeElement("div"));
    const nestedRoot = nestedHost.attachShadow({ mode: "open", delegatesFocus: true });
    const nested = nestedRoot.appendChild(makeElement("div"));
    const deep = nested
      .attachShadow({ mode: "open", delegatesFocus: true })
      .appendChild(makeElement("button"));
    expectFocusTarget(resolveFocusTarget(nestedHost, null), deep);
    const plainHost = body.appendChild(makeElement("div"));
    const plainRoot = plainHost.attachShadow({ mode: "open", delegatesFocus: true });
    const plainNestedRoot = plainRoot
      .appendChild(makeElement("div"))
      .attachShadow({ mode: "open" });
    plainNestedRoot.appendChild(makeElement("button"));
    const laterButton = plainRoot.appendChild(makeElement("button"));
    expectFocusTarget(resolveFocusTarget(plainHost, null), laterButton);
    const slottedHost = body.appendChild(makeElement("div"));
    const slottedRoot = slottedHost.attachShadow({ mode: "open", delegatesFocus: true });
    const lightChild = slottedHost.appendChild(makeElement("button"));
    expect(resolveFocusTarget(slottedHost, null)).toEqual({ kind: "noop" });
    const shadowTarget = slottedRoot.appendChild(makeElement("button"));
    expectFocusTarget(resolveFocusTarget(slottedHost, null), shadowTarget);
    expectFocusTarget(resolveFocusTarget(slottedHost, lightChild), shadowTarget);
  });
});

describe("focus events and installFocusManagement", () => {
  it("builds focus event inits and reports focus only with a browsing context", () => {
    const view = {} as Idl.Window;
    const { doc } = makeDocument(view);
    const relatedTarget = {} as Idl.EventTarget;
    const init = createFocusEventInit(relatedTarget, doc, false);
    expect(init).toMatchObject({
      bubbles: false,
      cancelable: false,
      composed: true,
      view,
      relatedTarget,
    });
    const detached = createFocusEventInit(null, null, true);
    expect(detached).toMatchObject({ view: null, bubbles: true });
    expect(documentHasFocus(makeDocument({} as Idl.Window).doc)).toBe(true);
    expect(documentHasFocus(makeDocument(null).doc)).toBe(false);
    expect(documentHasFocus(new StubDocument(null))).toBe(false);
  });

  it("installs reflecting tabIndex and activeElement accessors idempotently", () => {
    class InstallHTMLElement extends StubElement {
      declare tabIndex: number;
    }
    class InstallSVGElement extends StubElement {
      declare tabIndex: number;
    }
    class InstallShadowRoot extends StubShadowRoot {
      declare readonly activeElement: FocusableNodeLike | null;
    }
    class InstallDocument extends StubDocument {
      declare readonly activeElement: FocusableNodeLike | null;
    }
    const activeRef = { current: null as FocusableNodeLike | null };
    const targets = {
      HTMLElementProto: InstallHTMLElement.prototype,
      SVGElementProto: InstallSVGElement.prototype,
      DocumentProto: InstallDocument.prototype,
      ShadowRootProto: InstallShadowRoot.prototype,
      getActiveElement: (): FocusableNodeLike | null => activeRef.current,
    };
    installFocusManagement(targets);
    installFocusManagement(targets);
    const div = new InstallHTMLElement("div");
    expect(new InstallHTMLElement("button").tabIndex).toBe(0);
    expect(div.tabIndex).toBe(-1);
    div.tabIndex = 4;
    expect(div.getAttribute("tabindex")).toBe("4");
    expect(div.tabIndex).toBe(4);
    div.setAttribute("tabindex", "invalid");
    expect(div.tabIndex).toBe(-1);
    expect(new InstallSVGElement("a", SVG_NS).tabIndex).toBe(0);
    const doc = new InstallDocument(null);
    const body = doc.appendChild(new InstallHTMLElement("body"));
    doc.body = body;
    const host = new InstallHTMLElement("div");
    const root = new InstallShadowRoot(host, false);
    const focused = root.appendChild(new InstallHTMLElement("button"));
    expect([doc.activeElement, root.activeElement]).toEqual([body, null]);
    activeRef.current = focused;
    expect([doc.activeElement, root.activeElement]).toEqual([body, null]);
    body.appendChild(host);
    expect([doc.activeElement, root.activeElement]).toEqual([host, focused]);
    activeRef.current = null;
    expect([doc.activeElement, root.activeElement]).toEqual([body, null]);
    const htmlDescriptor = Object.getOwnPropertyDescriptor(
      InstallHTMLElement.prototype,
      "tabIndex",
    );
    const docDescriptor = Object.getOwnPropertyDescriptor(
      InstallDocument.prototype,
      "activeElement",
    );
    const shadowDescriptor = Object.getOwnPropertyDescriptor(
      InstallShadowRoot.prototype,
      "activeElement",
    );
    expect([
      htmlDescriptor?.configurable,
      htmlDescriptor?.enumerable,
      docDescriptor?.configurable,
      shadowDescriptor?.enumerable,
    ]).toEqual([true, true, true, true]);
    for (const call of [
      () => htmlDescriptor?.get?.call({ nodeType: DOCUMENT_NODE }),
      () => htmlDescriptor?.set?.call({ nodeType: DOCUMENT_NODE }, 1),
      () => docDescriptor?.get?.call({ nodeType: DOCUMENT_FRAGMENT_NODE }),
      () => shadowDescriptor?.get?.call({ nodeType: DOCUMENT_NODE }),
      () => shadowDescriptor?.get?.call({ nodeType: DOCUMENT_FRAGMENT_NODE }),
    ])
      expect(call).toThrow(TypeError);
  });
});

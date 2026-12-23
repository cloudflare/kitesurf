// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Unit tests for the pure focus-management helpers. They take the structural
// FocusableNodeLike surface, so these fixtures are a small fake DOM instead of wasm.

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
  type FocusableDocumentLike,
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
    const root = this.getRootNode({ composed: true });
    return root instanceof StubDocument ? root : null;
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

  removeAttribute(name: string): void {
    this.attributes.delete(name);
  }

  getRootNode(options?: { composed?: boolean }): StubNode {
    let node: StubNode = this;
    for (let hops = 0; hops < 4096; hops++) {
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
  readonly tagName: string;
  readonly namespaceURI: string;
  style: { display: string; visibility: string } | null = null;
  isContentEditable = false;
  shadowRoot: StubShadowRoot | null = null;

  constructor(localName: string, namespaceURI: string = HTML_NS) {
    super(ELEMENT_NODE);
    this.localName = localName;
    this.tagName = namespaceURI === HTML_NS ? localName.toUpperCase() : localName;
    this.namespaceURI = namespaceURI;
  }

  // Mirrors HTMLElement.inert, which reflects only the element's own content attribute.
  get inert(): boolean {
    return this.hasAttribute("inert");
  }

  attachShadow(
    options: { delegatesFocus?: boolean; mode?: "open" | "closed" } = {},
  ): StubShadowRoot {
    const mode = options.mode ?? "open";
    const root = new StubShadowRoot(this, options.delegatesFocus === true, mode);
    if (mode === "open") this.shadowRoot = root;
    return root;
  }
}

class StubShadowRoot extends StubNode {
  readonly host: StubElement;
  readonly delegatesFocus: boolean;
  readonly mode: "open" | "closed";

  constructor(host: StubElement, delegatesFocus: boolean, mode: "open" | "closed") {
    super(DOCUMENT_FRAGMENT_NODE);
    this.host = host;
    this.delegatesFocus = delegatesFocus;
    this.mode = mode;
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

interface Fixture {
  readonly doc: StubDocument;
  readonly html: StubElement;
  readonly body: StubElement;
}

function makeDocument(view: Idl.Window | null = null): Fixture {
  const doc = new StubDocument(view);
  const html = doc.appendChild(new StubElement("html"));
  doc.documentElement = html;
  const body = html.appendChild(new StubElement("body"));
  doc.body = body;
  return { doc, html, body };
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
  expect(resolution.kind).toBe("focus");
  if (resolution.kind === "focus") expect(resolution.target).toBe(target);
}

describe("parseTabIndexAttribute", () => {
  it("returns null when no leading integer is present", () => {
    expect(parseTabIndexAttribute(null)).toBeNull();
    expect(parseTabIndexAttribute(undefined)).toBeNull();
    expect(parseTabIndexAttribute("")).toBeNull();
    expect(parseTabIndexAttribute("invalid")).toBeNull();
    expect(parseTabIndexAttribute("-")).toBeNull();
    expect(parseTabIndexAttribute("+")).toBeNull();
  });

  it("accepts leading whitespace, one sign, and leading digits", () => {
    expect(parseTabIndexAttribute("0")).toBe(0);
    expect(parseTabIndexAttribute("-1")).toBe(-1);
    expect(parseTabIndexAttribute("  +2 ")).toBe(2);
    expect(parseTabIndexAttribute("\t\n\f\r 42")).toBe(42);
    expect(parseTabIndexAttribute("1.5")).toBe(1);
    expect(parseTabIndexAttribute("10abc")).toBe(10);
    expect(parseTabIndexAttribute("-0")).toBe(0);
  });

  it("treats an out-of-long-range value as a parse error", () => {
    expect(parseTabIndexAttribute("2147483647")).toBe(2147483647);
    expect(parseTabIndexAttribute("-2147483648")).toBe(-2147483648);
    expect(parseTabIndexAttribute("2147483648")).toBeNull();
    expect(parseTabIndexAttribute("-2147483649")).toBeNull();
    expect(parseTabIndexAttribute("99999999999999999999")).toBeNull();
  });
});

describe("defaultTabIndex", () => {
  it("matches the tabindex-getter default matrix", () => {
    const { body } = makeDocument();
    const details = body.appendChild(makeElement("details"));
    const firstSummary = details.appendChild(makeElement("summary"));
    const secondSummary = details.appendChild(makeElement("summary"));
    const hostDelegatesFocus = body.appendChild(makeElement("div"));
    hostDelegatesFocus.attachShadow({ delegatesFocus: true });
    const hostNonDelegatesFocus = body.appendChild(makeElement("div"));
    hostNonDelegatesFocus.attachShadow({ delegatesFocus: false });
    const zero: Array<[string, StubElement]> = [
      ["input", body.appendChild(makeElement("input"))],
      ["input[type=hidden]", body.appendChild(makeElement("input", { type: "hidden" }))],
      ["button", body.appendChild(makeElement("button"))],
      ["button[disabled]", body.appendChild(makeElement("button", { disabled: "" }))],
      ["button[hidden]", body.appendChild(makeElement("button", { hidden: "" }))],
      ["a", body.appendChild(makeElement("a"))],
      ["a[href]", body.appendChild(makeElement("a", { href: "#" }))],
      ["svg a", body.appendChild(makeElement("a", {}, SVG_NS))],
      ["textarea", body.appendChild(makeElement("textarea"))],
      ["select", body.appendChild(makeElement("select"))],
      ["select[multiple]", body.appendChild(makeElement("select", { multiple: "" }))],
      ["iframe", body.appendChild(makeElement("iframe"))],
      ["object", body.appendChild(makeElement("object"))],
      ["first summary", firstSummary],
    ];
    const minusOne: Array<[string, StubElement]> = [
      ["option", body.appendChild(makeElement("option"))],
      ["optgroup", body.appendChild(makeElement("optgroup"))],
      ["embed", body.appendChild(makeElement("embed"))],
      ["span", body.appendChild(makeElement("span"))],
      ["div", body.appendChild(makeElement("div"))],
      ["link", body.appendChild(makeElement("link"))],
      ["link[href]", body.appendChild(makeElement("link", { href: "#" }))],
      ["details", details],
      ["second summary", secondSummary],
      ["host delegatesFocus", hostDelegatesFocus],
      ["host non-delegatesFocus", hostNonDelegatesFocus],
      ["div[contenteditable]", body.appendChild(makeElement("div", { contenteditable: "" }))],
      ["scrollable div", body.appendChild(makeElement("div", { style: "overflow: scroll" }))],
      ["fieldset", body.appendChild(makeElement("fieldset"))],
      ["output", body.appendChild(makeElement("output"))],
      ["slot", body.appendChild(makeElement("slot"))],
    ];
    for (const [label, el] of zero) {
      expect(defaultTabIndex(el), label).toBe(0);
      expect(getTabIndex(el), label).toBe(0);
    }
    for (const [label, el] of minusOne) {
      expect(defaultTabIndex(el), label).toBe(-1);
      expect(getTabIndex(el), label).toBe(-1);
    }
  });

  it("gives <frame> a default of 0 whether connected or not", () => {
    const { body } = makeDocument();
    const frameset = body.appendChild(makeElement("frameset"));
    const connected = frameset.appendChild(makeElement("frame"));
    const disconnected = makeElement("frame");
    expect(defaultTabIndex(connected)).toBe(0);
    expect(defaultTabIndex(disconnected)).toBe(0);
  });

  it("gives a summary outside <details> a default of -1", () => {
    const { body } = makeDocument();
    const summary = body.appendChild(makeElement("summary"));
    expect(defaultTabIndex(summary)).toBe(-1);
  });
});

describe("getTabIndex and setTabIndex", () => {
  it("reflects a valid tabindex and falls back to the default", () => {
    const { body } = makeDocument();
    const div = body.appendChild(makeElement("div"));
    expect(getTabIndex(div)).toBe(-1);
    div.setAttribute("tabindex", "-1");
    expect(getTabIndex(div)).toBe(-1);
    div.setAttribute("tabindex", "0");
    expect(getTabIndex(div)).toBe(0);
    div.setAttribute("tabindex", "1");
    expect(getTabIndex(div)).toBe(1);
    div.setAttribute("tabindex", "  +5 ");
    expect(getTabIndex(div)).toBe(5);
    div.setAttribute("tabindex", "invalid");
    expect(getTabIndex(div)).toBe(-1);
    div.setAttribute("tabindex", "");
    expect(getTabIndex(div)).toBe(-1);
    const button = body.appendChild(makeElement("button"));
    button.setAttribute("tabindex", "invalid");
    expect(getTabIndex(button)).toBe(0);
  });

  it("coerces the setter value as a WebIDL long", () => {
    const { body } = makeDocument();
    const div = body.appendChild(makeElement("div"));
    setTabIndex(div, 3);
    expect(div.getAttribute("tabindex")).toBe("3");
    expect(getTabIndex(div)).toBe(3);
    setTabIndex(div, 1.9);
    expect(div.getAttribute("tabindex")).toBe("1");
    setTabIndex(div, -1);
    expect(div.getAttribute("tabindex")).toBe("-1");
    setTabIndex(div, 2147483648);
    expect(div.getAttribute("tabindex")).toBe("-2147483648");
    setTabIndex(div, "2");
    expect(div.getAttribute("tabindex")).toBe("2");
  });
});

describe("isFocusable", () => {
  it("matches the tabindex-focus-flag default matrix", () => {
    const { body } = makeDocument();
    const details = body.appendChild(makeElement("details"));
    const firstSummary = details.appendChild(makeElement("summary"));
    const secondSummary = details.appendChild(makeElement("summary"));
    const editable = body.appendChild(makeElement("div", { contenteditable: "" }));
    editable.isContentEditable = true;
    const focusable: Array<[string, StubElement]> = [
      ["a[href]", body.appendChild(makeElement("a", { href: "#" }))],
      ["button", body.appendChild(makeElement("button"))],
      ["input[type=button]", body.appendChild(makeElement("input", { type: "button" }))],
      ["select", body.appendChild(makeElement("select"))],
      ["textarea", body.appendChild(makeElement("textarea"))],
      ["first summary", firstSummary],
      ["[contenteditable]", editable],
      ["iframe", body.appendChild(makeElement("iframe"))],
    ];
    const unfocusable: Array<[string, StubElement]> = [
      ["a", body.appendChild(makeElement("a"))],
      ["input[type=hidden]", body.appendChild(makeElement("input", { type: "hidden" }))],
      ["summary outside details", body.appendChild(makeElement("summary"))],
      ["second summary", secondSummary],
      ["svg a", body.appendChild(makeElement("a", {}, SVG_NS))],
      ["svg text", body.appendChild(makeElement("text", {}, SVG_NS))],
      ["img", body.appendChild(makeElement("img"))],
    ];
    for (const [label, el] of focusable) expect(isFocusable(el), label).toBe(true);
    for (const [label, el] of unfocusable) expect(isFocusable(el), label).toBe(false);
  });

  it("treats any valid tabindex as focusable, even without native focusability", () => {
    const { body } = makeDocument();
    const details = body.appendChild(makeElement("details"));
    details.appendChild(makeElement("summary"));
    const targets: Array<[string, StubElement]> = [
      ["a", body.appendChild(makeElement("a"))],
      ["svg a", body.appendChild(makeElement("a", {}, SVG_NS))],
      ["svg text", body.appendChild(makeElement("text", {}, SVG_NS))],
      ["second summary", details.appendChild(makeElement("summary"))],
      ["img", body.appendChild(makeElement("img"))],
      ["div", body.appendChild(makeElement("div"))],
      ["summary outside details", body.appendChild(makeElement("summary"))],
    ];
    for (const [label, el] of targets) {
      el.setAttribute("tabindex", "0");
      expect(isFocusable(el), label).toBe(true);
      el.setAttribute("tabindex", "-1");
      expect(isFocusable(el), label).toBe(true);
    }
  });

  it("ignores an invalid tabindex for elements with no native focusability", () => {
    const { body } = makeDocument();
    const aHref = body.appendChild(makeElement("a", { href: "#" }));
    const svgAHref = body.appendChild(makeElement("a", { href: "#" }, SVG_NS));
    const details = body.appendChild(makeElement("details"));
    details.appendChild(makeElement("summary"));
    const targets: Array<[string, StubElement]> = [
      ["a", body.appendChild(makeElement("a"))],
      ["svg a", body.appendChild(makeElement("a", {}, SVG_NS))],
      ["svg text", body.appendChild(makeElement("text", {}, SVG_NS))],
      ["div", body.appendChild(makeElement("div"))],
      ["second summary", details.appendChild(makeElement("summary"))],
      ["img", body.appendChild(makeElement("img"))],
    ];
    for (const [label, el] of targets) {
      el.setAttribute("tabindex", "invalid");
      expect(isFocusable(el), label).toBe(false);
    }
    aHref.setAttribute("tabindex", "invalid");
    svgAHref.setAttribute("tabindex", "invalid");
    expect(isFocusable(aHref)).toBe(true);
    expect(isFocusable(svgAHref)).toBe(true);
  });

  it("keeps <input type=hidden> unfocusable even with a tabindex", () => {
    const { body } = makeDocument();
    const hiddenInput = body.appendChild(makeElement("input", { type: "hidden", tabindex: "0" }));
    expect(defaultTabIndex(hiddenInput)).toBe(0);
    expect(isFocusable(hiddenInput)).toBe(false);
  });

  it("rejects disabled, hidden, detached, and style-hidden elements", () => {
    const { body } = makeDocument();
    const disabled = [
      body.appendChild(makeElement("button", { disabled: "", tabindex: "0" })),
      body.appendChild(makeElement("input", { disabled: "" })),
      body.appendChild(makeElement("select", { disabled: "" })),
      body.appendChild(makeElement("textarea", { disabled: "" })),
    ];
    for (const el of disabled) expect(isFocusable(el)).toBe(false);
    const hiddenDiv = body.appendChild(makeElement("div", { hidden: "" }));
    const buttonInHiddenDiv = hiddenDiv.appendChild(makeElement("button"));
    const hiddenButton = body.appendChild(makeElement("button", { hidden: "" }));
    expect(isFocusable(hiddenButton)).toBe(false);
    expect(isFocusable(buttonInHiddenDiv)).toBe(false);
    expect(isFocusable(makeElement("button"))).toBe(false);
    const displayNone = body.appendChild(makeElement("div"));
    displayNone.style = { display: "none", visibility: "" };
    const buttonInDisplayNone = displayNone.appendChild(makeElement("button"));
    const visibilityHidden = body.appendChild(makeElement("button"));
    visibilityHidden.style = { display: "", visibility: "hidden" };
    expect(isFocusable(buttonInDisplayNone)).toBe(false);
    expect(isFocusable(visibilityHidden)).toBe(false);
  });

  it("exempts only the first legend of a disabled fieldset", () => {
    const { body } = makeDocument();
    const fieldset = body.appendChild(makeElement("fieldset", { disabled: "" }));
    const legend = fieldset.appendChild(makeElement("legend"));
    const inLegend = legend.appendChild(makeElement("input"));
    const outsideLegend = fieldset.appendChild(makeElement("input"));
    expect(isFocusable(inLegend)).toBe(true);
    expect(isFocusable(outsideLegend)).toBe(false);
    const twoLegends = body.appendChild(makeElement("fieldset", { disabled: "" }));
    const firstLegend = twoLegends.appendChild(makeElement("legend"));
    const firstLegendInput = firstLegend.appendChild(makeElement("input"));
    const secondLegend = twoLegends.appendChild(makeElement("legend"));
    const secondLegendInput = secondLegend.appendChild(makeElement("input"));
    expect(isFocusable(firstLegendInput)).toBe(true);
    expect(isFocusable(secondLegendInput)).toBe(false);
    const enabled = body.appendChild(makeElement("fieldset"));
    const enabledLegend = enabled.appendChild(makeElement("legend"));
    expect(isFocusable(enabledLegend.appendChild(makeElement("input")))).toBe(true);
  });

  it("treats only the editing host as focusable through contenteditable", () => {
    const { body } = makeDocument();
    const host = body.appendChild(makeElement("div", { contenteditable: "" }));
    host.isContentEditable = true;
    const child = host.appendChild(makeElement("span"));
    child.isContentEditable = true;
    expect(isFocusable(host)).toBe(true);
    expect(isFocusable(child)).toBe(false);
  });

  it("honours the hidden-style and modal-dialog hooks", () => {
    const { body } = makeDocument();
    const hookHidden = body.appendChild(makeElement("button"));
    const hiddenHooks: FocusContextHooks = { isHiddenByStyle: (el) => el === hookHidden };
    expect(isFocusable(hookHidden, hiddenHooks)).toBe(false);
    expect(isFocusable(hookHidden)).toBe(true);
    const modal = body.appendChild(makeElement("dialog"));
    const modalInput = modal.appendChild(makeElement("input"));
    const outsideButton = body.appendChild(makeElement("button"));
    const modalHost = modal.appendChild(makeElement("div"));
    const modalRoot = modalHost.attachShadow({ mode: "open" });
    const shadowInput = modalRoot.appendChild(makeElement("input"));
    const modalHooks: FocusContextHooks = { getActiveModalDialog: () => modal };
    expect(isInert(outsideButton, modalHooks)).toBe(true);
    expect(isFocusable(outsideButton, modalHooks)).toBe(false);
    expect(isInert(modalInput, modalHooks)).toBe(false);
    expect(isFocusable(modalInput, modalHooks)).toBe(true);
    expect(isInert(shadowInput, modalHooks)).toBe(false);
    expect(isFocusable(outsideButton)).toBe(true);
  });
});

interface CycleNode extends FocusableNodeLike {
  parentNode: CycleNode | null;
}

describe("isInert", () => {
  it("walks the flat tree to an inert ancestor", () => {
    const { body } = makeDocument();
    const inertDiv = body.appendChild(makeElement("div", { inert: "" }));
    const inertButton = inertDiv.appendChild(makeElement("button"));
    const inertSpan = inertDiv.appendChild(makeElement("span"));
    const sibling = body.appendChild(makeElement("button"));
    expect(isInert(inertDiv)).toBe(true);
    expect(isInert(inertButton)).toBe(true);
    expect(isInert(inertSpan)).toBe(true);
    expect(isInert(sibling)).toBe(false);
    // Negative control: the child's own reflected inert attribute stays false.
    expect(inertSpan.getAttribute("inert")).toBeNull();
    expect(inertSpan.inert).toBe(false);
    expect(isFocusable(inertButton)).toBe(false);
  });

  it("propagates an inert host into its shadow tree", () => {
    const { body } = makeDocument();
    const host = body.appendChild(makeElement("div", { inert: "" }));
    const root = host.attachShadow({ mode: "open" });
    const shadowButton = root.appendChild(makeElement("button"));
    expect(isInert(shadowButton)).toBe(true);
    expect(isFocusable(shadowButton)).toBe(false);
  });

  it("marks everything outside a modal dialog inert and everything inside not inert", () => {
    const { body } = makeDocument();
    const modal = body.appendChild(makeElement("dialog"));
    const inside = modal.appendChild(makeElement("button"));
    const outside = body.appendChild(makeElement("button"));
    const hooks: FocusContextHooks = { getActiveModalDialog: () => modal };
    expect(isInert(inside, hooks)).toBe(false);
    expect(isInert(outside, hooks)).toBe(true);
    expect(isInert(outside)).toBe(false);
  });

  it("terminates on a parent cycle", () => {
    const a: CycleNode = { nodeType: ELEMENT_NODE, parentNode: null, hasAttribute: () => false };
    const b: CycleNode = { nodeType: ELEMENT_NODE, parentNode: a, hasAttribute: () => false };
    a.parentNode = b;
    expect(isInert(b)).toBe(false);
  });
});

describe("retargetActiveElement", () => {
  it("returns the focused element for a document and the body when nothing is focused", () => {
    const { doc, body } = makeDocument();
    const button = body.appendChild(makeElement("button"));
    expect(retargetActiveElement(doc, button)).toBe(button);
    expect(retargetActiveElement(doc, null)).toBe(body);
    expect(retargetActiveElement(doc, makeElement("button"))).toBe(body);
  });

  it("retargets an open shadow tree to its host", () => {
    const { doc, body } = makeDocument();
    const host = body.appendChild(makeElement("div"));
    const root = host.attachShadow({ mode: "open" });
    const inner = root.appendChild(makeElement("button"));
    const bodyButton = body.appendChild(makeElement("button"));
    expect(retargetActiveElement(doc, inner)).toBe(host);
    expect(retargetActiveElement(root, inner)).toBe(inner);
    expect(retargetActiveElement(root, bodyButton)).toBeNull();
  });

  it("retargets a closed shadow tree to its host", () => {
    const { doc, body } = makeDocument();
    const host = body.appendChild(makeElement("div"));
    const root = host.attachShadow({ mode: "closed" });
    const inner = root.appendChild(makeElement("button"));
    expect(host.shadowRoot).toBeNull();
    expect(retargetActiveElement(doc, inner)).toBe(host);
    expect(retargetActiveElement(root, inner)).toBe(inner);
  });

  it("keeps a slotted light-DOM child in the document tree", () => {
    const { doc, body } = makeDocument();
    const host = body.appendChild(makeElement("div"));
    const root = host.attachShadow({ mode: "open" });
    const lightChild = host.appendChild(makeElement("button"));
    expect(retargetActiveElement(doc, lightChild)).toBe(lightChild);
    expect(retargetActiveElement(root, lightChild)).toBeNull();
  });

  it("returns null for a sibling shadow tree", () => {
    const { body } = makeDocument();
    const hostA = body.appendChild(makeElement("div"));
    const rootA = hostA.attachShadow({ mode: "open" });
    const hostB = body.appendChild(makeElement("div"));
    const rootB = hostB.attachShadow({ mode: "open" });
    const inA = rootA.appendChild(makeElement("button"));
    expect(retargetActiveElement(rootA, inA)).toBe(inA);
    expect(retargetActiveElement(rootB, inA)).toBeNull();
  });

  it("retargets each level of a nested shadow tree", () => {
    const { doc, body } = makeDocument();
    const outerHost = body.appendChild(makeElement("div"));
    const outerRoot = outerHost.attachShadow({ mode: "open" });
    const nestedHost = outerRoot.appendChild(makeElement("div"));
    const nestedRoot = nestedHost.attachShadow({ mode: "open" });
    const inner = nestedRoot.appendChild(makeElement("button"));
    expect(retargetActiveElement(doc, inner)).toBe(outerHost);
    expect(retargetActiveElement(outerRoot, inner)).toBe(nestedHost);
    expect(retargetActiveElement(nestedRoot, inner)).toBe(inner);
  });

  it("falls back to the body for an element in another document", () => {
    const { doc, body } = makeDocument();
    const other = makeDocument();
    const otherButton = other.body.appendChild(makeElement("button"));
    expect(retargetActiveElement(doc, otherButton)).toBe(body);
    const host = body.appendChild(makeElement("div"));
    const root = host.attachShadow({ mode: "open" });
    expect(retargetActiveElement(root, otherButton)).toBeNull();
  });
});

describe("findFirstFocusableInShadowTree", () => {
  it("returns the first focusable descendant in tree order", () => {
    const { body } = makeDocument();
    const host = body.appendChild(makeElement("div"));
    const root = host.attachShadow({ mode: "open" });
    root.appendChild(makeElement("div"));
    const first = root.appendChild(makeElement("button"));
    root.appendChild(makeElement("button"));
    expect(findFirstFocusableInShadowTree(root)).toBe(first);
  });

  it("returns null when nothing inside is focusable", () => {
    const { body } = makeDocument();
    const host = body.appendChild(makeElement("div"));
    const root = host.attachShadow({ mode: "open" });
    root.appendChild(makeElement("div"));
    expect(findFirstFocusableInShadowTree(root)).toBeNull();
  });

  it("descends into a nested delegatesFocus host and skips a plain one", () => {
    const { body } = makeDocument();
    const host = body.appendChild(makeElement("div"));
    const root = host.attachShadow({ mode: "open" });
    const nested = root.appendChild(makeElement("div"));
    const nestedRoot = nested.attachShadow({ mode: "open", delegatesFocus: true });
    const deep = nestedRoot.appendChild(makeElement("button"));
    expect(findFirstFocusableInShadowTree(root)).toBe(deep);
    const plainHost = body.appendChild(makeElement("div"));
    const plainRoot = plainHost.attachShadow({ mode: "open" });
    const plainNested = plainRoot.appendChild(makeElement("div"));
    const plainNestedRoot = plainNested.attachShadow({ mode: "open" });
    plainNestedRoot.appendChild(makeElement("button"));
    const laterButton = plainRoot.appendChild(makeElement("button"));
    expect(findFirstFocusableInShadowTree(plainRoot)).toBe(laterButton);
  });

  it("stops after the bounded walk instead of scanning forever", () => {
    const { body } = makeDocument();
    const host = body.appendChild(makeElement("div"));
    const root = host.attachShadow({ mode: "open" });
    for (let index = 0; index < 5000; index++) root.appendChild(makeElement("div"));
    expect(findFirstFocusableInShadowTree(root)).toBeNull();
  });
});

describe("resolveFocusTarget", () => {
  it("focuses a plainly focusable target", () => {
    const { body } = makeDocument();
    const button = body.appendChild(makeElement("button"));
    expectFocusTarget(resolveFocusTarget(button, null), button);
    const div = body.appendChild(makeElement("div"));
    expect(resolveFocusTarget(div, null)).toEqual({ kind: "noop" });
    const inertDiv = body.appendChild(makeElement("div", { inert: "" }));
    const inertButton = inertDiv.appendChild(makeElement("button"));
    expect(resolveFocusTarget(inertButton, null)).toEqual({ kind: "noop" });
  });

  it("delegates to the first focusable shadow descendant", () => {
    const { body } = makeDocument();
    const host = body.appendChild(makeElement("div"));
    const root = host.attachShadow({ mode: "open", delegatesFocus: true });
    root.appendChild(makeElement("div"));
    const shadowButton = root.appendChild(makeElement("button"));
    expectFocusTarget(resolveFocusTarget(host, null), shadowButton);
  });

  it("delegates even when the host itself has tabindex=-1", () => {
    const { body } = makeDocument();
    const host = body.appendChild(makeElement("div", { tabindex: "-1" }));
    const root = host.attachShadow({ mode: "open", delegatesFocus: true });
    const shadowButton = root.appendChild(makeElement("button"));
    expectFocusTarget(resolveFocusTarget(host, null), shadowButton);
  });

  it("does nothing when the shadow tree has no focusable descendant", () => {
    const { body } = makeDocument();
    const host = body.appendChild(makeElement("div", { tabindex: "0" }));
    host.attachShadow({ mode: "open", delegatesFocus: true });
    expect(resolveFocusTarget(host, null)).toEqual({ kind: "noop" });
  });

  it("keeps an already-focused non-first shadow descendant", () => {
    const { body } = makeDocument();
    const host = body.appendChild(makeElement("div"));
    const root = host.attachShadow({ mode: "open", delegatesFocus: true });
    root.appendChild(makeElement("button"));
    const second = root.appendChild(makeElement("button"));
    expect(resolveFocusTarget(host, second)).toEqual({ kind: "noop" });
  });

  it("descends into nested delegatesFocus hosts and skips plain ones", () => {
    const { body } = makeDocument();
    const host = body.appendChild(makeElement("div"));
    const root = host.attachShadow({ mode: "open", delegatesFocus: true });
    const nested = root.appendChild(makeElement("div"));
    const nestedRoot = nested.attachShadow({ mode: "open", delegatesFocus: true });
    const deep = nestedRoot.appendChild(makeElement("button"));
    expectFocusTarget(resolveFocusTarget(host, null), deep);
    const plainHost = body.appendChild(makeElement("div"));
    const plainRoot = plainHost.attachShadow({ mode: "open", delegatesFocus: true });
    const plainNested = plainRoot.appendChild(makeElement("div"));
    const plainNestedRoot = plainNested.attachShadow({ mode: "open" });
    plainNestedRoot.appendChild(makeElement("button"));
    const laterButton = plainRoot.appendChild(makeElement("button"));
    expectFocusTarget(resolveFocusTarget(plainHost, null), laterButton);
  });

  it("reaches a closed shadow root through the getShadowRoot hook", () => {
    const { body } = makeDocument();
    const host = body.appendChild(makeElement("div"));
    const root = host.attachShadow({ mode: "closed", delegatesFocus: true });
    const shadowButton = root.appendChild(makeElement("button"));
    const hooks: FocusContextHooks = {
      getShadowRoot: (candidate) => (candidate === host ? root : null),
    };
    expect(host.shadowRoot).toBeNull();
    expectFocusTarget(resolveFocusTarget(host, null, hooks), shadowButton);
    expect(resolveFocusTarget(host, null)).toEqual({ kind: "noop" });
  });

  it("skips slotted light-DOM children in favour of shadow descendants", () => {
    const { body } = makeDocument();
    const host = body.appendChild(makeElement("div"));
    const root = host.attachShadow({ mode: "open", delegatesFocus: true });
    const lightChild = host.appendChild(makeElement("button"));
    expect(resolveFocusTarget(host, null)).toEqual({ kind: "noop" });
    const shadowButton = root.appendChild(makeElement("button"));
    expectFocusTarget(resolveFocusTarget(host, null), shadowButton);
    expectFocusTarget(resolveFocusTarget(host, lightChild), shadowButton);
  });
});

describe("createFocusEventInit and documentHasFocus", () => {
  it("carries the window as view and keeps the flags", () => {
    const view = {} as Idl.Window;
    const { doc } = makeDocument(view);
    const relatedTarget = {} as Idl.EventTarget;
    const init = createFocusEventInit(relatedTarget, doc, false);
    expect(init.bubbles).toBe(false);
    expect(init.cancelable).toBe(false);
    expect(init.composed).toBe(true);
    expect(init.view).toBe(view);
    expect(init.relatedTarget).toBe(relatedTarget);
  });

  it("uses a null view for a detached document", () => {
    const init = createFocusEventInit(null, null, true);
    expect(init.view).toBeNull();
    expect(init.bubbles).toBe(true);
  });

  it("reports focus only when the document has a browsing context", () => {
    expect(documentHasFocus(makeDocument({} as Idl.Window).doc)).toBe(true);
    expect(documentHasFocus(makeDocument(null).doc)).toBe(false);
    const bare: FocusableDocumentLike = { nodeType: DOCUMENT_NODE };
    expect(documentHasFocus(bare)).toBe(false);
  });
});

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

describe("installFocusManagement", () => {
  function install(): {
    readonly activeRef: { current: FocusableNodeLike | null };
    readonly htmlProto: object;
    readonly svgProto: object;
    readonly docProto: object;
    readonly shadowProto: object;
  } {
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
    return {
      activeRef,
      htmlProto: InstallHTMLElement.prototype,
      svgProto: InstallSVGElement.prototype,
      docProto: InstallDocument.prototype,
      shadowProto: InstallShadowRoot.prototype,
    };
  }

  it("installs a reflecting tabIndex on HTML and SVG prototypes", () => {
    install();
    const button = new InstallHTMLElement("button");
    expect(button.tabIndex).toBe(0);
    const div = new InstallHTMLElement("div");
    expect(div.tabIndex).toBe(-1);
    div.tabIndex = 4;
    expect(div.getAttribute("tabindex")).toBe("4");
    expect(div.tabIndex).toBe(4);
    div.setAttribute("tabindex", "invalid");
    expect(div.tabIndex).toBe(-1);
    const svgA = new InstallSVGElement("a", SVG_NS);
    expect(svgA.tabIndex).toBe(0);
  });

  it("installs activeElement on Document and ShadowRoot with retargeting", () => {
    const { activeRef } = install();
    const doc = new InstallDocument(null);
    const body = doc.appendChild(new InstallHTMLElement("body"));
    doc.body = body;
    const host = new InstallHTMLElement("div");
    const root = new InstallShadowRoot(host, false, "open");
    const focused = root.appendChild(new InstallHTMLElement("button"));
    expect(doc.activeElement).toBe(body);
    expect(root.activeElement).toBeNull();
    activeRef.current = focused;
    expect(doc.activeElement).toBe(body);
    body.appendChild(host);
    expect(doc.activeElement).toBe(host);
    expect(root.activeElement).toBe(focused);
    activeRef.current = null;
    expect(doc.activeElement).toBe(body);
    expect(root.activeElement).toBeNull();
  });

  it("brand-checks receivers and keeps descriptors idempotent", () => {
    const { htmlProto, docProto, shadowProto } = install();
    const htmlDescriptor = Object.getOwnPropertyDescriptor(htmlProto, "tabIndex");
    const docDescriptor = Object.getOwnPropertyDescriptor(docProto, "activeElement");
    const shadowDescriptor = Object.getOwnPropertyDescriptor(shadowProto, "activeElement");
    expect(htmlDescriptor?.configurable).toBe(true);
    expect(htmlDescriptor?.enumerable).toBe(true);
    expect(docDescriptor?.configurable).toBe(true);
    expect(shadowDescriptor?.enumerable).toBe(true);
    expect(() => htmlDescriptor?.get?.call({ nodeType: DOCUMENT_NODE })).toThrow(TypeError);
    expect(() => htmlDescriptor?.set?.call({ nodeType: DOCUMENT_NODE }, 1)).toThrow(TypeError);
    expect(() => docDescriptor?.get?.call({ nodeType: DOCUMENT_FRAGMENT_NODE })).toThrow(TypeError);
    expect(() => shadowDescriptor?.get?.call({ nodeType: DOCUMENT_NODE })).toThrow(TypeError);
    expect(() => shadowDescriptor?.get?.call({ nodeType: DOCUMENT_FRAGMENT_NODE })).toThrow(
      TypeError,
    );
  });
});

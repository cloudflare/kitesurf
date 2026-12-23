// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Behavioral depth for the Navigation API (`window.stop()`, precommit redirects, same-origin
// guards) and the HTML Sanitizer API (exact-match names, PR #254 defaults, canonical `get()`,
// the safe baseline, and element-specific `javascript:` URLs). The sanitizer runs over a parsed
// tree, so this file builds one with a small in-memory fixture parser.
import { describe, expect, it } from "vitest";
import { KsErrorEvent } from "../src/events/event.js";
import type * as Idl from "../src/idl/types.generated.js";
import {
  NavigateEvent,
  NavigationTransition,
  createNavigation,
  type NavigationHost,
  type NavigationResult,
} from "../src/navigation.js";
import { Sanitizer, installSanitizerApi } from "../src/sanitizer.js";

const HTML_NS = "http://www.w3.org/1999/xhtml";
const SVG_NS = "http://www.w3.org/2000/svg";
const MATHML_NS = "http://www.w3.org/1998/Math/MathML";
const XLINK_NS = "http://www.w3.org/1999/xlink";

const ELEMENT_NODE = 1;
const TEXT_NODE = 3;
const COMMENT_NODE = 8;
const DOCUMENT_NODE = 9;
const DOCUMENT_FRAGMENT_NODE = 11;

// --- Navigation helpers -----------------------------------------------------

const START_URL = "https://example.com/start";

interface NavigationEnvironment {
  readonly host: NavigationHost;
  readonly updates: Array<{ url: string; reason: string }>;
  readonly unintercepted: string[];
  current(): string;
}

function navigationHost(initialUrl = START_URL): NavigationEnvironment {
  let current = initialUrl;
  const updates: Array<{ url: string; reason: string }> = [];
  const unintercepted: string[] = [];
  const host: NavigationHost = {
    getCurrentUrl: () => current,
    getDocumentUrl: () => initialUrl,
    setCurrentUrl: (url, reason) => {
      current = url;
      updates.push({ url, reason });
    },
    scrollTo: () => {},
    getScrollOffset: () => ({ x: 0, y: 0 }),
    isDocumentFullyActive: () => true,
    hasTransientActivation: () => false,
    onUninterceptedNavigation: (url) => {
      unintercepted.push(url);
    },
  };
  return { host, updates, unintercepted, current: () => current };
}

function errorName(fn: () => unknown): string {
  try {
    fn();
  } catch (error) {
    return error instanceof Error ? error.name : String(error);
  }
  return "no error";
}

async function rejectionName(promise: Promise<unknown>): Promise<string> {
  try {
    await promise;
  } catch (error) {
    return error instanceof Error ? error.name : String(error);
  }
  return "resolved";
}

async function resultNames(result: NavigationResult): Promise<[string, string]> {
  return Promise.all([rejectionName(result.committed), rejectionName(result.finished)]);
}

// --- Sanitizer fixture: a minimal node tree and parser ----------------------

interface FixtureAttribute {
  name: string;
  localName: string;
  namespaceURI: string | null;
  value: string;
}

class FixtureNode {
  nodeType: number;
  nodeName: string;
  localName: string;
  namespaceURI: string | null;
  data: string;
  target: string | null = null;
  parentNode: FixtureNode | null = null;
  childNodes: FixtureNode[] = [];
  attributes: FixtureAttribute[] = [];

  constructor(
    nodeType: number,
    nodeName: string,
    localName: string,
    namespaceURI: string | null,
    data = "",
  ) {
    this.nodeType = nodeType;
    this.nodeName = nodeName;
    this.localName = localName;
    this.namespaceURI = namespaceURI;
    this.data = data;
  }

  get nextSibling(): FixtureNode | null {
    const parent = this.parentNode;
    if (parent === null) return null;
    const index = parent.childNodes.indexOf(this);
    return index >= 0 && index + 1 < parent.childNodes.length ? parent.childNodes[index + 1] : null;
  }

  getAttributeNames(): string[] {
    return this.attributes.map((attribute) => attribute.name);
  }

  getAttribute(name: string): string | null {
    for (const attribute of this.attributes) {
      if (attribute.name === name) return attribute.value;
    }
    return null;
  }

  removeAttribute(name: string): void {
    this.attributes = this.attributes.filter((attribute) => attribute.name !== name);
  }

  remove(): void {
    const parent = this.parentNode;
    if (parent !== null) parent.removeChild(this);
  }

  removeChild(node: FixtureNode): FixtureNode {
    const index = this.childNodes.indexOf(node);
    if (index >= 0) this.childNodes.splice(index, 1);
    node.parentNode = null;
    return node;
  }

  insertBefore(node: FixtureNode, child: FixtureNode | null): FixtureNode {
    const owner = node.parentNode;
    if (owner !== null) owner.removeChild(node);
    const index = child === null ? -1 : this.childNodes.indexOf(child);
    if (index < 0) this.childNodes.push(node);
    else this.childNodes.splice(index, 0, node);
    node.parentNode = this;
    return node;
  }

  appendChild(node: FixtureNode): FixtureNode {
    return this.insertBefore(node, null);
  }

  replaceChildren(...nodes: Array<FixtureNode | string>): void {
    for (const child of this.childNodes.slice()) this.removeChild(child);
    for (const node of expandNodes(nodes)) this.appendChild(node);
  }

  append(...nodes: Array<FixtureNode | string>): void {
    for (const node of expandNodes(nodes)) this.appendChild(node);
  }

  prepend(...nodes: Array<FixtureNode | string>): void {
    const first = this.childNodes.length > 0 ? this.childNodes[0] : null;
    for (const node of expandNodes(nodes)) this.insertBefore(node, first);
  }
}

class FixtureFragment extends FixtureNode {
  constructor() {
    super(DOCUMENT_FRAGMENT_NODE, "#document-fragment", "", null);
  }
}

class FixtureElement extends FixtureNode {
  content: FixtureFragment | null = null;

  declare setHTML: (input: unknown, options?: unknown) => void;
  declare appendHTML: (input: unknown, options?: unknown) => void;
  declare appendHTMLUnsafe: (input: unknown, options?: unknown) => void;
  declare prependHTML: (input: unknown, options?: unknown) => void;
  declare beforeHTML: (input: unknown, options?: unknown) => void;
  declare afterHTML: (input: unknown, options?: unknown) => void;
  declare replaceWithHTML: (input: unknown, options?: unknown) => void;
  declare streamHTML: (options?: unknown) => WritableStream<string>;
  declare streamAppendHTML: (options?: unknown) => WritableStream<string>;

  constructor(
    localName: string,
    namespaceURI: string = HTML_NS,
    attributes: FixtureAttribute[] = [],
  ) {
    super(ELEMENT_NODE, localName, localName, namespaceURI);
    this.attributes = attributes;
    if (localName === "template" && namespaceURI === HTML_NS) this.content = new FixtureFragment();
  }
}

class FixtureDocument extends FixtureNode {
  declare static parseHTML: (html: unknown, options?: unknown) => FixtureDocument;
  declare static parseHTMLUnsafe: (html: unknown, options?: unknown) => FixtureDocument;

  constructor() {
    super(DOCUMENT_NODE, "#document", "", null);
  }
}

class FixtureCharacterData extends FixtureNode {
  declare beforeHTML: (input: unknown, options?: unknown) => void;
  declare afterHTML: (input: unknown, options?: unknown) => void;
  declare replaceWithHTML: (input: unknown, options?: unknown) => void;

  constructor(nodeType: number, nodeName: string, data: string) {
    super(nodeType, nodeName, "", null, data);
  }
}

class FixtureText extends FixtureCharacterData {
  constructor(data: string) {
    super(TEXT_NODE, "#text", data);
  }
}

class FixtureComment extends FixtureCharacterData {
  constructor(data: string) {
    super(COMMENT_NODE, "#comment", data);
  }
}

function expandNodes(nodes: Array<FixtureNode | string>): FixtureNode[] {
  const out: FixtureNode[] = [];
  for (const node of nodes) {
    const value: FixtureNode = typeof node === "string" ? new FixtureText(node) : node;
    if (value.nodeType === DOCUMENT_FRAGMENT_NODE) {
      for (const child of value.childNodes.slice()) out.push(child);
    } else {
      out.push(value);
    }
  }
  return out;
}

const VOID_ELEMENTS = new Set([
  "area",
  "base",
  "br",
  "col",
  "embed",
  "frame",
  "hr",
  "img",
  "input",
  "link",
  "meta",
  "param",
  "source",
  "track",
  "wbr",
]);

// The HTML parser adjusts these SVG attribute names back to camelCase in foreign content.
const SVG_ATTRIBUTE_CASE: Readonly<Record<string, string>> = {
  attributename: "attributeName",
  lengthadjust: "lengthAdjust",
  markerheight: "markerHeight",
  markerunits: "markerUnits",
  markerwidth: "markerWidth",
  pathlength: "pathLength",
  preserveaspectratio: "preserveAspectRatio",
  refx: "refX",
  refy: "refY",
  startoffset: "startOffset",
  textlength: "textLength",
  viewbox: "viewBox",
};

function isSpaceCode(code: number): boolean {
  return code === 0x20 || code === 0x09 || code === 0x0a || code === 0x0c || code === 0x0d;
}

function decodeEntities(value: string): string {
  return value
    .split("&lt;")
    .join("<")
    .split("&gt;")
    .join(">")
    .split("&quot;")
    .join('"')
    .split("&#39;")
    .join("'")
    .split("&amp;")
    .join("&");
}

function parseAttributes(source: string, namespaceURI: string): FixtureAttribute[] {
  const attributes: FixtureAttribute[] = [];
  let index = 0;
  while (index < source.length) {
    while (index < source.length && isSpaceCode(source.charCodeAt(index))) index++;
    if (index >= source.length) break;
    let nameEnd = index;
    while (nameEnd < source.length) {
      const code = source.charCodeAt(nameEnd);
      if (isSpaceCode(code) || code === 0x3d) break;
      nameEnd++;
    }
    const rawName = source.slice(index, nameEnd);
    index = nameEnd;
    while (index < source.length && isSpaceCode(source.charCodeAt(index))) index++;
    let value = "";
    if (source[index] === "=") {
      index++;
      while (index < source.length && isSpaceCode(source.charCodeAt(index))) index++;
      const quote = source[index];
      if (quote === '"' || quote === "'") {
        index++;
        const end = source.indexOf(quote, index);
        value = end < 0 ? source.slice(index) : source.slice(index, end);
        index = end < 0 ? source.length : end + 1;
      } else {
        let end = index;
        while (end < source.length && !isSpaceCode(source.charCodeAt(end))) end++;
        value = source.slice(index, end);
        index = end;
      }
    }
    if (rawName.length === 0) continue;
    if (rawName.startsWith("xlink:")) {
      attributes.push({
        name: rawName,
        localName: rawName.slice("xlink:".length),
        namespaceURI: XLINK_NS,
        value: decodeEntities(value),
      });
      continue;
    }
    const localName =
      namespaceURI === HTML_NS
        ? rawName.toLowerCase()
        : (SVG_ATTRIBUTE_CASE[rawName.toLowerCase()] ?? rawName);
    attributes.push({
      name: localName,
      localName,
      namespaceURI: null,
      value: decodeEntities(value),
    });
  }
  return attributes;
}

function parseFragmentNodes(html: string): FixtureFragment {
  const root = new FixtureFragment();
  const stack: FixtureElement[] = [];
  let container: FixtureNode = root;
  let index = 0;

  const closeElement = (name: string): void => {
    for (let open = stack.length - 1; open >= 0; open--) {
      if (stack[open].localName === name) {
        stack.length = open;
        container = stack.length > 0 ? stack[stack.length - 1] : root;
        return;
      }
    }
  };

  while (index < html.length) {
    const lt = html.indexOf("<", index);
    if (lt < 0) {
      if (index < html.length)
        container.appendChild(new FixtureText(decodeEntities(html.slice(index))));
      break;
    }
    if (lt > index) container.appendChild(new FixtureText(decodeEntities(html.slice(index, lt))));

    if (html.startsWith("<!--", lt)) {
      const end = html.indexOf("-->", lt + 4);
      const stop = end < 0 ? html.length : end;
      container.appendChild(new FixtureComment(html.slice(lt + 4, stop)));
      index = end < 0 ? html.length : end + 3;
      continue;
    }
    if (html.startsWith("</", lt)) {
      const gt = html.indexOf(">", lt);
      const stop = gt < 0 ? html.length : gt;
      closeElement(
        html
          .slice(lt + 2, stop)
          .trim()
          .toLowerCase(),
      );
      index = gt < 0 ? html.length : gt + 1;
      continue;
    }

    let gt = lt + 1;
    let quote: string | null = null;
    while (gt < html.length) {
      const char = html[gt];
      if (quote !== null) {
        if (char === quote) quote = null;
      } else if (char === '"' || char === "'") {
        quote = char;
      } else if (char === ">") {
        break;
      }
      gt++;
    }
    const stop = gt >= html.length ? html.length : gt;
    let tag = html.slice(lt + 1, stop);
    const selfClosing = tag.endsWith("/");
    if (selfClosing) tag = tag.slice(0, -1);
    let nameEnd = 0;
    while (nameEnd < tag.length) {
      const code = tag.charCodeAt(nameEnd);
      if (isSpaceCode(code) || code === 0x2f) break;
      nameEnd++;
    }
    const rawName = tag.slice(0, nameEnd);
    index = stop + 1;
    if (rawName.length === 0) continue;

    const parentNamespace = stack.length > 0 ? stack[stack.length - 1].namespaceURI : null;
    const lowerName = rawName.toLowerCase();
    let namespaceURI = HTML_NS;
    if (lowerName === "svg") namespaceURI = SVG_NS;
    else if (lowerName === "math") namespaceURI = MATHML_NS;
    else if (parentNamespace === SVG_NS || parentNamespace === MATHML_NS) {
      namespaceURI = parentNamespace;
    }
    const localName = namespaceURI === HTML_NS ? lowerName : rawName;
    const element = new FixtureElement(
      localName,
      namespaceURI,
      parseAttributes(tag.slice(nameEnd), namespaceURI),
    );
    container.appendChild(element);
    if (!selfClosing && !(namespaceURI === HTML_NS && VOID_ELEMENTS.has(localName))) {
      stack.push(element);
      container = element;
    }
  }
  return root;
}

function parseDocumentNodes(html: string): FixtureDocument {
  const document = new FixtureDocument();
  const root = new FixtureElement("html");
  root.appendChild(new FixtureElement("head"));
  const body = new FixtureElement("body");
  root.appendChild(body);
  document.appendChild(root);
  const fragment = parseFragmentNodes(html);
  for (const child of fragment.childNodes.slice()) body.appendChild(child);
  return document;
}

const installed = installSanitizerApi({
  Element: FixtureElement,
  Document: FixtureDocument,
  DocumentImpl: FixtureDocument,
  ShadowRoot: FixtureFragment,
  CharacterData: FixtureCharacterData,
  hooks: {
    parseFragment: (_context: unknown, html: string, _scriptingOff: boolean) =>
      parseFragmentNodes(html),
    parseDocument: (html: string, _scriptingOff: boolean) => parseDocumentNodes(html),
  },
});

function escapeText(value: string): string {
  return value.split("&").join("&amp;").split("<").join("&lt;").split(">").join("&gt;");
}

function childNodesForTraversal(node: FixtureNode): FixtureNode[] {
  if (node.nodeType === ELEMENT_NODE && node instanceof FixtureElement && node.content !== null) {
    return node.content.childNodes;
  }
  return node.childNodes;
}

function serialize(root: FixtureNode): string {
  const parts: string[] = [];
  const stack: Array<FixtureNode | string> = [root];
  while (stack.length > 0) {
    const item = stack.pop();
    if (item === undefined) continue;
    if (typeof item === "string") {
      parts.push(item);
      continue;
    }
    if (item.nodeType === COMMENT_NODE) {
      parts.push(`<!--${item.data}-->`);
      continue;
    }
    if (item.nodeType === TEXT_NODE) {
      parts.push(escapeText(item.data));
      continue;
    }
    if (item.nodeType === ELEMENT_NODE) {
      let open = `<${item.localName}`;
      for (const attribute of item.attributes) open += ` ${attribute.name}="${attribute.value}"`;
      parts.push(`${open}>`);
      const isVoid = item.namespaceURI === HTML_NS && VOID_ELEMENTS.has(item.localName);
      if (!isVoid) {
        stack.push(`</${item.localName}>`);
        const children = childNodesForTraversal(item);
        for (let child = children.length - 1; child >= 0; child--) stack.push(children[child]);
      }
      continue;
    }
    const children = childNodesForTraversal(item);
    for (let child = children.length - 1; child >= 0; child--) stack.push(children[child]);
  }
  return parts.join("");
}

function findElements(root: FixtureNode, localName: string): FixtureElement[] {
  const found: FixtureElement[] = [];
  const stack: FixtureNode[] = [];
  for (const child of childNodesForTraversal(root).slice().reverse()) stack.push(child);
  while (stack.length > 0) {
    const node = stack.pop();
    if (node === undefined) continue;
    if (node.nodeType === ELEMENT_NODE && node instanceof FixtureElement) {
      if (node.localName === localName) found.push(node);
    }
    const children = childNodesForTraversal(node);
    for (let child = children.length - 1; child >= 0; child--) stack.push(children[child]);
  }
  return found;
}

function attributeOf(element: FixtureElement, name: string): string | null {
  for (const attribute of element.attributes) {
    if (attribute.name === name) return attribute.value;
  }
  return null;
}

function hostWith(html: string, options?: unknown): FixtureElement {
  const host = new FixtureElement("div");
  host.setHTML(html, options);
  return host;
}

/** Serializes only the children, so a `setHTML` result reads as the sanitized fragment. */
function contentOf(node: FixtureNode): string {
  return node.childNodes.map((child) => serialize(child)).join("");
}

type ConfigElement = Exclude<Idl.SanitizerElementWithAttributes, string>;
type ConfigAttribute = Exclude<Idl.SanitizerAttribute, string>;

// `get()` is typed with the IDL unions (a name may be a plain string); the shim always emits the
// dictionary objects these assertions inspect.
function elementObjects(
  entries: Idl.SanitizerElementWithAttributes[] | undefined,
): ConfigElement[] {
  if (entries === undefined) return [];
  return entries.map((entry) => {
    if (typeof entry === "string") throw new Error(`expected an element object, got ${entry}`);
    return entry;
  });
}

function attributeObjects(entries: Idl.SanitizerAttribute[] | undefined): ConfigAttribute[] {
  if (entries === undefined) return [];
  return entries.map((entry) => {
    if (typeof entry === "string") throw new Error(`expected an attribute object, got ${entry}`);
    return entry;
  });
}

/** Constructs a `Sanitizer` from a dictionary the IDL types do not admit, for negative controls. */
function constructSanitizer(configuration: unknown): Sanitizer {
  const value: unknown = Reflect.construct(Sanitizer, [configuration]);
  if (!(value instanceof Sanitizer)) throw new TypeError("Sanitizer construction failed");
  return value;
}

// --- Navigation API: window.stop() abort ------------------------------------

describe("Navigation API: abortOngoing()", () => {
  it("aborts a pending precommit handler before commit", async () => {
    const env = navigationHost();
    const controller = createNavigation(env.host);
    const { navigation } = controller;
    const events: string[] = [];
    const signals: AbortSignal[] = [];

    navigation.onnavigate = (event) => {
      if (!(event instanceof NavigateEvent)) return;
      signals.push(event.signal);
      event.intercept({ precommitHandler: async () => {} });
    };
    navigation.onnavigateerror = () => events.push("navigateerror");
    navigation.onnavigatesuccess = () => events.push("navigatesuccess");

    const result = navigation.navigate("?ShouldNotCommit");
    expect(env.current()).toBe(START_URL);

    controller.abortOngoing();

    expect(await resultNames(result)).toEqual(["AbortError", "AbortError"]);
    expect(events).toEqual(["navigateerror"]);
    expect(signals[0].aborted).toBe(true);
    expect(navigation.currentEntry?.url).toBe(START_URL);
    expect(env.current()).toBe(START_URL);
    expect(navigation.transition).toBeNull();
  });

  it("aborts a pending precommit handler for a fragment navigation", async () => {
    const env = navigationHost();
    const controller = createNavigation(env.host);
    const { navigation } = controller;
    const errors: string[] = [];

    navigation.onnavigate = (event) => {
      if (event instanceof NavigateEvent) event.intercept({ precommitHandler: async () => {} });
    };
    navigation.onnavigateerror = () => errors.push("navigateerror");
    navigation.onnavigatesuccess = () => errors.push("navigatesuccess");

    const result = navigation.navigate("#ShouldCommit");
    controller.abortOngoing();

    expect(await resultNames(result)).toEqual(["AbortError", "AbortError"]);
    expect(errors).toEqual(["navigateerror"]);
    expect(navigation.currentEntry?.url).toBe(START_URL);
    expect(navigation.currentEntry?.url).not.toContain("#");
  });

  it("rejects the committed and finished promises with an AbortError DOMException", async () => {
    const env = navigationHost();
    const controller = createNavigation(env.host);
    const { navigation } = controller;
    const reasons: unknown[] = [];

    navigation.onnavigate = (event) => {
      if (event instanceof NavigateEvent) event.intercept({ precommitHandler: async () => {} });
    };

    const result = navigation.navigate("/pending");
    controller.abortOngoing();

    for (const promise of [result.committed, result.finished]) {
      try {
        await promise;
      } catch (error) {
        reasons.push(error);
      }
    }
    expect(reasons).toHaveLength(2);
    for (const reason of reasons) {
      expect(reason).toBeInstanceOf(DOMException);
      if (reason instanceof DOMException) expect(reason.name).toBe("AbortError");
    }
  });

  it("is a no-op when no navigation is ongoing (negative control)", () => {
    const env = navigationHost();
    const controller = createNavigation(env.host);
    const { navigation } = controller;
    let errors = 0;
    navigation.onnavigateerror = () => {
      errors += 1;
    };

    expect(() => controller.abortOngoing()).not.toThrow();
    expect(errors).toBe(0);
    expect(navigation.entries()).toHaveLength(1);
    expect(env.current()).toBe(START_URL);
  });

  it("aborts a navigation that is still running post-commit handlers", async () => {
    const env = navigationHost();
    const controller = createNavigation(env.host);
    const { navigation } = controller;
    let release: () => void = () => {};
    const pending = new Promise<void>((resolve) => {
      release = resolve;
    });
    const events: string[] = [];

    navigation.onnavigate = (event) => {
      if (event instanceof NavigateEvent) event.intercept({ handler: () => pending });
    };
    navigation.onnavigateerror = () => events.push("navigateerror");
    navigation.onnavigatesuccess = () => events.push("navigatesuccess");

    const result = navigation.navigate("/committed");
    await expect(result.committed).resolves.toBe(navigation.currentEntry);

    controller.abortOngoing();

    await expect(result.finished).rejects.toBeInstanceOf(DOMException);
    expect(events).toEqual(["navigateerror"]);
    expect(navigation.transition).toBeNull();
    release();
  });
});

// --- Navigation API: precommit redirects and addHandler ---------------------

describe("Navigation API: precommit redirect", () => {
  it("updates the transition and the committed entry after a redirect", async () => {
    const env = navigationHost();
    const { navigation } = createNavigation(env.host);
    const observed: string[] = [];

    navigation.onnavigate = (event) => {
      if (!(event instanceof NavigateEvent)) return;
      event.intercept({
        precommitHandler: (controller) => {
          const before = navigation.transition;
          if (before instanceof NavigationTransition) {
            observed.push(`before:${before.navigationType}:${before.to.url}`);
          }
          controller.redirect("/redirected", { history: "replace", state: { r: 1 } });
          const after = navigation.transition;
          if (after instanceof NavigationTransition) {
            observed.push(`after:${after.navigationType}:${after.to.url}`);
          }
        },
      });
    };

    const result = navigation.navigate("/original");
    const committed = await result.committed;
    await result.finished;

    expect(observed).toEqual([
      "before:push:https://example.com/original",
      "after:replace:https://example.com/redirected",
    ]);
    expect(committed.url).toBe("https://example.com/redirected");
    expect(committed.getState()).toEqual({ r: 1 });
    expect(navigation.currentEntry).toBe(committed);
    expect(navigation.transition).toBeNull();
  });

  it("throws InvalidStateError after commit and for traverse or reload", async () => {
    const env = navigationHost();
    const { navigation } = createNavigation(env.host);
    const controllers: Array<{ redirect: (url: string) => void }> = [];

    navigation.onnavigate = (event) => {
      if (!(event instanceof NavigateEvent)) return;
      event.intercept({
        precommitHandler: (controller) => {
          controllers.push(controller);
        },
      });
    };

    await navigation.navigate("#hash").finished;
    expect(errorName(() => controllers[0].redirect("/later"))).toBe("InvalidStateError");

    await navigation.reload().finished;
    expect(errorName(() => controllers[1].redirect("/later"))).toBe("InvalidStateError");

    await navigation.navigate("/one").finished;
    await navigation.navigate("/two").finished;
    await navigation.back().finished;
    expect(errorName(() => controllers[3].redirect("/later"))).toBe("InvalidStateError");
  });

  it("throws SecurityError and SyntaxError for bad redirect targets", async () => {
    const env = navigationHost();
    const { navigation } = createNavigation(env.host);
    const names: string[] = [];

    navigation.onnavigate = (event) => {
      if (!(event instanceof NavigateEvent)) return;
      event.intercept({
        precommitHandler: (controller) => {
          names.push(errorName(() => controller.redirect("https://other.example/")));
          names.push(errorName(() => controller.redirect("https://example.com\u0000mozilla.org")));
          names.push(errorName(() => controller.redirect("/ok", { history: "sideways" as never })));
          // A rejected redirect leaves the destination untouched, so a later valid one still works.
          controller.redirect("/ok");
        },
      });
    };

    await navigation.navigate("/start").finished;

    expect(names).toEqual(["SecurityError", "SyntaxError", "TypeError"]);
    expect(navigation.currentEntry?.url).toBe("https://example.com/ok");
  });

  it("addHandler throws after commit and runs the handler in order", async () => {
    const env = navigationHost();
    const { navigation } = createNavigation(env.host);
    const order: string[] = [];
    const controllers: Array<{ addHandler: (handler: () => void) => void }> = [];

    navigation.onnavigate = (event) => {
      if (!(event instanceof NavigateEvent)) return;
      event.intercept({
        precommitHandler: (controller) => {
          controllers.push(controller);
          controller.addHandler(() => {
            order.push("post-commit");
          });
        },
      });
    };
    navigation.oncurrententrychange = () => order.push("committed");

    await navigation.navigate("/with-handler").finished;

    expect(order).toEqual(["committed", "post-commit"]);
    expect(errorName(() => controllers[0].addHandler(() => {}))).toBe("InvalidStateError");
  });

  it("does not mutate the caller's sanitizer-style state across redirects", async () => {
    const env = navigationHost();
    const { navigation } = createNavigation(env.host);
    const state = { deep: { value: 1 } };

    navigation.onnavigate = (event) => {
      if (!(event instanceof NavigateEvent)) return;
      event.intercept({
        precommitHandler: (controller) => {
          controller.redirect("/cloned", { state });
        },
      });
    };

    const result = await navigation.navigate("/source").committed;
    state.deep.value = 2;
    expect(result.getState()).toEqual({ deep: { value: 1 } });
  });
});

// --- Navigation API: canIntercept guards ------------------------------------

describe("Navigation API: canIntercept", () => {
  it("does not intercept javascript: URLs", () => {
    const env = navigationHost();
    const { navigation } = createNavigation(env.host);
    const flags: boolean[] = [];
    navigation.onnavigate = (event) => {
      if (event instanceof NavigateEvent) flags.push(event.canIntercept);
    };

    navigation.navigate("javascript:void(0)");

    expect(flags).toEqual([false]);
  });

  it("does not intercept from an opaque origin", () => {
    const env = navigationHost("about:blank");
    const { navigation } = createNavigation(env.host);
    const flags: boolean[] = [];
    navigation.onnavigate = (event) => {
      if (event instanceof NavigateEvent) flags.push(event.canIntercept);
    };

    navigation.navigate("about:blank#fragment");
    navigation.navigate("data:text/html,hi");

    expect(flags).toEqual([false, false]);
  });

  it("intercepts a same-origin path navigation (negative control)", () => {
    const env = navigationHost();
    const { navigation } = createNavigation(env.host);
    const flags: boolean[] = [];
    navigation.onnavigate = (event) => {
      if (event instanceof NavigateEvent) flags.push(event.canIntercept);
    };

    navigation.navigate("/next");

    expect(flags).toEqual([true]);
  });
});

// --- Navigation API: entry disposal and the fragment hook -------------------

describe("Navigation API: disposal and hub hooks", () => {
  it("fires a hashChange navigate event for fragment mutations", async () => {
    const env = navigationHost();
    const controller = createNavigation(env.host);
    const { navigation } = controller;
    const seen: Array<{ hashChange: boolean; canIntercept: boolean; url: string }> = [];

    navigation.onnavigate = (event) => {
      if (!(event instanceof NavigateEvent)) return;
      seen.push({
        hashChange: event.hashChange,
        canIntercept: event.canIntercept,
        url: event.destination.url,
      });
      event.intercept({ handler: () => {} });
    };

    const result = controller.fireHashChangeNavigation?.("https://example.com/start#frag");
    expect(result).toBeDefined();
    if (result === undefined) return;
    await result.finished;

    expect(seen).toEqual([
      { hashChange: true, canIntercept: true, url: "https://example.com/start#frag" },
    ]);
    expect(navigation.currentEntry?.url).toBe("https://example.com/start#frag");
    expect(env.updates).toEqual([{ url: "https://example.com/start#frag", reason: "hash" }]);
  });
});

// --- Sanitizer API: exact-match names ---------------------------------------

describe("Sanitizer API: exact-match names", () => {
  it("keeps <dl> when the remove list uses different case", () => {
    const host = hostWith("<div><dl>test</dl></div>", {
      sanitizer: { removeElements: ["I", "DL"] },
    });
    expect(findElements(host, "dl")).toHaveLength(1);
    expect(contentOf(host)).toBe("<div><dl>test</dl></div>");
  });

  it("removes <dl> when the remove list matches exactly (negative control)", () => {
    const host = hostWith("<div><dl>test</dl></div>", {
      sanitizer: { removeElements: ["i", "dl"] },
    });
    expect(findElements(host, "dl")).toHaveLength(0);
    expect(contentOf(host)).toBe("<div></div>");
  });

  it("preserves the case of configured names in get()", () => {
    const config = new Sanitizer({ removeElements: ["DL"] }).get();
    expect(config.removeElements).toEqual([{ name: "DL", namespace: HTML_NS }]);
  });
});

// --- Sanitizer API: PR #254 boolean defaults --------------------------------

describe("Sanitizer API: boolean defaults", () => {
  it("defaults the parameter-less constructor to false everywhere", () => {
    for (const sanitizer of [
      new Sanitizer(),
      new Sanitizer(null),
      new Sanitizer(undefined),
      new Sanitizer("default"),
    ]) {
      const config = sanitizer.get();
      expect(config.comments).toBe(false);
      expect(config.dataAttributes).toBe(false);
      expect(config.javascriptURLs).toBe(false);
    }
  });

  it("defaults an empty dictionary to permissive booleans and empty blocklists", () => {
    const config = new Sanitizer({}).get();
    expect(config.comments).toBe(true);
    expect("dataAttributes" in config).toBe(false);
    expect(config.javascriptURLs).toBe(true);
    expect(config.elements).toBeUndefined();
    expect(config.removeElements).toEqual([]);
    expect(config.attributes).toBeUndefined();
    expect(config.removeAttributes).toEqual([]);
    expect(config.removeProcessingInstructions).toEqual([]);
  });

  it("defaults dataAttributes to true only in allowlist mode", () => {
    expect(new Sanitizer({ attributes: [] }).get().dataAttributes).toBe(true);
    expect(new Sanitizer({ attributes: [], dataAttributes: false }).get().dataAttributes).toBe(
      false,
    );
    expect("dataAttributes" in new Sanitizer({ removeAttributes: [] }).get()).toBe(false);
    expect(() => new Sanitizer({ dataAttributes: true })).toThrow(TypeError);
    expect(() => new Sanitizer({ removeAttributes: [], dataAttributes: true })).toThrow(TypeError);
  });

  it("treats javascriptURLs: undefined as defaulted and null as false", () => {
    expect(new Sanitizer({ javascriptURLs: undefined }).get().javascriptURLs).toBe(true);
    expect(constructSanitizer({ javascriptURLs: null }).get().javascriptURLs).toBe(false);
  });

  it("applies the safe defaults to setHTML but not setHTMLUnsafe", () => {
    expect(contentOf(hostWith("<!--c-->", { sanitizer: {} }))).toBe("");
    const unsafe = new FixtureElement("div");
    unsafe.appendHTMLUnsafe("<!--c-->", { sanitizer: {} });
    expect(contentOf(unsafe)).toBe("<!--c-->");
    expect(contentOf(hostWith("<!--c-->", { sanitizer: { comments: true } }))).toBe("<!--c-->");
  });

  it("keeps data-* in blocklist mode and strips it from an allowlist", () => {
    expect(contentOf(hostWith("<div data-x='1'></div>", { sanitizer: {} }))).toBe(
      '<div data-x="1"></div>',
    );
    expect(contentOf(hostWith("<div data-x='1'></div>", { sanitizer: { attributes: [] } }))).toBe(
      "<div></div>",
    );
    const unsafe = new FixtureElement("div");
    unsafe.appendHTMLUnsafe("<div data-x='1'></div>", { sanitizer: { attributes: [] } });
    expect(contentOf(unsafe)).toBe('<div data-x="1"></div>');
  });

  it("strips javascript: URLs from safe insertion and keeps them in unsafe insertion", () => {
    expect(
      contentOf(hostWith("<a href='javascript:1'></a>", { sanitizer: { javascriptURLs: true } })),
    ).toBe("<a></a>");
    const unsafe = new FixtureElement("div");
    unsafe.appendHTMLUnsafe("<a href='javascript:1'></a>", {
      sanitizer: { javascriptURLs: true },
    });
    expect(contentOf(unsafe)).toBe('<a href="javascript:1"></a>');
  });

  it("does not mutate a caller-supplied Sanitizer (negative control)", () => {
    const sanitizer = new Sanitizer({ javascriptURLs: true });
    hostWith("<a href='javascript:1'></a>", { sanitizer });
    expect(sanitizer.get().javascriptURLs).toBe(true);

    const comments = new Sanitizer({ comments: true });
    hostWith("<!--c-->", { sanitizer: comments });
    expect(comments.get().comments).toBe(true);
  });
});

// --- Sanitizer API: canonical get() shape and ordering ----------------------

describe("Sanitizer API: canonical get()", () => {
  it("gives an allowed element the canonical removeAttributes list", () => {
    expect(new Sanitizer({ elements: ["div"] }).get().elements).toEqual([
      { name: "div", namespace: HTML_NS, removeAttributes: [] },
    ]);
  });

  it("sorts elements, attributes, and processing instructions", () => {
    const config = new Sanitizer({
      elements: ["div", "a"],
      attributes: [
        { name: "_", namespace: "b" },
        { name: "_", namespace: null },
        { name: "_", namespace: "a" },
      ],
      processingInstructions: ["t2", "t1"],
    }).get();

    expect(elementObjects(config.elements).map((entry) => entry.name)).toEqual(["a", "div"]);
    expect(attributeObjects(config.attributes).map((entry) => entry.namespace)).toEqual([
      null,
      "a",
      "b",
    ]);
    expect(config.processingInstructions).toEqual([{ target: "t1" }, { target: "t2" }]);
  });

  it("sorts per-element attribute lists", () => {
    const config = new Sanitizer({
      elements: [{ name: "div", attributes: ["title", "abbr", "dir"] }],
    }).get();
    expect(elementObjects(config.elements)[0].attributes).toEqual([
      { name: "abbr", namespace: null },
      { name: "dir", namespace: null },
      { name: "title", namespace: null },
    ]);
  });

  it("sorts removeElements by namespace then name", () => {
    const config = new Sanitizer({
      removeElements: ["script", { name: "use", namespace: SVG_NS }, "base"],
    }).get();
    expect(config.removeElements).toEqual([
      { name: "base", namespace: HTML_NS },
      { name: "script", namespace: HTML_NS },
      { name: "use", namespace: SVG_NS },
    ]);
  });
});

// --- Sanitizer API: built-in safe baseline ----------------------------------

describe("Sanitizer API: built-in safe baseline", () => {
  it("removeUnsafe() yields exactly the eight baseline elements", () => {
    const sanitizer = new Sanitizer({});
    expect(sanitizer.removeUnsafe()).toBe(true);

    const config = sanitizer.get();
    expect(config.elements).toBeUndefined();
    expect(config.replaceWithChildrenElements).toBeUndefined();
    expect(config.attributes).toBeUndefined();
    expect(config.javascriptURLs).toBe(false);
    expect(config.removeElements).toEqual([
      { name: "base", namespace: HTML_NS },
      { name: "embed", namespace: HTML_NS },
      { name: "frame", namespace: HTML_NS },
      { name: "iframe", namespace: HTML_NS },
      { name: "object", namespace: HTML_NS },
      { name: "script", namespace: HTML_NS },
      { name: "script", namespace: SVG_NS },
      { name: "use", namespace: SVG_NS },
    ]);
    expect(config.removeAttributes?.length).toBeGreaterThan(0);
    for (const attribute of attributeObjects(config.removeAttributes)) {
      expect(attribute.name.startsWith("on")).toBe(true);
      expect(attribute.namespace).toBeNull();
    }
  });

  it("leaves the default allowlist untouched", () => {
    const before = new Sanitizer("default").get();
    const after = new Sanitizer("default");
    expect(after.removeUnsafe()).toBe(false);
    const config = after.get();
    expect(config.elements?.length).toBe(before.elements?.length);
    expect(config.attributes?.length).toBe(before.attributes?.length);
    expect("removeElements" in config).toBe(false);
    expect("removeAttributes" in config).toBe(false);
    expect(config.javascriptURLs).toBe(false);
  });

  it("keeps MathML <script> when it is explicitly allowed", () => {
    const host = hostWith("<math><script></script></math>", {
      sanitizer: {
        elements: [
          { name: "math", namespace: MATHML_NS },
          { name: "script", namespace: MATHML_NS },
        ],
      },
    });
    expect(contentOf(host)).toBe("<math><script></script></math>");
  });

  it("removes SVG <script> and <use> even when allowed (negative control)", () => {
    const script = hostWith("<svg><script></script></svg>", {
      sanitizer: {
        elements: [
          { name: "svg", namespace: SVG_NS },
          { name: "script", namespace: SVG_NS },
        ],
      },
    });
    expect(contentOf(script)).toBe("<svg></svg>");

    const use = hostWith("<svg><use></use></svg>", {
      sanitizer: {
        elements: [
          { name: "svg", namespace: SVG_NS },
          { name: "use", namespace: SVG_NS },
        ],
      },
    });
    expect(contentOf(use)).toBe("<svg></svg>");
  });

  it("keeps an HTML <use> element, which the baseline does not cover", () => {
    const host = hostWith("<use>text</use>", { sanitizer: { elements: ["use"] } });
    expect(contentOf(host)).toBe("<use>text</use>");
  });
});

// --- Sanitizer API: navigating URL attributes and the default configuration ---

describe("Sanitizer API: javascript: URLs", () => {
  it("strips javascript: from every built-in navigating URL attribute", () => {
    const probes: Array<{ html: string; check: (host: FixtureElement) => void }> = [
      {
        html: "<a href='javascript:alert(1)'></a>",
        check: (host) => expect(attributeOf(findElements(host, "a")[0], "href")).toBeNull(),
      },
      {
        html: "<area href='javascript:alert(1)'>",
        check: (host) => expect(attributeOf(findElements(host, "area")[0], "href")).toBeNull(),
      },
      {
        html: "<button formaction='javascript:alert(1)'></button>",
        check: (host) =>
          expect(attributeOf(findElements(host, "button")[0], "formaction")).toBeNull(),
      },
      {
        html: "<form action='javascript:alert(1)'></form>",
        check: (host) => expect(attributeOf(findElements(host, "form")[0], "action")).toBeNull(),
      },
      {
        html: "<input formaction='javascript:alert(1)'>",
        check: (host) =>
          expect(attributeOf(findElements(host, "input")[0], "formaction")).toBeNull(),
      },
      {
        html: "<svg><a href='javascript:alert(1)'></a></svg>",
        check: (host) => expect(attributeOf(findElements(host, "a")[0], "href")).toBeNull(),
      },
      {
        html: "<svg><a xlink:href='javascript:alert(1)'></a></svg>",
        check: (host) => expect(attributeOf(findElements(host, "a")[0], "xlink:href")).toBeNull(),
      },
      {
        html: "<math><a href='javascript:alert(1)'></a></math>",
        check: (host) => expect(attributeOf(findElements(host, "a")[0], "href")).toBeNull(),
      },
      {
        html: "<math><mrow href='javascript:alert(1)'></mrow></math>",
        check: (host) => expect(attributeOf(findElements(host, "mrow")[0], "href")).toBeNull(),
      },
    ];

    for (const probe of probes) {
      const host = hostWith(probe.html, { sanitizer: {} });
      probe.check(host);
    }
  });

  it("keeps javascript: on attributes outside the list (negative control)", () => {
    const host = hostWith("<div href='javascript:alert(1)'></div>", {
      sanitizer: { elements: [{ name: "div", attributes: ["href"] }] },
    });
    expect(attributeOf(findElements(host, "div")[0], "href")).toBe("javascript:alert(1)");

    const image = hostWith("<img src='javascript:alert(1)'>");
    expect(findElements(image, "img")).toHaveLength(0);
    const unsafeImage = new FixtureElement("div");
    unsafeImage.appendHTMLUnsafe("<img src='javascript:alert(1)'>", { sanitizer: {} });
    expect(attributeOf(findElements(unsafeImage, "img")[0], "src")).toBe("javascript:alert(1)");
  });

  it("strips an SVG animation attributeName that names an href", () => {
    for (const tag of ["animate", "animateTransform", "set"]) {
      const host = hostWith(`<svg><${tag} attributeName="href"></${tag}></svg>`, {
        sanitizer: {},
      });
      expect(attributeOf(findElements(host, tag)[0], "attributeName"), tag).toBeNull();
    }
    const motion = hostWith('<svg><animateMotion attributeName="href"></animateMotion></svg>', {
      sanitizer: {},
    });
    expect(attributeOf(findElements(motion, "animateMotion")[0], "attributeName")).toBe("href");
  });

  it("keeps safe URLs (negative control)", () => {
    const host = hostWith(
      "<a href='https://example.com'>a</a><a href='/relative'>b</a><a href='#anchor'>c</a>",
    );
    const links = findElements(host, "a");
    expect(attributeOf(links[0], "href")).toBe("https://example.com");
    expect(attributeOf(links[1], "href")).toBe("/relative");
    expect(attributeOf(links[2], "href")).toBe("#anchor");
  });
});

describe("Sanitizer API: default configuration", () => {
  it("matches the spec's element and attribute shape", () => {
    const config = new Sanitizer().get();
    const elements = elementObjects(config.elements);
    expect(elements).toHaveLength(122);
    expect(elements.filter((entry) => entry.namespace === HTML_NS)).toHaveLength(75);
    expect(elements.filter((entry) => entry.namespace === MATHML_NS)).toHaveLength(28);
    expect(elements.filter((entry) => entry.namespace === SVG_NS)).toHaveLength(19);
    for (const entry of elements) {
      expect(entry.attributes, entry.name).toBeDefined();
      expect(entry.removeAttributes, entry.name).toBeUndefined();
    }
    expect(config.processingInstructions).toEqual([]);
    expect(config.comments).toBe(false);
    expect(config.dataAttributes).toBe(false);
    expect(config.javascriptURLs).toBe(false);
  });

  it("lists the spec's global attributes without id, class, or style", () => {
    const attributes = attributeObjects(new Sanitizer().get().attributes);
    const names = attributes.map((entry) => entry.name);
    expect(names).toHaveLength(58);
    expect(names).toContain("dir");
    expect(names).toContain("lang");
    expect(names).toContain("title");
    expect(names).not.toContain("id");
    expect(names).not.toContain("class");
    expect(names).not.toContain("style");
    expect(names).toEqual(names.slice().sort());
  });

  it("keeps MathML markup the spec marks as default", () => {
    expect(contentOf(hostWith("<math><mo fence='true'>+</mo></math>"))).toBe(
      '<math><mo fence="true">+</mo></math>',
    );
    expect(contentOf(hostWith("<math><a href='https://example.com'>link</a></math>"))).toBe(
      '<math><a href="https://example.com">link</a></math>',
    );
  });

  it("drops elements the spec leaves out of the default configuration", () => {
    for (const html of ["<img src='x'>", "<button>go</button>", "<form></form>"]) {
      expect(contentOf(hostWith(html)), html).toBe("");
    }
  });
});

// --- Sanitizer API: modifiers -----------------------------------------------

describe("Sanitizer API: modifiers", () => {
  it("replaces per-element attribute lists instead of merging them", () => {
    const sanitizer = new Sanitizer({
      elements: [{ name: "div", attributes: ["href", "src"] }],
    });
    expect(sanitizer.allowElement({ name: "div", namespace: HTML_NS, attributes: ["class"] })).toBe(
      true,
    );
    expect(elementObjects(sanitizer.get().elements)[0].attributes).toEqual([
      { name: "class", namespace: null },
    ]);
  });

  it("subtracts the global lists from an allowed element's lists", () => {
    const sanitizer = new Sanitizer({ elements: [], attributes: ["id"] });
    expect(
      sanitizer.allowElement({
        name: "p",
        attributes: ["id", "dir"],
        removeAttributes: ["id", "lang"],
      }),
    ).toBe(true);
    expect(sanitizer.get().elements?.[0]).toEqual({
      name: "p",
      namespace: HTML_NS,
      attributes: [{ name: "dir", namespace: null }],
      removeAttributes: [{ name: "id", namespace: null }],
    });
  });

  it("reports no change when the entry already matches", () => {
    const sanitizer = new Sanitizer({ elements: ["p"] });
    expect(sanitizer.allowElement("p")).toBe(false);
    expect(sanitizer.allowElement({ name: "p", attributes: ["dir", "dir"] })).toBe(true);
    expect(sanitizer.get().elements?.[0]).toEqual({
      name: "p",
      namespace: HTML_NS,
      attributes: [{ name: "dir", namespace: null }],
    });
  });

  it("cannot express per-element lists in blocklist mode", () => {
    const sanitizer = new Sanitizer({
      removeElements: ["a"],
      replaceWithChildrenElements: ["b"],
    });
    expect(sanitizer.allowElement("span")).toBe(false);
    expect(sanitizer.allowElement({ name: "a", attributes: ["dir"] })).toBe(false);
    expect(sanitizer.allowElement({ name: "a", removeAttributes: [] })).toBe(true);
    expect(sanitizer.get().removeElements).toEqual([]);
    expect(sanitizer.get().replaceWithChildrenElements).toEqual([
      { name: "b", namespace: HTML_NS },
    ]);
  });

  it("removes elements from whichever list is active", () => {
    const sanitizer = new Sanitizer({ elements: ["p"], replaceWithChildrenElements: ["b"] });
    expect(sanitizer.removeElement("span")).toBe(false);
    expect(sanitizer.removeElement("b")).toBe(true);
    expect(sanitizer.removeElement("p")).toBe(true);
    expect(sanitizer.get().elements).toEqual([]);
    expect(sanitizer.get().replaceWithChildrenElements).toEqual([]);
  });

  it("refuses to replace non-replaceable elements", () => {
    const nonReplaceable = [
      { name: "html", namespace: HTML_NS },
      { name: "svg", namespace: SVG_NS },
      { name: "math", namespace: MATHML_NS },
    ];
    for (const element of nonReplaceable) {
      const sanitizer = new Sanitizer();
      expect(sanitizer.replaceElementWithChildren(element), element.name).toBe(false);
      expect(sanitizer.get().replaceWithChildrenElements).toBeUndefined();
    }
    expect(() => new Sanitizer({ replaceWithChildrenElements: ["html"] })).toThrow(TypeError);
    expect(
      () => new Sanitizer({ replaceWithChildrenElements: [{ name: "svg", namespace: SVG_NS }] }),
    ).toThrow(TypeError);
  });

  it("rejects duplicates in configuration lists", () => {
    expect(() => new Sanitizer({ elements: ["div", "div"] })).toThrow(TypeError);
    expect(() => new Sanitizer({ attributes: ["id", { name: "id" }] })).toThrow(TypeError);
    expect(() => new Sanitizer({ processingInstructions: ["t", "t"] })).toThrow(TypeError);
  });

  it("allows and removes global attributes in both modes", () => {
    const allowlist = new Sanitizer({ attributes: ["id"] });
    expect(allowlist.allowAttribute("id")).toBe(false);
    expect(allowlist.allowAttribute({ name: "id", namespace: "http://example.org/" })).toBe(true);
    expect(allowlist.removeAttribute("id")).toBe(true);
    expect(allowlist.get().attributes).toEqual([{ name: "id", namespace: "http://example.org/" }]);

    const blocklist = new Sanitizer({ removeAttributes: ["title"] });
    expect(blocklist.allowAttribute("id")).toBe(false);
    expect(blocklist.removeAttribute("title")).toBe(false);
    expect(blocklist.removeAttribute("id")).toBe(true);
    expect(blocklist.get().removeAttributes).toEqual([
      { name: "id", namespace: null },
      { name: "title", namespace: null },
    ]);
  });

  it("refuses a data attribute when dataAttributes is on", () => {
    const sanitizer = new Sanitizer({ attributes: [] });
    expect(sanitizer.setDataAttributes(true)).toBe(false);
    expect(sanitizer.allowAttribute("data-x")).toBe(false);
    expect(sanitizer.get().attributes).toEqual([]);
  });

  it("removes per-element entries alongside the global attribute", () => {
    const sanitizer = new Sanitizer({
      attributes: ["id", "title"],
      elements: [{ name: "div", attributes: ["class", "dir"], removeAttributes: ["title"] }],
    });
    expect(sanitizer.removeAttribute("dir")).toBe(true);
    expect(elementObjects(sanitizer.get().elements)[0].attributes).toEqual([
      { name: "class", namespace: null },
    ]);
    expect(sanitizer.removeAttribute("title")).toBe(true);
    expect(sanitizer.get().attributes).toEqual([{ name: "id", namespace: null }]);
    expect(elementObjects(sanitizer.get().elements)[0].removeAttributes).toEqual([]);
  });
});

// --- Hub wiring contract ----------------------------------------------------

describe("hub wiring contract", () => {
  it("installs the Sanitizer interface without changing the exported signatures", () => {
    expect(installed.Sanitizer).toBe(Sanitizer);
    expect(typeof Sanitizer.prototype.removeUnsafe).toBe("function");
    expect(new Sanitizer().get).toBeTypeOf("function");
  });

  it("keeps the history synchronization hooks working alongside abortOngoing", () => {
    const env = navigationHost();
    const controller = createNavigation(env.host);
    const pushed = controller.syncPush("https://example.com/one", { n: 1 });
    expect(controller.navigation.currentEntry).toBe(pushed);
    expect(pushed.getState()).toEqual({ n: 1 });
    const replaced = controller.syncReplace("https://example.com/two", { n: 2 });
    expect(replaced.key).toBe(pushed.key);
    expect(controller.syncTraverse(0)?.url).toBe(START_URL);
    expect(() => controller.abortOngoing()).not.toThrow();
  });
});

// A `KsErrorEvent` import keeps the navigateerror shape asserted above honest: the shim dispatches
// that class, and a future refactor that switched to a plain event would fail here.
describe("navigateerror event shape", () => {
  it("dispatches a KsErrorEvent carrying the abort reason", async () => {
    const env = navigationHost();
    const controller = createNavigation(env.host);
    const { navigation } = controller;
    const errors: KsErrorEvent[] = [];
    navigation.onnavigate = (event) => {
      if (event instanceof NavigateEvent) event.intercept({ precommitHandler: async () => {} });
    };
    navigation.onnavigateerror = (event) => {
      if (event instanceof KsErrorEvent) errors.push(event);
    };

    const result = navigation.navigate("/aborted");
    controller.abortOngoing();
    await resultNames(result);

    expect(errors).toHaveLength(1);
    expect(errors[0].error instanceof DOMException).toBe(true);
    expect(errors[0].message).toBe("Navigation was aborted.");
  });
});

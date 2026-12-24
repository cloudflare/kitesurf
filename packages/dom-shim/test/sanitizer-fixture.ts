// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// The sanitizer runs on a parsed tree, so its tests build one with this small in-memory fixture
// parser instead of the wasm DOM. The fixture implements only the members the sanitizer reads.
import { installSanitizerApi } from "../src/sanitizer.js";

export const HTML_NS = "http://www.w3.org/1999/xhtml";
export const SVG_NS = "http://www.w3.org/2000/svg";
export const MATHML_NS = "http://www.w3.org/1998/Math/MathML";
const XLINK_NS = "http://www.w3.org/1999/xlink";

export const ELEMENT_NODE = 1;
export const TEXT_NODE = 3;
export const PROCESSING_INSTRUCTION_NODE = 7;
export const COMMENT_NODE = 8;
const DOCUMENT_FRAGMENT_NODE = 11;

export type FixtureAttribute = {
  name: string;
  localName: string;
  namespaceURI: string | null;
  value: string;
};

export class FixtureNode {
  nodeType: number;
  localName: string;
  namespaceURI: string | null;
  data: string;
  target: string | null = null;
  parentNode: FixtureNode | null = null;
  childNodes: FixtureNode[] = [];
  attributes: FixtureAttribute[] = [];

  constructor(nodeType: number, localName: string, namespaceURI: string | null, data = "") {
    this.nodeType = nodeType;
    this.localName = localName;
    this.namespaceURI = namespaceURI;
    this.data = data;
  }

  get nextSibling(): FixtureNode | null {
    const siblings = this.parentNode?.childNodes ?? [];
    const index = siblings.indexOf(this);
    return index >= 0 ? (siblings[index + 1] ?? null) : null;
  }

  removeAttribute(name: string): void {
    this.attributes = this.attributes.filter((attribute) => attribute.name !== name);
  }

  remove(): void {
    this.parentNode?.removeChild(this);
  }

  removeChild(node: FixtureNode): FixtureNode {
    const index = this.childNodes.indexOf(node);
    if (index >= 0) this.childNodes.splice(index, 1);
    node.parentNode = null;
    return node;
  }

  insertBefore(node: FixtureNode, child: FixtureNode | null): FixtureNode {
    // Inserting a fragment moves its children, as the DOM does.
    if (node.nodeType === DOCUMENT_FRAGMENT_NODE) {
      for (const moved of node.childNodes.slice()) this.insertBefore(moved, child);
      return node;
    }
    node.parentNode?.removeChild(node);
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
    for (const node of nodes) this.appendChild(toNode(node));
  }

  append(...nodes: Array<FixtureNode | string>): void {
    for (const node of nodes) this.appendChild(toNode(node));
  }

  prepend(...nodes: Array<FixtureNode | string>): void {
    const first = this.childNodes[0] ?? null;
    for (const node of nodes) this.insertBefore(toNode(node), first);
  }
}

export class FixtureFragment extends FixtureNode {
  declare setHTML: (input: unknown, options?: unknown) => void;
  declare appendHTML: (input: unknown, options?: unknown) => void;
  declare static parseHTML: (html: unknown, options?: unknown) => FixtureFragment;
  declare static parseHTMLUnsafe: (html: unknown, options?: unknown) => FixtureFragment;

  constructor() {
    super(DOCUMENT_FRAGMENT_NODE, "", null);
  }
}

export class FixtureElement extends FixtureNode {
  content: FixtureFragment | null = null;

  declare setHTML: (input: unknown, options?: unknown) => void;
  declare appendHTML: (input: unknown, options?: unknown) => void;
  declare appendHTMLUnsafe: (input: unknown, options?: unknown) => void;
  declare prependHTML: (input: unknown, options?: unknown) => void;
  declare replaceWithHTML: (input: unknown, options?: unknown) => void;
  declare beforeHTML: (input: unknown, options?: unknown) => void;
  declare afterHTML: (input: unknown, options?: unknown) => void;
  declare streamHTML: (options?: unknown) => WritableStream<string>;
  declare streamAppendHTML: (options?: unknown) => WritableStream<string>;

  constructor(
    localName: string,
    namespaceURI: string = HTML_NS,
    attributes: FixtureAttribute[] = [],
  ) {
    super(ELEMENT_NODE, localName, namespaceURI);
    this.attributes = attributes;
    if (localName === "template" && namespaceURI === HTML_NS) this.content = new FixtureFragment();
  }
}

export class FixtureCharacterData extends FixtureNode {
  declare beforeHTML: (input: unknown, options?: unknown) => void;
  declare afterHTML: (input: unknown, options?: unknown) => void;
  declare replaceWithHTML: (input: unknown, options?: unknown) => void;
  declare streamBeforeHTML: (options?: unknown) => WritableStream<string>;

  constructor(nodeType: number, data: string) {
    super(nodeType, "", null, data);
  }
}

export class FixtureText extends FixtureCharacterData {
  constructor(data: string) {
    super(TEXT_NODE, data);
  }
}

function toNode(node: FixtureNode | string): FixtureNode {
  return typeof node === "string" ? new FixtureText(node) : node;
}

const VOID_ELEMENTS = new Set(
  "area base br col embed frame hr img input link meta param source track wbr".split(" "),
);

// The HTML parser adjusts these SVG attribute names back to camelCase in foreign content.
const SVG_ATTRIBUTE_CASE: Readonly<Record<string, string>> = { attributename: "attributeName" };

function isSpaceCode(code: number): boolean {
  return code === 0x20 || code === 0x09 || code === 0x0a || code === 0x0c || code === 0x0d;
}

const ATTRIBUTE_PATTERN = /([^\s=/>]+)(?:\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+)))?/g;

function parseAttributes(source: string, namespaceURI: string): FixtureAttribute[] {
  const attributes: FixtureAttribute[] = [];
  for (const match of source.matchAll(ATTRIBUTE_PATTERN)) {
    const rawName = match[1];
    const value = match[2] ?? match[3] ?? match[4] ?? "";
    if (rawName.startsWith("xlink:")) {
      const localName = rawName.slice("xlink:".length);
      attributes.push({ name: rawName, localName, namespaceURI: XLINK_NS, value });
      continue;
    }
    const localName =
      namespaceURI === HTML_NS
        ? rawName.toLowerCase()
        : (SVG_ATTRIBUTE_CASE[rawName.toLowerCase()] ?? rawName);
    attributes.push({ name: localName, localName, namespaceURI: null, value });
  }
  return attributes;
}

function insertionTarget(element: FixtureElement): FixtureNode {
  return element.content ?? element;
}

export function parseFragmentNodes(html: string): FixtureFragment {
  const root = new FixtureFragment();
  const stack: FixtureElement[] = [];
  let container: FixtureNode = root;
  let index = 0;
  const closeElement = (name: string): void => {
    for (let open = stack.length - 1; open >= 0; open--) {
      if (stack[open].localName !== name) continue;
      stack.length = open;
      container = stack.length > 0 ? insertionTarget(stack[stack.length - 1]) : root;
      return;
    }
  };

  while (index < html.length) {
    const lt = html.indexOf("<", index);
    if (lt < 0) {
      if (index < html.length) container.appendChild(new FixtureText(html.slice(index)));
      break;
    }
    if (lt > index) container.appendChild(new FixtureText(html.slice(index, lt)));
    if (html.startsWith("<!--", lt)) {
      const end = html.indexOf("-->", lt + 4);
      const data = html.slice(lt + 4, end < 0 ? html.length : end);
      container.appendChild(new FixtureCharacterData(COMMENT_NODE, data));
      index = end < 0 ? html.length : end + 3;
      continue;
    }
    if (html.startsWith("<?", lt)) {
      const end = html.indexOf("?>", lt + 2);
      const body = html.slice(lt + 2, end < 0 ? html.length : end);
      const space = body.indexOf(" ");
      const instruction = new FixtureCharacterData(
        PROCESSING_INSTRUCTION_NODE,
        space < 0 ? "" : body.slice(space + 1),
      );
      instruction.target = space < 0 ? body : body.slice(0, space);
      container.appendChild(instruction);
      index = end < 0 ? html.length : end + 2;
      continue;
    }
    if (html.startsWith("</", lt)) {
      const gt = html.indexOf(">", lt);
      closeElement(
        html
          .slice(lt + 2, gt < 0 ? html.length : gt)
          .trim()
          .toLowerCase(),
      );
      index = gt < 0 ? html.length : gt + 1;
      continue;
    }
    const gt = html.indexOf(">", lt + 1);
    const stop = gt < 0 ? html.length : gt;
    let tag = html.slice(lt + 1, stop);
    const selfClosing = tag.endsWith("/");
    if (selfClosing) tag = tag.slice(0, -1);
    let nameEnd = 0;
    while (nameEnd < tag.length && !isSpaceCode(tag.charCodeAt(nameEnd)) && tag[nameEnd] !== "/") {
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
      container = insertionTarget(element);
    }
  }
  return root;
}

// The operations are installed on the fixture prototypes at runtime; the `declare` members above
// give the tests their types without a cast.
const existingSetHTMLUnsafe = function setHTMLUnsafe(): void {};
const existingGetHTML = function getHTML(): string {
  return "";
};
for (const [name, value] of [
  ["setHTMLUnsafe", existingSetHTMLUnsafe],
  ["getHTML", existingGetHTML],
] as const) {
  Object.defineProperty(FixtureElement.prototype, name, {
    value,
    writable: true,
    enumerable: true,
    configurable: true,
  });
}

export const installed = installSanitizerApi({
  Element: FixtureElement,
  Document: FixtureFragment,
  DocumentImpl: FixtureFragment,
  ShadowRoot: FixtureFragment,
  CharacterData: FixtureCharacterData,
  hooks: {
    parseFragment: (_context: unknown, html: string, _scriptingOff: boolean) =>
      parseFragmentNodes(html),
    parseDocument: (html: string, _scriptingOff: boolean) => parseFragmentNodes(html),
  },
});

export { existingGetHTML, existingSetHTMLUnsafe };

function escapeText(value: string): string {
  return value.split("&").join("&amp;").split("<").join("&lt;").split(">").join("&gt;");
}

function childNodesForTraversal(node: FixtureNode): FixtureNode[] {
  if (node.nodeType === ELEMENT_NODE && node instanceof FixtureElement && node.content !== null) {
    return node.content.childNodes;
  }
  return node.childNodes;
}

function serializeChildren(node: FixtureNode): string {
  return childNodesForTraversal(node).map(serialize).join("");
}

export function serialize(node: FixtureNode): string {
  if (node.nodeType === TEXT_NODE) return escapeText(node.data);
  if (node.nodeType === COMMENT_NODE) return `<!--${node.data}-->`;
  if (node.nodeType === PROCESSING_INSTRUCTION_NODE) {
    return `<?${node.target ?? ""} ${node.data}?>`;
  }
  if (node.nodeType !== ELEMENT_NODE || !(node instanceof FixtureElement)) {
    return serializeChildren(node);
  }
  const attributes = node.attributes.map((a) => ` ${a.name}="${a.value}"`).join("");
  const open = `<${node.localName}${attributes}>`;
  if (node.namespaceURI === HTML_NS && VOID_ELEMENTS.has(node.localName)) return open;
  return `${open}${serializeChildren(node)}</${node.localName}>`;
}

export function findElements(root: FixtureNode, localName: string): FixtureElement[] {
  const found: FixtureElement[] = [];
  const stack: FixtureNode[] = [...childNodesForTraversal(root)].reverse();
  while (stack.length > 0) {
    const node = stack.pop();
    if (node === undefined) continue;
    if (node.nodeType === ELEMENT_NODE && node instanceof FixtureElement) {
      if (node.localName === localName) found.push(node);
    }
    for (const child of [...childNodesForTraversal(node)].reverse()) stack.push(child);
  }
  return found;
}

export function attributeOf(element: FixtureElement, name: string): string | null {
  return element.attributes.find((attribute) => attribute.name === name)?.value ?? null;
}

/** Serializes only the children, so a `setHTML` result reads as the sanitized fragment. */
export function contentOf(node: FixtureNode): string {
  return serializeChildren(node);
}

export function hostWith(html: string, options?: unknown): FixtureElement {
  const host = new FixtureElement("div");
  host.setHTML(html, options);
  return host;
}

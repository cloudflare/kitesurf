// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// XMLSerializer. The core writes the live tree; a parser-owned XML document
// keeps its logical namespaces in the wrappers (the wasm tree is an HTML tree),
// so it is written here. Doctype, CDATA, processing instruction and leaf nodes
// are written here for both.

import {
  ATTRIBUTE_NODE,
  CDATA_SECTION_NODE,
  COMMENT_NODE,
  DOCTYPE_NODE,
  DOCUMENT_FRAGMENT_NODE,
  DOCUMENT_NODE,
  ELEMENT_NODE,
  HTML_NS,
  PROCESSING_INSTRUCTION_NODE,
  TEXT_NODE,
} from "./constants.js";
import type * as Idl from "./idl/types.generated.js";
import { attrNs, parsedHandle, parsedHandleXml, weakSetContains } from "./registries.js";
import { parsedAttrs } from "./node-base.js";
import { getParsedAttrNamespaces, XML_VOID_ELEMENTS } from "./parser.js";
import { XML_NS, XMLNS_NS } from "./util/validation.js";
import { dom } from "./state.js";

interface SerializableNode {
  nodeType: number;
  _id?: number;
  childNodes?: ArrayLike<SerializableNode | null>;
  data?: string;
  value?: string;
  target?: string;
  name?: string;
  publicId?: string;
  systemId?: string;
  namespaceURI?: string | null;
  prefix?: string | null;
  localName?: string;
  tagName?: string;
  documentElement?: SerializableNode | null;
  doctype?: SerializableNode | null;
}

const NOT_A_NODE =
  "Failed to execute 'serializeToString' on 'XMLSerializer': parameter 1 is not of type 'Node'.";

function isNode(value: unknown): value is SerializableNode {
  return (
    typeof value === "object" &&
    value !== null &&
    "nodeType" in value &&
    typeof value.nodeType === "number"
  );
}

function escapeText(text: string): string {
  return text.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;");
}

function escapeAttr(text: string): string {
  return text
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;")
    .replace(/\t/g, "&#9;")
    .replace(/\n/g, "&#10;")
    .replace(/\r/g, "&#13;");
}

function doctype(node: SerializableNode): string {
  let out = `<!DOCTYPE ${node.name ?? ""}`;
  if (node.publicId) out += ` PUBLIC "${node.publicId}"`;
  else if (node.systemId) out += " SYSTEM";
  if (node.systemId) out += ` "${node.systemId}"`;
  return `${out}>`;
}

// The core keeps an attribute set with setAttributeNS under one stored name, so the parts of each
// go with the call: element id, stored name, prefix, local name and namespace, one per line.
function scriptedNames(): string {
  let out = "";
  for (const [elementId, attributes] of attrNs) {
    for (const [stored, info] of attributes) {
      if (info.parsed || !info.ns) continue;
      const fields = [String(elementId), stored, info.prefix ?? "", info.localName, info.ns];
      if (fields.some((field) => /[\t\n]/.test(field))) continue;
      out += `${fields.join("\t")}\n`;
    }
  }
  return out;
}

interface XmlState {
  // Each prefix in scope with its namespace, innermost last; "" is the default
  // namespace and "" as a value means no namespace.
  bindings: Array<[string, string]>;
  nextPrefix: number;
}

function xmlBinding(state: XmlState, prefix: string): string | undefined {
  for (let i = state.bindings.length - 1; i >= 0; i--) {
    const entry = state.bindings[i]!;
    if (entry[0] === prefix) return entry[1];
  }
  return undefined;
}

function xmlPrefixFor(state: XmlState, ns: string): string | null {
  // Walk innermost-first. A prefix may be declared again for another namespace
  // without hiding an earlier declaration of the same prefix for `ns`, which is
  // what the WPT nearest-declared-prefix case expects.
  for (let i = state.bindings.length - 1; i >= 0; i--) {
    const entry = state.bindings[i]!;
    const prefix = entry[0];
    if (prefix === "" || prefix === "xmlns") continue;
    if (entry[1] === ns) return prefix;
  }
  return null;
}

function xmlDeclare(state: XmlState, prefix: string, ns: string): void {
  state.bindings.push([prefix, ns]);
}

function xmlGeneratePrefix(state: XmlState, ns: string): string {
  // The algorithm always generates ns1, ns2, ... even when the element already
  // declares that name; the duplicate declaration is what the WPT expects.
  const prefix = `ns${state.nextPrefix}`;
  state.nextPrefix += 1;
  xmlDeclare(state, prefix, ns);
  return prefix;
}

function isParsedXml(node: SerializableNode): boolean {
  const handle = parsedHandle(node);
  return handle !== undefined && weakSetContains(parsedHandleXml, handle);
}

interface ParsedAttribute {
  name: string;
  value: string;
}

function parsedAttributeList(node: SerializableNode): ParsedAttribute[] {
  const handle = parsedHandle(node);
  const id = node._id;
  if (!handle || typeof id !== "number") return [];
  try {
    return parsedAttrs(handle, id);
  } catch {
    return [];
  }
}

function parsedChildList(node: SerializableNode): SerializableNode[] {
  const children = node.childNodes;
  if (!children) return [];
  const out: SerializableNode[] = [];
  for (let i = 0; i < children.length; i++) {
    const child = children[i];
    if (child) out.push(child);
  }
  return out;
}

// Write an element of a parser-owned XML document from the wrapper's logical
// namespaces: the element's namespace comes from the wrapper, and the
// declarations are chosen against the names already in scope.
// https://w3c.github.io/DOM-Parsing/#dfn-serializing-an-element-node
function serializeParsedXmlElement(node: SerializableNode, state: XmlState): string {
  // "" is the no-namespace binding throughout, matching the binding stack.
  const ns =
    typeof node.namespaceURI === "string" && node.namespaceURI !== "" ? node.namespaceURI : "";
  const local = node.localName || node.tagName || node.name || "";
  // An empty prefix is no prefix; it must never produce ":local" or "xmlns:".
  const explicitPrefix = typeof node.prefix === "string" && node.prefix !== "" ? node.prefix : null;
  const attributes = parsedAttributeList(node);
  const handle = parsedHandle(node);
  const namespaceInfo =
    handle && typeof node._id === "number" ? getParsedAttrNamespaces(handle, node._id) : undefined;
  const saved = state.bindings.length;

  // Prefix declarations on this element are in scope for its own name and for
  // its attributes, so bind them before choosing either. "xmlns:" with an empty
  // prefix is malformed input, but it still means the default declaration.
  let ownDefault: ParsedAttribute | null = null;
  let hasLocalPrefix = false;
  for (const attr of attributes) {
    if (attr.name === "xmlns" || attr.name === "xmlns:") {
      ownDefault = attr;
      continue;
    }
    if (attr.name.startsWith("xmlns:")) {
      const prefix = attr.name.slice(6);
      if (prefix !== "" && prefix !== "xmlns") {
        hasLocalPrefix = true;
        xmlDeclare(state, prefix, attr.value === "" ? "" : attr.value);
      }
    }
  }

  const inheritedDefault = xmlBinding(state, "") ?? "";
  let outPrefix: string | null = null;
  let prefixDeclared = false;
  if (ns === XML_NS) {
    outPrefix = "xml";
  } else if (ns !== "") {
    if (inheritedDefault === ns) {
      outPrefix = null;
    } else if (explicitPrefix !== null) {
      // Keep the element's own prefix. If it is not bound to this namespace in
      // scope, redeclare it here rather than inventing an nsN prefix.
      outPrefix = explicitPrefix;
      if (xmlBinding(state, explicitPrefix) !== ns) {
        xmlDeclare(state, explicitPrefix, ns);
        prefixDeclared = true;
      }
    } else {
      outPrefix = xmlPrefixFor(state, ns);
    }
  }

  let out = "<";
  if (outPrefix !== null && outPrefix !== "") out += `${outPrefix}:`;
  out += local;
  if (prefixDeclared && outPrefix !== null && outPrefix !== "") {
    out += ` xmlns:${outPrefix}="${escapeAttr(ns)}"`;
  }

  // A default declaration is written right after the name. It is dropped when
  // it repeats the inherited namespace, unless the element also declares
  // prefixes: the WPT keeps the explicit no-namespace context in that case,
  // while a bare redundant declaration (`<root><child xmlns=""/></root>`) is dropped.
  const redundantDefault = ownDefault !== null && inheritedDefault === ns && !hasLocalPrefix;
  let defaultEmitted = false;
  if (!redundantDefault && ownDefault) {
    const valueNs = ownDefault.value === "" ? "" : ownDefault.value;
    if (valueNs === ns) {
      out += ` xmlns="${escapeAttr(ownDefault.value)}"`;
      xmlDeclare(state, "", valueNs);
      defaultEmitted = true;
    }
  }
  if (
    !defaultEmitted &&
    !redundantDefault &&
    ns !== XML_NS &&
    outPrefix === null &&
    inheritedDefault !== ns
  ) {
    out += ` xmlns="${escapeAttr(ns)}"`;
    xmlDeclare(state, "", ns);
  }

  for (const attr of attributes) {
    if (attr.name === "xmlns" || attr.name === "xmlns:") continue;
    if (attr.name.startsWith("xmlns:")) {
      out += ` ${attr.name}="${escapeAttr(attr.value)}"`;
      continue;
    }
    const info = namespaceInfo?.get(attr.name);
    if (info && info.ns !== null && info.ns !== XMLNS_NS) {
      let prefix: string;
      let declared = false;
      if (info.ns === XML_NS) {
        prefix = "xml";
      } else if (
        info.prefix !== null &&
        info.prefix !== "" &&
        info.prefix !== "xmlns" &&
        xmlBinding(state, info.prefix) === info.ns
      ) {
        prefix = info.prefix;
      } else {
        const existing = xmlPrefixFor(state, info.ns);
        if (existing !== null) {
          prefix = existing;
        } else {
          prefix = xmlGeneratePrefix(state, info.ns);
          declared = true;
        }
      }
      if (declared) out += ` xmlns:${prefix}="${escapeAttr(info.ns)}"`;
      out += ` ${prefix}:${info.localName}="${escapeAttr(attr.value)}"`;
      continue;
    }
    out += ` ${attr.name}="${escapeAttr(attr.value)}"`;
  }

  const children = parsedChildList(node);
  if (children.length === 0) {
    if (ns === HTML_NS) {
      if (XML_VOID_ELEMENTS.has(local.toLowerCase())) {
        out += " />";
      } else {
        out += "></";
        if (outPrefix !== null && outPrefix !== "") out += `${outPrefix}:`;
        out += `${local}>`;
      }
    } else {
      out += "/>";
    }
  } else {
    out += ">";
    for (const child of children) out += serializeParsedXmlNode(child, state);
    out += "</";
    if (outPrefix !== null && outPrefix !== "") out += `${outPrefix}:`;
    out += `${local}>`;
  }
  state.bindings.length = saved;
  return out;
}

function serializeParsedXmlNode(node: SerializableNode, state: XmlState): string {
  switch (node.nodeType) {
    case ELEMENT_NODE:
      return serializeParsedXmlElement(node, state);
    case ATTRIBUTE_NODE:
      return node.value ?? "";
    case TEXT_NODE:
      return escapeText(node.data ?? "");
    case CDATA_SECTION_NODE:
      return `<![CDATA[${node.data ?? ""}]]>`;
    case PROCESSING_INSTRUCTION_NODE:
      return `<?${node.target ?? ""} ${node.data ?? ""}?>`;
    case COMMENT_NODE:
      return `<!--${node.data ?? ""}-->`;
    case DOCTYPE_NODE:
      return doctype(node);
    case DOCUMENT_NODE: {
      // An XML document's root is the source root, not the HTML parser's
      // wrapper around it.
      let out = "";
      const docType = node.doctype;
      if (docType) out += doctype(docType);
      const root = node.documentElement;
      if (root) out += serializeParsedXmlNode(root, state);
      return out;
    }
    case DOCUMENT_FRAGMENT_NODE:
      return parsedChildList(node)
        .map((child) => serializeParsedXmlNode(child, state))
        .join("");
    default:
      return "";
  }
}

function serialize(node: SerializableNode, scripted: string): string {
  if (isParsedXml(node)) {
    return serializeParsedXmlNode(node, { bindings: [["xml", XML_NS]], nextPrefix: 1 });
  }
  switch (node.nodeType) {
    case ELEMENT_NODE: {
      if (typeof node._id !== "number") throw new TypeError(NOT_A_NODE);
      // A DOMParser document has its own tree and handle, and the scripted names refer to the
      // page's tree, so it is serialized without them.
      const parsed = parsedHandle(node);
      return parsed ? parsed.serializeXml(node._id, "") : dom.serializeXml(node._id, scripted);
    }
    case ATTRIBUTE_NODE:
      return node.value ?? "";
    case TEXT_NODE:
      return escapeText(node.data ?? "");
    case CDATA_SECTION_NODE:
      return `<![CDATA[${node.data ?? ""}]]>`;
    case PROCESSING_INSTRUCTION_NODE:
      return `<?${node.target ?? ""} ${node.data ?? ""}?>`;
    case COMMENT_NODE:
      return `<!--${node.data ?? ""}-->`;
    case DOCTYPE_NODE:
      return doctype(node);
    case DOCUMENT_NODE:
    case DOCUMENT_FRAGMENT_NODE: {
      let out = "";
      const children = node.childNodes;
      if (children) {
        for (let i = 0; i < children.length; i++) {
          const child = children[i];
          if (child) out += serialize(child, scripted);
        }
      }
      return out;
    }
    default:
      return "";
  }
}

class XMLSerializer implements Idl.XMLSerializer {
  serializeToString(root: Idl.Node): string {
    if (!isNode(root)) throw new TypeError(NOT_A_NODE);
    return serialize(root, scriptedNames());
  }
}

export { XMLSerializer };

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Defines HTML element interfaces whose members are installed by other element modules.

import type { WrapperInfo } from "../node-base.js";
import type * as Idl from "../idl/types.generated.js";
import { HTML_NS } from "../constants.js";
import { pageUrl } from "../state.js";
import { parseUrlForNode } from "../text-encoding.js";
import { elementAttributes, sameCollection, type Element } from "./element.js";
import {
  HTMLElement,
  InternalElementCtorToken,
  checkInternalConstruct,
  customizedBuiltinElement,
  defineHTMLClass,
} from "./html-element.js";

const MAX_DESCENDANT_NODES = 100_000;

function descendantsByTag(root: Element, tag: string): Element[] {
  const out: Element[] = [];
  const stack = Array.from(root.children)
    .filter((el): el is Element => el !== null)
    .reverse();
  let visited = 0;
  while (stack.length > 0 && visited < MAX_DESCENDANT_NODES) {
    const el = stack.pop();
    if (!el) continue;
    visited += 1;
    if (el.namespaceURI === HTML_NS && el.localName === tag) out.push(el);
    for (let i = el.children.length - 1; i >= 0 && stack.length < MAX_DESCENDANT_NODES; i--) {
      const child = el.children[i];
      if (child) stack.push(child);
    }
  }
  return out;
}

const optionsCollections = new WeakMap<object, Idl.HTMLCollection>();
const areasCollections = new WeakMap<object, Idl.HTMLCollection>();

function customizedElement(
  cls: { readonly prototype: object },
  newTarget: Function,
  token: symbol | undefined,
): HTMLElement | null {
  if (token === InternalElementCtorToken || newTarget === cls) return null;
  return customizedBuiltinElement(cls, newTarget);
}

class HTMLDataListElement extends HTMLElement implements Idl.HTMLDataListElement {
  constructor(nodeId: number, info: WrapperInfo, token?: symbol) {
    const element = customizedElement(HTMLDataListElement, new.target, token);
    if (element) return element as HTMLDataListElement;
    super(nodeId, info);
    checkInternalConstruct(token, "HTMLDataListElement");
  }
  get options(): Idl.HTMLCollection {
    return sameCollection(optionsCollections, this, () => descendantsByTag(this, "option"));
  }
}

interface HTMLAnchorElement extends Pick<
  Idl.HTMLAnchorElement,
  Exclude<keyof Idl.HTMLAnchorElement, keyof HTMLElement>
> {
  get relList(): Idl.HTMLAnchorElement["relList"];
}
class HTMLAnchorElement extends HTMLElement implements Idl.HTMLAnchorElement {
  constructor(nodeId: number, info: WrapperInfo, token?: symbol) {
    const element = customizedElement(HTMLAnchorElement, new.target, token);
    if (element) return element as HTMLAnchorElement;
    super(nodeId, info);
    checkInternalConstruct(token, "HTMLAnchorElement");
  }
  override toString(): string {
    return this.href;
  }
  get text(): string {
    return this.textContent ?? "";
  }
  set text(value: string) {
    this.textContent = String(value);
  }
}

const HTMLUnknownElement = defineHTMLClass("HTMLUnknownElement");

interface HTMLAreaElement extends Pick<
  Idl.HTMLAreaElement,
  Exclude<keyof Idl.HTMLAreaElement, keyof HTMLElement>
> {
  charset: string;
  rev: string;
  get relList(): Idl.HTMLAreaElement["relList"];
}
class HTMLAreaElement extends HTMLElement implements Idl.HTMLAreaElement {
  constructor(nodeId: number, info: WrapperInfo, token?: symbol) {
    const element = customizedElement(HTMLAreaElement, new.target, token);
    if (element) return element as HTMLAreaElement;
    super(nodeId, info);
    checkInternalConstruct(token, "HTMLAreaElement");
  }
  override toString(): string {
    return this.href;
  }
}

const HTMLPictureElement = defineHTMLClass("HTMLPictureElement");
const HTMLSourceElement = defineHTMLClass("HTMLSourceElement");
const HTMLDivElement = defineHTMLClass("HTMLDivElement");
const HTMLSpanElement = defineHTMLClass("HTMLSpanElement");
const HTMLParagraphElement = defineHTMLClass("HTMLParagraphElement");
const HTMLHeadingElement = defineHTMLClass("HTMLHeadingElement");
const HTMLBodyElement = defineHTMLClass("HTMLBodyElement");
const HTMLHtmlElement = defineHTMLClass("HTMLHtmlElement");
const HTMLHeadElement = defineHTMLClass("HTMLHeadElement");
const HTMLTitleElement = defineHTMLClass("HTMLTitleElement");
const HTMLScriptElement = defineHTMLClass("HTMLScriptElement");
const HTMLLinkElement = defineHTMLClass("HTMLLinkElement");
const HTMLMetaElement = defineHTMLClass("HTMLMetaElement");
const HTMLStyleElement = defineHTMLClass("HTMLStyleElement");

interface HTMLBaseElement extends Pick<Idl.HTMLBaseElement, "target"> {}
class HTMLBaseElement extends HTMLElement implements Idl.HTMLBaseElement {
  constructor(nodeId: number, info: WrapperInfo, token?: symbol) {
    const element = customizedElement(HTMLBaseElement, new.target, token);
    if (element) return element as HTMLBaseElement;
    super(nodeId, info);
    checkInternalConstruct(token, "HTMLBaseElement");
  }
  override get href(): string {
    const raw = elementAttributes.get.call(this, "href");
    const docUrl = this.ownerDocument?.URL || pageUrl || "";
    if (raw == null) return docUrl;
    try {
      return parseUrlForNode(this, raw, docUrl || undefined).toString();
    } catch {
      return raw;
    }
  }
  override set href(value: string) {
    elementAttributes.set.call(this, "href", String(value));
  }
}

const HTMLBRElement = defineHTMLClass("HTMLBRElement");
const HTMLHRElement = defineHTMLClass("HTMLHRElement");
const HTMLPreElement = defineHTMLClass("HTMLPreElement");
const HTMLQuoteElement = defineHTMLClass("HTMLQuoteElement");
const HTMLUListElement = defineHTMLClass("HTMLUListElement");
const HTMLOListElement = defineHTMLClass("HTMLOListElement");
const HTMLLIElement = defineHTMLClass("HTMLLIElement");
const HTMLDListElement = defineHTMLClass("HTMLDListElement");
const HTMLMenuElement = defineHTMLClass("HTMLMenuElement");
const HTMLTableCaptionElement = defineHTMLClass("HTMLTableCaptionElement");
const HTMLTableColElement = defineHTMLClass("HTMLTableColElement");
const HTMLTemplateElement = defineHTMLClass("HTMLTemplateElement");
const HTMLTimeElement = defineHTMLClass("HTMLTimeElement");
const HTMLDetailsElement = defineHTMLClass("HTMLDetailsElement");
const HTMLDialogElement = defineHTMLClass("HTMLDialogElement");
const HTMLModElement = defineHTMLClass("HTMLModElement"); // <ins>, <del>
const HTMLDataElement = defineHTMLClass("HTMLDataElement");

interface HTMLMapElement extends Pick<Idl.HTMLMapElement, "name"> {}
class HTMLMapElement extends HTMLElement implements Idl.HTMLMapElement {
  constructor(nodeId: number, info: WrapperInfo, token?: symbol) {
    const element = customizedElement(HTMLMapElement, new.target, token);
    if (element) return element as HTMLMapElement;
    super(nodeId, info);
    checkInternalConstruct(token, "HTMLMapElement");
  }
  get areas(): Idl.HTMLCollection {
    return sameCollection(areasCollections, this, () => descendantsByTag(this, "area"));
  }
}

const HTMLTrackElement = defineHTMLClass("HTMLTrackElement");
const HTMLParamElement = defineHTMLClass("HTMLParamElement");
const HTMLDirectoryElement = defineHTMLClass("HTMLDirectoryElement");
const HTMLFontElement = defineHTMLClass("HTMLFontElement");
const HTMLFrameElement = defineHTMLClass("HTMLFrameElement");
const HTMLFrameSetElement = defineHTMLClass("HTMLFrameSetElement");
const HTMLMarqueeElement = defineHTMLClass("HTMLMarqueeElement");

export {
  HTMLAnchorElement,
  HTMLAreaElement,
  HTMLBRElement,
  HTMLBaseElement,
  HTMLBodyElement,
  HTMLDListElement,
  HTMLDataElement,
  HTMLDataListElement,
  HTMLDetailsElement,
  HTMLDialogElement,
  HTMLDirectoryElement,
  HTMLDivElement,
  HTMLFontElement,
  HTMLFrameElement,
  HTMLFrameSetElement,
  HTMLHRElement,
  HTMLHeadElement,
  HTMLHeadingElement,
  HTMLHtmlElement,
  HTMLLIElement,
  HTMLLinkElement,
  HTMLMapElement,
  HTMLMarqueeElement,
  HTMLMenuElement,
  HTMLMetaElement,
  HTMLModElement,
  HTMLOListElement,
  HTMLParagraphElement,
  HTMLParamElement,
  HTMLPictureElement,
  HTMLPreElement,
  HTMLQuoteElement,
  HTMLScriptElement,
  HTMLSourceElement,
  HTMLSpanElement,
  HTMLStyleElement,
  HTMLTableCaptionElement,
  HTMLTableColElement,
  HTMLTemplateElement,
  HTMLTimeElement,
  HTMLTitleElement,
  HTMLTrackElement,
  HTMLUListElement,
  HTMLUnknownElement,
};

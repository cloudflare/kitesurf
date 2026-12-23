// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, it } from "vitest";
import {
  DOCUMENT_FRAGMENT_NODE,
  DOCUMENT_NODE,
  ELEMENT_NODE,
  HTML_NS,
  SVG_NS,
  TEXT_NODE,
} from "../src/constants.js";
import type { Element } from "../src/element/index.js";
import { KNOWN_HTML_ELEMENT_TAGS, resolveElementClass } from "../src/element/resolve.js";
import { KNOWN_SVG_ELEMENT_TAGS } from "../src/element/svg.js";
import { buildDocument } from "../src/index.js";
import { cache, elemNs, formBehindProxy, fragmentIds } from "../src/registries.js";
import { elementFor, nodeFor } from "../src/state.js";
import { FakeDom } from "./fake-dom.js";

const CORE_IDENTITY_TAG_TABLE =
  "a,abbr,acronym,address,area,article,aside,audio,b,base,basefont,bdi,bdo,big,blockquote,body,br,button,canvas,caption,center,cite,code,col,colgroup,data,datalist,dd,del,details,dfn,dialog,dir,div,dl,dt,em,embed,fieldset,figcaption,figure,font,footer,form,frame,frameset,h1,h2,h3,h4,h5,h6,head,header,hgroup,hr,html,i,iframe,img,input,ins,kbd,label,legend,li,link,listing,main,map,mark,marquee,menu,meta,meter,nav,nobr,noembed,noframes,noscript,object,ol,optgroup,option,output,p,param,picture,plaintext,pre,progress,q,rb,rp,rt,rtc,ruby,s,samp,script,search,section,select,slot,small,source,span,strike,strong,style,sub,summary,sup,table,tbody,td,template,textarea,tfoot,th,thead,time,title,tr,track,tt,u,ul,var,video,wbr,xmp|a,circle,clipPath,defs,desc,ellipse,foreignObject,g,image,line,linearGradient,marker,mask,path,pattern,polygon,polyline,radialGradient,rect,script,stop,style,svg,switch,symbol,text,textPath,title,tspan,use,view";

const [CORE_HTML_TAGS, CORE_SVG_TAGS] = CORE_IDENTITY_TAG_TABLE.split("|").map((part) =>
  part.split(","),
);
const SHARED_SVG_TAGS = new Set(["a", "script", "style", "title"]);

class CodedFakeDom extends FakeDom {
  nodeIdentityCalls = 0;
  nodeIdentityCodeCalls = 0;
  textContentCalls = 0;
  private readonly svgIds = new Set<number>();
  private readonly busyIds = new Set<number>();

  identityTagTable(): string {
    return CORE_IDENTITY_TAG_TABLE;
  }

  override createElementNS(ns: string, name: string): number {
    const id = super.createElement(name);
    if (ns === SVG_NS) this.svgIds.add(id);
    return id;
  }

  override nodeIdentity(id: number): ReturnType<FakeDom["nodeIdentity"]> {
    this.nodeIdentityCalls++;
    return super.nodeIdentity(id);
  }

  override textContent(id: number): string {
    this.textContentCalls++;
    return super.textContent(id);
  }

  markBusy(id: number): void {
    this.busyIds.add(id);
  }

  nodeIdentityCode(id: number): number {
    this.nodeIdentityCodeCalls++;
    if (this.busyIds.has(id)) return -2;
    const node = this.nodes[id];
    if (!node) return -1;
    if (node.nodeType === DOCUMENT_NODE) return -5;
    if (node.nodeType === TEXT_NODE) return -3;
    if (node.nodeType === DOCUMENT_FRAGMENT_NODE) {
      return this.shadowHostId(id) >= 0 ? -4 : 0;
    }
    if (node.nodeType !== ELEMENT_NODE) return 0;
    if (this.svgIds.has(id)) {
      const idx = CORE_SVG_TAGS.indexOf(node.localName);
      return idx < 0 ? 0 : CORE_HTML_TAGS.length + idx + 1;
    }
    const idx = CORE_HTML_TAGS.indexOf(node.localName);
    return idx < 0 ? 0 : idx + 1;
  }
}

function openPage(dom: CodedFakeDom): void {
  // oxlint-disable-next-line kitesurf/no-chained-type-assertions -- partial DomHandle fixture.
  const handle = dom as unknown as Parameters<typeof buildDocument>[0];
  buildDocument(handle, { pageUrl: "https://example.test/", initialCookieString: "" });
}

it("table covers every tag in resolve.ts and svg.ts with none missing", () => {
  const parts = CORE_IDENTITY_TAG_TABLE.split("|");
  const htmlTags = parts[0].split(",");
  const svgTags = parts[1].split(",");
  expect(htmlTags).toEqual(KNOWN_HTML_ELEMENT_TAGS);
  expect(svgTags).toEqual(KNOWN_SVG_ELEMENT_TAGS);
});

it("every tag in the table wraps to the class resolve.ts and svg.ts give without calling nodeIdentity", () => {
  const page = new CodedFakeDom();
  openPage(page);

  const htmlIds = new Map<string, number>();
  const htmlElements = new Map<string, Element>();
  const svgIds = new Map<string, number>();
  const svgElements = new Map<string, Element>();

  for (const tag of CORE_HTML_TAGS) {
    const id = page.createElement(tag);
    htmlIds.set(tag, id);
    const element = elementFor(id);
    if (!element) throw new Error(`no element for ${tag}`);
    htmlElements.set(tag, element);
  }
  for (const tag of CORE_SVG_TAGS) {
    const id = page.createElementNS(SVG_NS, tag);
    svgIds.set(tag, id);
    const element = elementFor(id);
    if (!element) throw new Error(`no element for ${tag}`);
    svgElements.set(tag, element);
  }

  expect(page.nodeIdentityCalls).toBe(0);
  expect(page.nodeIdentityCodeCalls).toBe(163);

  for (const tag of CORE_HTML_TAGS) {
    const element = htmlElements.get(tag);
    if (!element) throw new Error(`no element for ${tag}`);
    expect(Object.getPrototypeOf(element)).toBe(resolveElementClass(tag, HTML_NS).prototype);
    expect(element.localName).toBe(tag);
    expect(element.tagName).toBe(tag.toUpperCase());
    expect(element.namespaceURI).toBe(HTML_NS);
    if (tag === "form") expect(formBehindProxy(element)).not.toBe(element);
  }
  for (const tag of CORE_SVG_TAGS) {
    const element = svgElements.get(tag);
    if (!element) throw new Error(`no element for ${tag}`);
    const markupNs = SHARED_SVG_TAGS.has(tag) ? HTML_NS : SVG_NS;
    expect(Object.getPrototypeOf(element)).toBe(resolveElementClass(tag, markupNs).prototype);
    expect(element.localName).toBe(tag);
    expect(element.tagName).toBe(tag);
    expect(element.namespaceURI).toBe(SVG_NS);
  }

  const select = htmlElements.get("select");
  const selectId = htmlIds.get("select");
  if (!select || selectId === undefined) throw new Error("no select element");
  const optionId = page.createElement("option");
  page.appendChildNode(selectId, optionId);
  expect(Reflect.get(select, "0")).toBe(elementFor(optionId));
});

it("handles text, shadow root, document, fragmentIds, elemNs, fallbacks, missing, and busy", () => {
  const page = new CodedFakeDom();
  openPage(page);

  const textId = page.createTextNode("hi");
  const text = nodeFor(textId);
  expect(page.nodeIdentityCalls).toBe(0);
  expect(page.textContentCalls).toBe(1);
  expect(text?.nodeType).toBe(TEXT_NODE);
  expect(text?.data).toBe("hi");

  const hostId = page.createElement("div");
  const shadowId = page.attachShadow(hostId);
  const shadow = nodeFor(shadowId);
  expect(page.nodeIdentityCalls).toBe(0);
  expect(shadow?.nodeType).toBe(DOCUMENT_FRAGMENT_NODE);

  cache.delete(page.documentNodeId());
  const documentNode = nodeFor(page.documentNodeId());
  expect(page.nodeIdentityCalls).toBe(0);
  expect(documentNode?.nodeType).toBe(DOCUMENT_NODE);

  const fragmentId = page.createElement("div");
  fragmentIds.add(fragmentId);
  const fragment = nodeFor(fragmentId);
  expect(page.nodeIdentityCalls).toBe(0);
  expect(fragment?.nodeType).toBe(DOCUMENT_FRAGMENT_NODE);

  const customNs = "http://example.test/ns";
  const nsId = page.createElement("div");
  elemNs.set(nsId, { qname: "div", ns: customNs });
  const nsElement = elementFor(nsId);
  expect(page.nodeIdentityCalls).toBe(0);
  if (!nsElement) throw new Error("no namespaced element");
  expect(Object.getPrototypeOf(nsElement)).toBe(resolveElementClass("div", customNs).prototype);
  expect(Object.getPrototypeOf(nsElement)).not.toBe(resolveElementClass("div", HTML_NS).prototype);

  const identityBeforeFallback = page.nodeIdentityCalls;
  const customId = page.createElement("x-card");
  const custom = nodeFor(customId);
  expect(custom).not.toBeNull();
  expect(page.nodeIdentityCalls).toBe(identityBeforeFallback + 1);
  const commentId = page.createComment("note");
  const comment = nodeFor(commentId);
  expect(comment).not.toBeNull();
  expect(page.nodeIdentityCalls).toBe(identityBeforeFallback + 2);

  const identityBeforeMiss = page.nodeIdentityCalls;
  expect(nodeFor(999_999)).toBeNull();
  const busyId = page.createElement("span");
  page.markBusy(busyId);
  expect(nodeFor(busyId)).toBeNull();
  expect(page.nodeIdentityCalls).toBe(identityBeforeMiss);
});

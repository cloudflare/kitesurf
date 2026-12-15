// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { afterEach, expect, it, vi } from "vitest";
import { DOMParser } from "../src/parser.js";

// The wasm handle is unavailable in this suite, so a stand-in parses a tag-only subset and
// answers nodeInfo/querySelectorAll. It throws on any selector but `*`, which proves the
// qualified name never reaches the selector parser.
const fake = vi.hoisted(() => {
  interface FakeNode {
    nodeType: number;
    nodeName: string;
    localName: string;
    nodeValue: string;
    attributes: string[];
    parent: number;
    children: number[];
  }

  const TAG_RE = /<(\/?)([^\s/>]+)([^>]*?)(\/?)>/g;
  const ATTR_RE = /([^\s=/>]+)\s*=\s*"([^"]*)"/g;

  class FakeHandle {
    nodes: FakeNode[] = [];
    constructor(markup = "") {
      this.nodes.push(this.node(9, "#document", "#document"));
      // A prefixed tag is the XML fixture; everything else gets HTML casing.
      const isXml = /<\/?[^\s/>]+:/.test(markup);
      const stack = [0];
      TAG_RE.lastIndex = 0;
      let match: RegExpExecArray | null;
      while ((match = TAG_RE.exec(markup)) !== null) {
        if (match[1] === "/") {
          stack.pop();
          continue;
        }
        const written = match[2];
        const local = isXml ? written : written.toLowerCase();
        const nodeName = isXml ? written : local.toUpperCase();
        const parent = stack[stack.length - 1];
        const id = this.nodes.length;
        this.nodes.push(this.node(1, nodeName, local));
        this.nodes[id].parent = parent;
        this.nodes[id].attributes = this.parseAttrs(match[3]);
        this.nodes[parent].children.push(id);
        if (match[4] !== "/") stack.push(id);
      }
    }
    parseAttrs(text: string): string[] {
      const out: string[] = [];
      ATTR_RE.lastIndex = 0;
      let match: RegExpExecArray | null;
      while ((match = ATTR_RE.exec(text)) !== null) out.push(match[1], match[2]);
      return out;
    }
    elementName(id: number): [string, string, string] {
      const name = this.nodes[id]?.nodeName ?? "";
      const colon = name.indexOf(":");
      return colon < 0 ? ["", "", name] : ["", name.slice(0, colon), name.slice(colon + 1)];
    }
    node(nodeType: number, nodeName: string, localName: string): FakeNode {
      return {
        nodeType,
        nodeName,
        localName,
        nodeValue: "",
        attributes: [],
        parent: -1,
        children: [],
      };
    }
    documentNodeId(): number {
      return 0;
    }
    nodeInfo(id: number): FakeNode | null {
      return this.nodes[id] ?? null;
    }
    childIds(id: number): number[] {
      return this.nodes[id]?.children ?? [];
    }
    parentId(id: number): number {
      return this.nodes[id]?.parent ?? -1;
    }
    querySelectorAll(selector: string): number[] {
      if (selector !== "*") throw new Error("unexpected selector: " + selector);
      return this.elementDescendants(0);
    }
    querySelectorAllInSubtree(id: number, selector: string): number[] {
      if (selector !== "*") throw new Error("unexpected selector: " + selector);
      return this.elementDescendants(id);
    }
    elementDescendants(rootId: number): number[] {
      const out: number[] = [];
      const visit = (id: number) => {
        for (const child of this.nodes[id]?.children ?? []) {
          if (this.nodes[child]?.nodeType === 1) out.push(child);
          visit(child);
        }
      };
      visit(rootId);
      return out;
    }
  }
  return {
    FakeHandle,
    dom: new FakeHandle(),
    xmlCalls: [] as string[],
    xmlBaseUrls: [] as string[],
    opts: {
      pageUrl: "https://example.test/",
      initialCookieString: "",
      getCurrentUrl: () => "https://example.test/",
      parseXml: undefined as undefined | ((input: string, baseUrl: string) => unknown),
    },
  };
});

vi.mock("../src/state.js", async (original) => ({
  ...(await original<typeof import("../src/state.js")>()),
  dom: fake.dom,
  opts: fake.opts,
}));

const XMP =
  '<x:xmpmeta xmlns:Container="http://ns.google.com/photos/1.0/container/">' +
  "<Container:Directory><Container:Item/></Container:Directory></x:xmpmeta>";

it("matches a qualified XML name without the selector parser", () => {
  const doc = new DOMParser().parseFromString(XMP, "application/xml");
  const dirs = doc.getElementsByTagName("Container:Directory");
  expect(dirs.length).toBe(1);
  expect(dirs[0]?.tagName).toBe("Container:Directory");
});

it("returns an empty list for a missing qualified XML name", () => {
  const doc = new DOMParser().parseFromString(XMP, "application/xml");
  expect(doc.getElementsByTagName("Container:Missing").length).toBe(0);
});

it("matches a qualified name on a parsed element's descendants", () => {
  const doc = new DOMParser().parseFromString(XMP, "application/xml");
  const root = doc.documentElement;
  expect(root).not.toBeNull();
  const items = root?.getElementsByTagName("Container:Item") ?? [];
  expect(items.length).toBe(1);
  expect(items[0]?.tagName).toBe("Container:Item");
});

it("matches every element for *", () => {
  const doc = new DOMParser().parseFromString(XMP, "application/xml");
  const names = doc.getElementsByTagName("*").map((el) => el?.tagName);
  expect(names).toEqual(["x:xmpmeta", "Container:Directory", "Container:Item"]);
});

it("matches HTML names ASCII case-insensitively", () => {
  const doc = new DOMParser().parseFromString("<DIV><span/></DIV>", "text/html");
  const divs = doc.getElementsByTagName("div");
  expect(divs.length).toBe(1);
  expect(divs[0]?.tagName).toBe("DIV");
});

// The XMP block UltraHDRLoader reads: names and attribute names must survive verbatim.
const XMP_METADATA =
  '<x:xmpmeta xmlns:x="adobe:ns:meta/">' +
  '<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">' +
  '<rdf:Description rdf:about="" hdrgm:Version="1.0"' +
  ' xmlns:hdrgm="http://ns.adobe.com/hdr-gain-map/1.0/"/>' +
  "</rdf:RDF></x:xmpmeta>";

function useXmlParser(fail = false): void {
  fake.opts.parseXml = (input: string, baseUrl: string) => {
    fake.xmlCalls.push(input);
    fake.xmlBaseUrls.push(baseUrl);
    if (fail) return null;
    return {
      handle: new fake.FakeHandle(input),
      encoding: "UTF-8",
      doctype: null,
      exactNames: true,
    };
  };
}

afterEach(() => {
  fake.opts.parseXml = undefined;
  fake.xmlCalls.length = 0;
  fake.xmlBaseUrls.length = 0;
});

it("keeps exact XML names when a parser is supplied", () => {
  useXmlParser();
  const doc = new DOMParser().parseFromString(XMP_METADATA, "text/xml");
  expect(fake.xmlCalls).toEqual([XMP_METADATA]);
  expect(fake.xmlBaseUrls).toEqual(["https://example.test/"]);
  expect(doc.documentElement?.tagName).toBe("x:xmpmeta");
  const descriptions = doc.getElementsByTagName("rdf:Description");
  expect(descriptions.length).toBe(1);
  expect(descriptions[0]?.getAttribute("hdrgm:Version")).toBe("1.0");
  expect(descriptions[0]?.getAttribute("rdf:about")).toBe("");
});

it("returns a parsererror document for malformed XML", () => {
  useXmlParser(true);
  const doc = new DOMParser().parseFromString("<x:xmpmeta>", "text/xml");
  expect(fake.xmlCalls.length).toBe(1);
  expect(doc.getElementsByTagName("parsererror").length).toBe(1);
});

it("never calls the XML parser for text/html", () => {
  useXmlParser();
  const doc = new DOMParser().parseFromString("<div></div>", "text/html");
  expect(fake.xmlCalls).toEqual([]);
  expect(doc.getElementsByTagName("div").length).toBe(1);
});

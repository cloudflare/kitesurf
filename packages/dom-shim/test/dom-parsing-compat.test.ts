// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { describe, expect, it, vi } from "vitest";
import { coerceWriteMarkup } from "../src/dom-parsing-compat.js";
import { XMLDocument } from "../src/document.js";
import type { DomHandle } from "../../core/pkg/kitesurf_core";
import { DOMParser, PARSERERROR_NS, setXmlParser, type CoreXmlDocument } from "../src/parser.js";

const fake = vi.hoisted(() => ({ dom: null as { constructor: unknown } | null }));

vi.mock("../src/state.js", async (original) => ({
  ...(await original<typeof import("../src/state.js")>()),
  get dom() {
    return fake.dom;
  },
}));

class FakeHandle {
  readonly message: string;
  constructor(html: string, _baseUrl = "") {
    const match = /<parsererror[^>]*>([^<]*)<\/parsererror>/.exec(html);
    this.message = match?.[1] ?? "";
  }
  documentNodeId(): number {
    return 0;
  }
  nodeInfo(id: number): {
    nodeType: number;
    nodeName: string;
    localName: string;
    nodeValue: string;
    attributes?: string[];
  } | null {
    if (id === 0) {
      return { nodeType: 9, nodeName: "#document", localName: "", nodeValue: "" };
    }
    if (id === 1) {
      return {
        nodeType: 1,
        nodeName: "parsererror",
        localName: "parsererror",
        nodeValue: "",
        attributes: ["xmlns", PARSERERROR_NS],
      };
    }
    return null;
  }
  childIds(id: number): number[] {
    return id === 0 ? [1] : [];
  }
  parentId(id: number): number {
    return id === 1 ? 0 : -1;
  }
  querySelectorAll(selector: string): number[] {
    return selector === "parsererror" ? [1] : [];
  }
  querySelector(selector: string): number {
    return this.querySelectorAll(selector)[0] ?? -1;
  }
  textContent(id: number): string {
    return id === 1 ? this.message : "";
  }
}

fake.dom = { constructor: FakeHandle };

function coreDocument(doctypeName?: string): CoreXmlDocument {
  return {
    encoding: "UTF-8",
    exactNames: true,
    doctypeName,
    doctypePublicId: "",
    doctypeSystemId: "",
    // oxlint-disable-next-line kitesurf/no-chained-type-assertions -- minimal DomHandle fixture.
    intoHandle: () => new FakeHandle("") as unknown as DomHandle,
  };
}

describe("DOMParser XML documents", () => {
  it("passes UTF-8 bytes and charset to the core parser and wraps its result", () => {
    const calls: Array<{ bytes: Uint8Array; charset: string; baseUrl: string }> = [];
    const input = "\uFEFF<a>\uD83C</a>";
    setXmlParser((bytes, charset, baseUrl) => {
      calls.push({ bytes, charset, baseUrl });
      return coreDocument("a");
    });
    const document = new DOMParser().parseFromString(input, "image/svg+xml");
    expect(calls).toHaveLength(1);
    expect(calls[0]?.charset).toBe("utf-8");
    expect(
      new TextDecoder("utf-8", { fatal: false, ignoreBOM: true }).decode(calls[0]?.bytes),
    ).toBe("\uFEFF<a>\uFFFD</a>");
    expect(document.URL).toBe(calls[0]?.baseUrl);
    expect(document.contentType).toBe("image/svg+xml");
    expect(document.characterSet).toBe("UTF-8");
    expect(document.doctype?.name).toBe("a");
    expect(document).not.toBeInstanceOf(XMLDocument);
  });

  it("accepts all four XML types and rejects unsupported types", () => {
    setXmlParser(() => coreDocument());
    for (const type of [
      "text/xml",
      "application/xml",
      "application/xhtml+xml",
      "image/svg+xml",
    ] as const) {
      const document = new DOMParser().parseFromString("<a/>", type);
      expect(document.contentType).toBe(type);
    }
    expect(() =>
      Reflect.apply(DOMParser.prototype.parseFromString, new DOMParser(), ["<a/>", "bogus"]),
    ).toThrow(TypeError);
    expect(() =>
      Reflect.apply(DOMParser.prototype.parseFromString, new DOMParser(), ["<a/>"]),
    ).toThrow(TypeError);
  });

  it("builds a fixed parsererror document when the core returns nothing", () => {
    setXmlParser(() => null);
    const document = new DOMParser().parseFromString("<a>", "text/xml");
    expect(document.contentType).toBe("text/xml");
    const root = document.documentElement;
    expect(root?.namespaceURI).toBe(PARSERERROR_NS);
    expect(root?.localName).toBe("parsererror");
    expect(root?.textContent).toBe("Failed to parse XML document");
    expect(document.getElementsByTagName("parsererror").length).toBe(1);
  });
});

describe("coerceWriteMarkup", () => {
  it("stringifies every argument and appends a newline for writeln", () => {
    expect(coerceWriteMarkup([null])).toBe("null");
    expect(coerceWriteMarkup([undefined])).toBe("undefined");
    expect(coerceWriteMarkup(["a", null, "b"])).toBe("anullb");
    expect(coerceWriteMarkup([1, 2])).toBe("12");
    expect(coerceWriteMarkup([null], true)).toBe("null\n");
    expect(coerceWriteMarkup([], true)).toBe("\n");
    expect(coerceWriteMarkup([])).toBe("");
  });
});

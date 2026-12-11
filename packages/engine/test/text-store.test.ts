// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { deflateSync, inflateSync } from "node:zlib";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { compressText, decompressText, isCompressedText, setTextCodec } from "../src/text-store.ts";
import {
  ensureTargetDom,
  MAX_RETAINED_FALLBACK_HTML_CHARS,
  releaseFallbackHtml,
  setDomFactory,
} from "../src/cdp/dom-release.ts";
import { debuggerDomain, makeCompiledScriptMeta } from "../src/cdp/debugger.ts";
import { NetworkEventTracker, isolateRetainedBodyBytesTotal } from "../src/cdp/network-events.ts";
import type { DispatchCtx } from "../src/cdp/dispatch.ts";
import type { TargetState } from "../src/cdp/types.ts";
import type { DomHandle } from "../src/wasm.ts";

const nodeZlibCodec = {
  compress(text: string): Uint8Array {
    return new Uint8Array(deflateSync(Buffer.from(text, "utf8")));
  },
  decompress(bytes: Uint8Array, maxUtf8Bytes: number): string {
    const out = inflateSync(bytes, { maxOutputLength: maxUtf8Bytes });
    return out.toString("utf8");
  },
};

const trackers: NetworkEventTracker[] = [];

beforeEach(() => {
  setTextCodec(nodeZlibCodec);
});

afterEach(() => {
  setTextCodec(null);
  while (trackers.length > 0) {
    trackers.pop()?.dispose();
  }
  expect(isolateRetainedBodyBytesTotal()).toBe(0);
});

describe("text-store compression", () => {
  it("compresses compressible text above threshold and roundtrips unicode", () => {
    const sample = "<section>café 日本語 🚀</section>".repeat(1000);
    const compressed = compressText(sample, 1024);
    expect(compressed).not.toBeNull();
    expect(compressed!.bytes.byteLength).toBeLessThan(sample.length);
    expect(decompressText(compressed!)).toBe(sample);
  });

  it("preserves a leading UTF-8 BOM without stripping it", () => {
    const bomText = "\uFEFF<!doctype html>" + "<div>hello</div>".repeat(1200);
    const compressed = compressText(bomText, 1024);
    expect(compressed).not.toBeNull();
    expect(decompressText(compressed!)).toBe(bomText);
  });

  it("skips strings below threshold, lone surrogates, and incompressible inputs", () => {
    expect(compressText("short", 1024)).toBeNull();

    const loneHigh = "a".repeat(20_000) + "\uD800" + "b".repeat(20_000);
    expect(compressText(loneHigh, 1024)).toBeNull();

    const loneLow = "a".repeat(20_000) + "\uDC00" + "b".repeat(20_000);
    expect(compressText(loneLow, 1024)).toBeNull();

    setTextCodec({
      compress: (text) => new Uint8Array(text.length + 10),
      decompress: () => "",
    });
    expect(compressText("x".repeat(2048), 1024)).toBeNull();
  });
});

describe("fallback HTML compression", () => {
  it("compresses retained fallback HTML and rehydrates exact source on demand", () => {
    const html = "<!doctype html><div>hello world</div>".repeat(1500);
    const target = {
      targetId: "t1",
      url: "https://example.test/page",
      html,
      dom: null,
      fallbackHtmlReleased: false,
    } as TargetState;

    releaseFallbackHtml(target);
    expect(isCompressedText(target.html)).toBe(true);
    if (!isCompressedText(target.html)) throw new Error("expected compressed fallback HTML");
    expect(target.html.bytes.byteLength).toBeLessThan(html.length);
    expect(target.fallbackHtmlReleased).toBe(false);

    let rehydratedHtml = "";
    const fakeDom = {} as DomHandle;
    setDomFactory((input) => {
      rehydratedHtml = input;
      return fakeDom;
    });

    expect(ensureTargetDom(target)).toBe(fakeDom);
    expect(rehydratedHtml).toBe(html);
  });

  it("still releases documents larger than MAX_RETAINED_FALLBACK_HTML_CHARS", () => {
    const target = {
      html: "x".repeat(MAX_RETAINED_FALLBACK_HTML_CHARS + 1),
      fallbackHtmlReleased: false,
    } as TargetState;
    releaseFallbackHtml(target);
    expect(target.html).toBe("");
    expect(target.fallbackHtmlReleased).toBe(true);
  });
});

describe("compiled script metadata and source compression", () => {
  it("matches split('\\n') line and endColumn counts across edge cases", () => {
    for (const sample of ["", "single", "trailing\n", "a\nb\ncde", "\n\n", "a\r\nb\r\nc"]) {
      const lines = sample.split("\n");
      const meta = makeCompiledScriptMeta("s1", sample, "https://example.test/a.js");
      expect(meta.endLine).toBe(lines.length - 1);
      expect(meta.endColumn).toBe(lines[lines.length - 1]?.length ?? 0);
    }
  });

  it("compresses large script sources and decompresses in Debugger.getScriptSource", async () => {
    const source = "function f(x) { return x + 1; }\n".repeat(2000);
    const meta = makeCompiledScriptMeta("bundle:classic-regular", source, "/__ks_test.js", {
      source,
    });
    expect(meta.source !== undefined && isCompressedText(meta.source)).toBe(true);
    if (meta.source === undefined || !isCompressedText(meta.source)) {
      throw new Error("expected compressed script source");
    }
    expect(meta.source.bytes.byteLength).toBeLessThan(source.length);

    const target = {
      targetId: "t1",
      type: "page",
      compiledScripts: [meta],
    } as TargetState;
    const ctx = {
      browser: { targets: new Map([["t1", target]]) },
    } as DispatchCtx;

    const reply = await debuggerDomain.run(ctx, {
      id: 1,
      method: "Debugger.getScriptSource",
      params: { scriptId: "bundle:classic-regular" },
    });
    expect(reply).toEqual({ scriptSource: source });
  });
});

describe("NetworkEventTracker response body compression", () => {
  it("compresses large text response bodies and skips base64 bodies", () => {
    const tracker = new NetworkEventTracker(() => {}, "conn-zlib");
    tracker.setEnabled(undefined, true);
    trackers.push(tracker);

    const textBody = '{"item":"value","count":42}\n'.repeat(1000);
    const textId = tracker.beginRequest({
      url: "https://example.test/data.json",
      method: "GET",
      headers: {},
      type: "XHR",
      initiator: { type: "other" },
      loaderId: "L1",
      frameId: "F1",
    });
    tracker.completeRequest(textId, {
      url: "https://example.test/data.json",
      status: 200,
      statusText: "OK",
      headers: {},
      mimeType: "application/json",
      bodyLength: textBody.length,
      body: textBody,
      bodyBase64Encoded: false,
    });

    const compressedCharge = tracker.retainedBodyBytes();
    expect(compressedCharge).toBeGreaterThan(0);
    expect(compressedCharge).toBeLessThan(textBody.length);
    expect(tracker.getResponseBody(textId)).toEqual({
      body: textBody,
      base64Encoded: false,
    });

    const b64Body = "A".repeat(16 * 1024);
    const b64Id = tracker.beginRequest({
      url: "https://example.test/img.png",
      method: "GET",
      headers: {},
      type: "Image",
      initiator: { type: "other" },
      loaderId: "L1",
      frameId: "F1",
    });
    tracker.completeRequest(b64Id, {
      url: "https://example.test/img.png",
      status: 200,
      statusText: "OK",
      headers: {},
      mimeType: "image/png",
      bodyLength: b64Body.length,
      body: b64Body,
      bodyBase64Encoded: true,
    });

    expect(tracker.retainedBodyBytes()).toBe(compressedCharge + b64Body.length * 2);
    expect(tracker.getResponseBody(b64Id)).toEqual({
      body: b64Body,
      base64Encoded: true,
    });
  });
});

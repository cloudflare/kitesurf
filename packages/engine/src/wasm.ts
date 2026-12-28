// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Initializes core WebAssembly on demand and exposes document, render, and font helpers.

import { zstdCompressSync, zstdDecompressSync } from "node:zlib";
import wasmModule from "../../core/pkg/kitesurf_core_bg.wasm";
import type { ParsedStyleSheet } from "@kitesurf/jsrpc-types/query-dom";
import type { NavigateSourceScan } from "@kitesurf/page-script/source-scan";
import { registerEngineWasmProbe } from "./engine-wasm-probe.ts";
import { setDomFactory } from "./cdp/dom-release.ts";
import { setTextCodec } from "./text-store.ts";
import { forEachUtf8ByteChunk, forEachUtf8Chunk } from "./utf8-chunks.ts";
import {
  initSync,
  DomHandle,
  DomParse,
  DocScanner,
  ks_parse_stylesheet_structured,
  stripFontForShaping as ks_strip_font_for_shaping,
  uaFontProfile as ks_ua_font_profile,
  __setBridgeFetchResource,
} from "kitesurf-core";

let coreWasmMemory: WebAssembly.Memory | null = null;
let coreWasmInitialBytes = 0;

export function getEngineWasmBytes(): number {
  return coreWasmMemory ? coreWasmMemory.buffer.byteLength : 0;
}

export function getEngineWasmInitialBytes(): number {
  return coreWasmInitialBytes;
}

let initialized = false;
// Delay initSync until a parent DOM or render operation needs the core instance.
function ensureInit(): void {
  if (initialized) return;
  __setBridgeFetchResource((_id: number, _url: string, _kind: string) => {});
  // Parent instances need no-op imports when the wasm is instrumented for memprof.
  const noopMemprofImports = new Proxy<WebAssembly.ModuleImports>({}, { get: () => () => {} });
  // Capture exported memory while initSync creates its otherwise-hidden instance.
  const OrigInstance = WebAssembly.Instance;
  // SAFETY: This view narrows the temporary mutation to WebAssembly.Instance only.
  // The platform declaration does not provide a mutable namespace-slot type.
  // Verified by: packages/engine/test/e2e/target-dom-reclaim.e2e.test.ts.
  const wasmNs = WebAssembly as { Instance: typeof WebAssembly.Instance };
  const instrumentedInstance = function Instance(
    module: WebAssembly.Module,
    imports?: WebAssembly.Imports,
  ) {
    if (imports && !imports.wmprof) {
      imports.wmprof = noopMemprofImports;
    }
    const inst = new OrigInstance(module, imports);
    if (inst.exports && inst.exports.memory instanceof WebAssembly.Memory) {
      coreWasmMemory = inst.exports.memory;
    }
    return inst;
  };
  Object.defineProperty(instrumentedInstance, "prototype", { value: OrigInstance.prototype });
  // SAFETY: The wrapper returns a native instance and preserves its prototype.
  // TypeScript cannot infer a constructor signature from this function expression.
  // Verified by: packages/engine/test/e2e/target-dom-reclaim.e2e.test.ts.
  // eslint-disable-next-line kitesurf/no-chained-type-assertions -- Dynamic wasm constructor bridge.
  wasmNs.Instance = instrumentedInstance as unknown as typeof WebAssembly.Instance;
  try {
    initSync({ module: wasmModule });
  } finally {
    wasmNs.Instance = OrigInstance;
  }
  coreWasmInitialBytes = getEngineWasmBytes();
  registerEngineWasmProbe({
    bytes: getEngineWasmBytes,
    initialBytes: getEngineWasmInitialBytes,
  });
  initialized = true;
}

// Bytes fed to the wasm parser per call, so a document never sits in wasm memory whole.
const DOM_PARSE_FEED_BYTES = 64 * 1024;

function parseDom(
  html: string,
  baseUrl: string,
  scripting: boolean,
  xml: boolean,
  width?: number,
  height?: number,
  defaultStyle?: string,
): DomHandle {
  ensureInit();
  const parse = new DomParse(baseUrl, scripting, xml, width, height);
  try {
    if (defaultStyle) parse.setDefaultStyle(defaultStyle);
    const bytes = new TextEncoder().encode(html);
    for (let offset = 0; offset < bytes.byteLength; offset += DOM_PARSE_FEED_BYTES) {
      parse.feed(bytes.subarray(offset, offset + DOM_PARSE_FEED_BYTES));
    }
    return parse.finish();
  } finally {
    parse.free();
  }
}

// `scripting` is on for a document whose scripts run, so its <noscript> stays inert; it is off
// for frames whose scripts were stripped, which keep their fallback content.
export function createDom(
  html: string,
  baseUrl: string,
  scripting: boolean,
  xml: boolean,
  defaultStyle?: string,
): DomHandle {
  return parseDom(html, baseUrl, scripting, xml, undefined, undefined, defaultStyle);
}

// A scripted document at an explicit viewport, for frames recorded without a page document.
export function createSizedDom(
  html: string,
  baseUrl: string,
  width: number,
  height: number,
): DomHandle {
  return parseDom(html, baseUrl, true, false, width, height);
}

setDomFactory((html, baseUrl) => createDom(html, baseUrl, true, false));

// zstd reads may overshoot the cap by up to this much before the exact check refuses them.
const ZSTD_DECODE_SLACK_BYTES = 20_000;

setTextCodec({
  compress(text: string): Uint8Array {
    return new Uint8Array(zstdCompressSync(text));
  },
  decompress(bytes: Uint8Array, maxUtf8Bytes: number): string {
    const output = zstdDecompressSync(bytes, {
      maxOutputLength: maxUtf8Bytes + ZSTD_DECODE_SLACK_BYTES,
    });
    if (output.byteLength > maxUtf8Bytes) {
      throw new Error(`zstd decompress: output exceeds ${maxUtf8Bytes} bytes`);
    }
    return new TextDecoder("utf-8", { fatal: true, ignoreBOM: true }).decode(output);
  },
});

export interface ScannedScript {
  src: string | null;
  kind: "classic" | "module";
  defer: boolean;
  async: boolean;
  body: string;
  crossOrigin: string | null;
  integrity: string | null;
  nonce: string | null;
  scriptDomIndex: number;
}

export interface ScannedIframe {
  src: string | null;
  srcdoc: string | null;
  sandbox: string | null;
  name: string | null;
  id: string | null;
  loading: string | null;
  docOrderIndex: number;
}

export interface ScannedModulePreload {
  href: string;
  nonce: string | null;
  integrity: string | null;
  crossOrigin?: string | null;
}

export interface DocScan {
  title: string;
  baseHref: string | null;
  metaCsp: string[];
  importMaps: Array<{
    body: string;
    scriptDomIndex: number;
    baseHref: string | null;
    nonce: string | null;
  }>;
  scripts: ScannedScript[];
  iframes: ScannedIframe[];
  modulePreloads: ScannedModulePreload[];
  source?: NavigateSourceScan;
}

// UTF-16 units encoded per scan push, and raw UTF-8 bytes pushed per chunk.
const SCAN_CHUNK_UNITS = 32 * 1024;
const SCAN_CHUNK_BYTES = 64 * 1024;

function finishDocScanner(scanner: DocScanner): DocScan {
  // `finishParts` consumes the scanner: JSON with inline bodies blanked, plus those bodies.
  const [metaJson, bodies] = scanner.finishParts() as [string, Array<string | undefined>];
  const scan = JSON.parse(metaJson) as DocScan;
  if (bodies.length !== scan.scripts.length) {
    throw new Error(
      `DocScanner.finishParts length mismatch: ${bodies.length} bodies for ${scan.scripts.length} scripts`,
    );
  }
  for (let i = 0; i < bodies.length; i += 1) {
    const body = bodies[i];
    const script = scan.scripts[i];
    if (body !== undefined && script !== undefined) script.body = body;
  }
  return scan;
}

/** Bytes needed for a UTF-8 sequence led by `lead`, or 0 for a byte that cannot lead one. */
function utf8SequenceLength(lead: number): number {
  if ((lead & 0x80) === 0) return 1;
  if ((lead & 0xe0) === 0xc0) return 2;
  if ((lead & 0xf0) === 0xe0) return 3;
  if ((lead & 0xf8) === 0xf0) return 4;
  return 0;
}

/** Length of an incomplete UTF-8 sequence at the end of `bytes`, at most 3 bytes. */
function incompleteUtf8TailLength(bytes: Uint8Array, start: number): number {
  const len = bytes.length;
  if (len <= start) return 0;
  let i = len - 1;
  let continuations = 0;
  while (i >= start && continuations < 3 && (bytes[i]! & 0xc0) === 0x80) {
    i--;
    continuations++;
  }
  if (i < start) return len - start;
  const need = utf8SequenceLength(bytes[i]!);
  if (need === 0) return 0;
  const available = continuations + 1;
  return available < need ? available : 0;
}

/**
 * Feeds a document scan in pieces as they arrive, holding back an unfinished trailing UTF-8
 * sequence so the scanner never sees a cut character.
 */
export class DocumentScanStream {
  private scanner: DocScanner | null;
  private carry: Uint8Array | null = null;

  constructor(xml: boolean) {
    ensureInit();
    this.scanner = new DocScanner(xml);
  }

  push(bytes: Uint8Array): void {
    const scanner = this.scanner;
    if (!scanner || bytes.byteLength === 0) return;
    let offset = 0;
    if (this.carry !== null) {
      const carry = this.carry;
      const need = utf8SequenceLength(carry[0]!);
      if (need === 0 || carry.byteLength >= need) {
        this.carry = null;
        scanner.push(carry);
      } else {
        const take = Math.min(need - carry.byteLength, bytes.byteLength);
        const combined = new Uint8Array(carry.byteLength + take);
        combined.set(carry, 0);
        combined.set(bytes.subarray(0, take), carry.byteLength);
        if (take < need - carry.byteLength) {
          this.carry = combined;
          return;
        }
        this.carry = null;
        scanner.push(combined);
        offset = take;
      }
    }
    if (offset >= bytes.byteLength) return;
    const rest = bytes.subarray(offset);
    const hold = incompleteUtf8TailLength(rest, 0);
    if (hold === 0) {
      scanner.push(rest);
      return;
    }
    const complete = rest.byteLength - hold;
    if (complete > 0) scanner.push(rest.subarray(0, complete));
    this.carry = rest.subarray(complete).slice();
  }

  finish(): DocScan {
    const scanner = this.scanner;
    if (!scanner) throw new Error("DocumentScanStream already finished or cancelled");
    this.scanner = null;
    if (this.carry !== null) {
      scanner.push(this.carry);
      this.carry = null;
    }
    try {
      return finishDocScanner(scanner);
    } catch (error) {
      try {
        scanner.free();
      } catch {}
      throw error;
    }
  }

  cancel(): void {
    if (this.scanner) {
      try {
        this.scanner.free();
      } catch {}
      this.scanner = null;
    }
    this.carry = null;
  }
}

/**
 * Scans `html` a chunk at a time: wasm memory never shrinks, so passing the page whole kept its
 * size in the engine for the session. Accepts UTF-8 bytes directly to avoid re-encoding strings.
 */
export function scanDocument(html: string | Uint8Array, xml: boolean): DocScan {
  const stream = new DocumentScanStream(xml);
  try {
    if (typeof html === "string") {
      forEachUtf8Chunk(html, SCAN_CHUNK_UNITS, (bytes) => stream.push(bytes));
    } else {
      forEachUtf8ByteChunk(html, SCAN_CHUNK_BYTES, (bytes) => stream.push(bytes));
    }
    return stream.finish();
  } catch (error) {
    stream.cancel();
    throw error;
  }
}

export type ParsedStyleSheetRules = ParsedStyleSheet["rules"];

// Stylesheet text the page cannot read is parsed here, in the engine's own realm, so no page
// hook can observe the argument or the rules the parser builds.
export function parseStyleSheetRules(css: string): ParsedStyleSheetRules {
  ensureInit();
  return ks_parse_stylesheet_structured(css).rules;
}

export function stripFontForShaping(bytes: Uint8Array): Uint8Array | undefined {
  ensureInit();
  return ks_strip_font_for_shaping(bytes);
}

export type { DomHandle };
export type { KsNodeInfo } from "kitesurf-core";

export interface ParentScriptDescriptor {
  src: string | null;
  kind: "classic" | "module";
  defer: boolean;
  async: boolean;
  body: string;
  prefetchedSource?: string;
  prefetchError?: string;
  resolvedSrc?: string;
  crossOrigin?: string | null;
  integrity?: string | null;
  nonce?: string | null;
  blocked?: { reason: string; message: string };
  injected?: boolean;
  scriptDomIndex?: number;
}

export function extractScriptDescriptorsFromDom(dom: DomHandle | null): ParentScriptDescriptor[] {
  if (!dom) return [];
  let ids: Int32Array | number[];
  try {
    ids = dom.querySelectorAll("script");
  } catch {
    return [];
  }
  const out: ParentScriptDescriptor[] = [];
  for (let i = 0; i < ids.length; i++) {
    const id = ids[i];
    if (typeof id !== "number") continue;
    let info: { attributes?: string[] } | null = null;
    try {
      info = dom.nodeInfo(id) as { attributes?: string[] } | null;
    } catch {
      continue;
    }
    const flat = (info && info.attributes) || [];
    const attrs: Record<string, string> = {};
    for (let j = 0; j + 1 < flat.length; j += 2) {
      const k = flat[j];
      const v = flat[j + 1];
      if (typeof k !== "string" || typeof v !== "string") continue;
      attrs[k.toLowerCase()] = v;
    }
    const rawType = (attrs.type || "").trim().toLowerCase();
    if (
      rawType !== "" &&
      rawType !== "text/javascript" &&
      rawType !== "application/javascript" &&
      rawType !== "module"
    ) {
      continue;
    }
    // A browser that runs modules skips a classic script marked nomodule (scan.rs agrees).
    if (rawType !== "module" && "nomodule" in attrs) continue;
    const src = attrs.src ? String(attrs.src).trim() : "";
    let body = "";
    if (!src) {
      try {
        body = dom.textContent(id) ?? "";
      } catch {
        body = "";
      }
    }
    if (!src && (!body || !body.trim())) continue;
    out.push({
      src: src || null,
      kind: rawType === "module" ? "module" : "classic",
      defer: "defer" in attrs,
      async: "async" in attrs,
      body,
      crossOrigin: "crossorigin" in attrs ? String(attrs.crossorigin ?? "") : null,
      integrity: attrs.integrity?.trim() ? attrs.integrity.trim() : null,
      nonce: attrs.nonce ? attrs.nonce : null,
      scriptDomIndex: i,
    });
  }
  return out;
}

export interface EngineUaFontProfile {
  faces: string[];
  serifOnDemand: boolean;
  latinFallback: boolean;
}

const uaFontProfileCache = new Map<string, EngineUaFontProfile>();

export function getUaFontProfile(name: string): EngineUaFontProfile | null {
  const cached = uaFontProfileCache.get(name);
  if (cached !== undefined) return cached;
  ensureInit();
  const raw = ks_ua_font_profile(name);
  if (!raw) return null;
  const parsed: unknown = JSON.parse(raw);
  if (
    typeof parsed === "object" &&
    parsed !== null &&
    "faces" in parsed &&
    Array.isArray(parsed.faces) &&
    parsed.faces.every((f): f is string => typeof f === "string")
  ) {
    const profile: EngineUaFontProfile = {
      faces: parsed.faces,
      serifOnDemand: "serifOnDemand" in parsed && parsed.serifOnDemand === true,
      latinFallback: "latinFallback" in parsed && parsed.latinFallback === true,
    };
    uaFontProfileCache.set(name, profile);
    return profile;
  }
  return null;
}

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Prefetches render-blocking <link rel="stylesheet"> resources during Page.navigate
// in parallel with script prefetching and module walking, handing completed responses
// once to PageScript's session outbound.

import type {
  ParserStyleDecision,
  ResourceDecision,
  SessionOutboundRequest,
} from "@kitesurf/jsrpc-types/page-script";
import {
  buildScriptGateContext,
  checkScriptBeforeFetch,
  cspAllowsScript,
} from "@kitesurf/script-gate";
import { KITESURF_CORS_VERDICT_HEADER, KITESURF_NOSNIFF_HEADER } from "@kitesurf/script-gate/gateway-headers";
import { styleAfterFetch, styleBeforeFetch, styleRedirectCheck } from "./style-gate-fetch.ts";
import { anyInterceptionMatches } from "../cdp/fetch-interception.ts";
import {
  declaredOverCap,
  MAX_CONNECTION_READ_BYTES,
  MAX_DOCUMENT_BYTES,
  MAX_STYLESHEET_BYTES,
  readCapped,
  readCappedBudgeted,
} from "../read-capped.ts";
import type { ParentScriptDescriptor } from "../wasm.ts";
import { documentBaseUrl, resolveScriptUrl } from "./script-gate.ts";
import { abortableBody, prefetchExternalScripts } from "./prefetch-scripts.ts";
import { rpcSafeResponse, type SandboxOutboundOverride } from "./outbound.ts";
import { walkRedirects } from "./redirect-walk.ts";

const MAX_PREFETCH_STYLESHEETS = 24;
const MAX_PRELOAD_SCRIPTS = 48;
const MAX_PREFETCH_TOTAL_BYTES = 4 * 1024 * 1024;
const MAX_PREFETCH_CONCURRENCY = 8;
const PREFETCH_TIMEOUT_MS = 10_000;
const MAX_SCAN_HTML_CHARS = 4 * 1024 * 1024;
const styleDecoder = new TextDecoder("utf-8", { fatal: false, ignoreBOM: false });
export interface ScannedStylesheetLink {
  url: string;
  corsMode: "cors" | "no-cors";
  nonce?: string | null;
  integrity?: string | null;
}

export interface PrefetchedStylesheets {
  take(req: SessionOutboundRequest): Promise<Response | null> | null;
  cancel(): void;
  /** The gate's decisions for parser stylesheets, keyed by URL and cors mode. */
  styleDecisions(): ReadonlyMap<string, ResourceDecision>;
}
export type EarlyResourceKind = "Stylesheet" | "Font" | "Module";

export interface EarlyStylesheetPrefetch extends PrefetchedStylesheets {
  addLinks(links: readonly ScannedStylesheetLink[]): void;
  addResource(kind: EarlyResourceKind, url: string, corsMode: "cors" | "no-cors"): void;
  addScript(script: ScannedEarlyScript): void;
  addMetaCsp(policy: string): void;
  parserStyles(): readonly ParserStyleDecision[];
  takeScript(
    descriptor: ParentScriptDescriptor,
    baseUrl: string,
  ): Promise<ParentScriptDescriptor | null> | null;
  takeModule(url: string): Promise<Response | null> | null;
  /** Adopts the final list, cancels other entries and stops deferring Network events. */
  finalize(
    links: readonly ScannedStylesheetLink[],
    cspHeaders: readonly string[],
    extra?: {
      modules?: readonly (ScannedStylesheetLink & { nonce?: string | null })[];
      fonts?: readonly ScannedStylesheetLink[];
      scripts?: readonly ScannedEarlyScript[];
      metaCsp?: readonly string[];
      parserStyles?: readonly ParserStyleDecision[];
    },
  ): boolean;
}

type CachedStylesheet =
  | {
      status: number;
      headers: Array<[string, string]>;
      bytes: Uint8Array;
      stream: null;
    }
  | {
      status: number;
      headers: Array<[string, string]>;
      bytes: null;
      stream: ReadableStream<Uint8Array>;
    };

function extractStylesheetHeaders(resp: Response): Array<[string, string]> {
  const respHeaders: Array<[string, string]> = [];
  resp.headers.forEach((v, k) => {
    const lowerKey = k.toLowerCase();
    if (lowerKey === "set-cookie" || lowerKey === "set-cookie2") return;
    respHeaders.push([k, v]);
  });
  return respHeaders;
}

const NAMED_HTML_REFS = new Map([
  ["&amp;", "&"],
  ["&lt;", "<"],
  ["&gt;", ">"],
  ["&quot;", '"'],
]);

// One pass, like the HTML tokenizer: a reference produced by decoding is never rescanned, so
// `&#38;amp;` decodes to `&amp;` and not to `&`.
function decodeHtmlAttr(raw: string): string {
  if (!raw.includes("&")) return raw;
  return raw.replace(
    /&(?:#(?:x([0-9a-fA-F]+)|([0-9]+))|amp|lt|gt|quot);/g,
    (match, hex?: string, dec?: string) => {
      if (hex !== undefined || dec !== undefined) {
        const cp = hex !== undefined ? Number.parseInt(hex, 16) : Number.parseInt(dec ?? "", 10);
        if (!Number.isFinite(cp) || cp <= 0 || cp > 0x10ffff) return match;
        try {
          return String.fromCodePoint(cp);
        } catch {
          return match;
        }
      }
      return NAMED_HTML_REFS.get(match) ?? match;
    },
  );
}

function parseTagAttributes(tag: string): Map<string, string> {
  const attrs = new Map<string, string>();
  const len = tag.length;
  let pos = 1;
  while (pos < len && !/[\s/>]/.test(tag[pos] ?? "")) pos++;
  while (pos < len) {
    while (pos < len && /[\s/]/.test(tag[pos] ?? "")) pos++;
    if (pos >= len || tag[pos] === ">") break;
    const nameStart = pos;
    while (pos < len && !/[\s=/>]/.test(tag[pos] ?? "")) pos++;
    const name = tag.slice(nameStart, pos).toLowerCase();
    if (!name) {
      pos++;
      continue;
    }
    while (pos < len && /\s/.test(tag[pos] ?? "")) pos++;
    let value = "";
    if (tag[pos] === "=") {
      pos++;
      while (pos < len && /\s/.test(tag[pos] ?? "")) pos++;
      const quote = tag[pos];
      if (quote === '"' || quote === "'") {
        const end = tag.indexOf(quote, pos + 1);
        if (end < 0) break;
        value = tag.slice(pos + 1, end);
        pos = end + 1;
      } else {
        const valStart = pos;
        while (pos < len && !/[\s>]/.test(tag[pos] ?? "")) pos++;
        value = tag.slice(valStart, pos);
      }
    }
    if (!attrs.has(name)) attrs.set(name, decodeHtmlAttr(value));
  }
  return attrs;
}

function isRenderBlockingMedia(media: string | undefined): boolean {
  if (!media) return true;
  const trimmed = media.trim().toLowerCase();
  return trimmed === "" || trimmed === "all" || trimmed === "screen";
}

function normalizeCrossOrigin(raw: string | undefined): "cors" | "no-cors" {
  // Matches blitz-dom's ks-cors parameter: any crossorigin attribute selects "cors",
  // while its absence selects "no-cors".
  return raw === undefined ? "no-cors" : "cors";
}

function isTagBoundary(ch: number): boolean {
  return (
    ch === 0x20 ||
    ch === 0x09 ||
    ch === 0x0a ||
    ch === 0x0c ||
    ch === 0x0d ||
    ch === 0x2f ||
    ch === 0x3e
  );
}

function matchesTagNameAt(html: string, start: number, lowerName: string): boolean {
  const n = lowerName.length;
  if (start + n >= html.length) return false;
  for (let i = 0; i < n; i++) {
    if ((html.charCodeAt(start + i) | 0x20) !== lowerName.charCodeAt(i)) return false;
  }
  return isTagBoundary(html.charCodeAt(start + n));
}

const RAW_BLOCK_CLOSE: ReadonlyArray<readonly [string, RegExp | null]> = [
  ["script", /<\/script/gi],
  ["style", /<\/style/gi],
  ["noscript", /<\/noscript/gi],
  ["textarea", /<\/textarea/gi],
  ["title", /<\/title/gi],
  ["xmp", /<\/xmp/gi],
  ["iframe", /<\/iframe/gi],
  ["noembed", /<\/noembed/gi],
  ["noframes", /<\/noframes/gi],
  ["plaintext", null],
];

// `rawBlockCloseEnd` found the name of the close tag, but the text ends before its `>`.
const CLOSE_TAG_CUT = -2;

function rawBlockCloseEnd(html: string, from: number, limit: number, closeRe: RegExp): number {
  closeRe.lastIndex = from;
  for (let end = closeRe.exec(html); end !== null; end = closeRe.exec(html)) {
    if (end.index >= limit) return -1;
    const afterName = end.index + end[0].length;
    if (afterName >= limit) return -1;
    if (!isTagBoundary(html.charCodeAt(afterName))) continue;
    const gt = html.indexOf(">", afterName);
    return gt < 0 || gt >= limit ? CLOSE_TAG_CUT : gt + 1;
  }
  return -1;
}

function findTagEnd(html: string, from: number, limit: number): number {
  let pos = from;
  while (pos < limit) {
    const ch = html.charCodeAt(pos);
    if (ch === 0x3e) return pos;
    if (ch === 0x22 || ch === 0x27) {
      const end = html.indexOf(ch === 0x22 ? '"' : "'", pos + 1);
      if (end < 0 || end >= limit) return -1;
      pos = end + 1;
      continue;
    }
    pos++;
  }
  return -1;
}

function skipTemplateBlock(html: string, from: number, limit: number): number {
  let depth = 1;
  let pos = from;
  while (pos < limit && depth > 0) {
    const lt = html.indexOf("<", pos);
    if (lt < 0 || lt >= limit) return limit;
    const c1 = html.charCodeAt(lt + 1);
    if (c1 === 0x2f && matchesTagNameAt(html, lt + 2, "template")) {
      const gt = html.indexOf(">", lt + 10);
      if (gt < 0 || gt >= limit) return limit;
      depth--;
      pos = gt + 1;
      continue;
    }
    if ((c1 | 0x20) === 0x74 && matchesTagNameAt(html, lt + 1, "template")) {
      const gt = findTagEnd(html, lt + 9, limit);
      if (gt < 0) return limit;
      depth++;
      pos = gt + 1;
      continue;
    }
    pos = lt + 1;
  }
  return pos;
}

const TAG_OPEN_RE = /<([a-zA-Z][^\t\n\f\r />]*)(?=[\t\n\f\r />])/gi;

type LinkScanPending =
  | { kind: "comment" }
  | { kind: "raw"; closeRe: RegExp }
  | { kind: "close" }
  | { kind: "template" }
  | { kind: "tag" };

const RAW_BLOCK_TAIL_CHARS = 16;

/**
 * Walks `<link>`, `<meta>` and `<base>` tags over text that arrives in pieces. An unfinished tag, comment
 * or raw block waits for the next push.
 */
export class LinkTagScanner {
  private html = "";
  private cursor = 0;
  private searchFrom = 0;
  private consumed = 0;
  private stopped = false;
  private pending: LinkScanPending | null = null;
  private retryAt = 0;

  constructor(
    private readonly visit: (attrs: Map<string, string>, tagName: string) => boolean | void,
    private readonly onMetaCsp?: (policy: string) => boolean | void,
    private readonly onBase?: (href: string) => void,
  ) {}

  get isStopped(): boolean {
    return this.stopped;
  }

  stop(): void {
    this.stopped = true;
  }

  push(chunk: string): void {
    if (this.stopped || chunk.length === 0) return;
    this.html += chunk;
    if (
      this.pending !== null &&
      (this.pending.kind === "template" || this.pending.kind === "tag") &&
      this.html.length < this.retryAt &&
      this.consumed + this.html.length < MAX_SCAN_HTML_CHARS
    ) {
      return;
    }
    this.process(false);
  }

  finish(): void {
    if (this.stopped) return;
    this.process(true);
  }

  /** Walks a text that is complete, and skips what follows its last `<link>` or `<meta>`. */
  scan(html: string): void {
    this.html = html;
    this.finish();
  }

  private process(final: boolean): void {
    try {
      this.processInner(final);
    } finally {
      this.compact();
    }
  }

  private processInner(final: boolean): void {
    const html = this.html;
    const total = this.consumed + html.length;
    const capped = total >= MAX_SCAN_HTML_CHARS;
    const limit = Math.min(total, MAX_SCAN_HTML_CHARS) - this.consumed;
    const done = final || capped;
    if (limit <= 0) {
      if (capped) this.stopped = true;
      return;
    }

    if (this.pending !== null) {
      const pending = this.pending;
      if (pending.kind === "comment") {
        const end = html.indexOf("-->", 0);
        if (end < 0 || end >= limit) {
          if (done) this.stopped = true;
          return;
        }
        this.pending = null;
        if (end + 3 > limit) {
          this.stopped = true;
          return;
        }
        this.cursor = end + 3;
        this.searchFrom = end + 3;
      } else if (pending.kind === "raw") {
        const end = rawBlockCloseEnd(html, 0, limit, pending.closeRe);
        if (end < 0) {
          if (done) this.stopped = true;
          else if (end === CLOSE_TAG_CUT) this.pending = { kind: "close" };
          return;
        }
        this.pending = null;
        this.cursor = end;
        this.searchFrom = end;
      } else if (pending.kind === "close") {
        const gt = html.indexOf(">");
        if (gt < 0 || gt >= limit) {
          if (done) this.stopped = true;
          return;
        }
        this.pending = null;
        this.cursor = gt + 1;
        this.searchFrom = gt + 1;
      } else {
        this.pending = null;
        this.cursor = 0;
        this.searchFrom = 0;
      }
    }

    let cursor = this.cursor;
    if (cursor >= limit) {
      this.cursor = cursor;
      this.searchFrom = cursor;
      if (capped) this.stopped = true;
      return;
    }
    let searchFrom = Math.min(Math.max(this.searchFrom, cursor), limit);
    const re = TAG_OPEN_RE;
    re.lastIndex = searchFrom;
    for (let match = re.exec(html); match !== null; match = re.exec(html)) {
      const pos = match.index;
      if (pos >= limit) break;
      if (pos < cursor) continue;

      while (cursor < pos) {
        const lt = html.indexOf("<", cursor);
        if (lt < 0 || lt >= pos) {
          cursor = pos;
          break;
        }
        const next = this.advanceMarkup(html, lt, limit, done);
        if (next === -2) {
          this.cursor = lt;
          this.searchFrom = lt;
          return;
        }
        if (next < 0 || next > limit) {
          this.stopped = true;
          return;
        }
        cursor = next;
      }

      if (cursor !== pos) continue;
      const rawName = (match[1] ?? "").toLowerCase();
      const gt = findTagEnd(html, pos + 1, limit);
      if (rawName === "script") {
        if (this.visit(attrs, rawName) === false) {
          this.stopped = true;
          return;
        }
        const closeRe = /<\/script/gi;
        const end = rawBlockCloseEnd(html, gt + 1, limit, closeRe);
        if (end >= 0) {
          cursor = end;
          re.lastIndex = cursor;
          searchFrom = cursor;
          continue;
        }
        if (done) {
          this.stopped = true;
          return;
        }
        this.cursor = gt + 1;
        this.searchFrom = gt + 1;
        this.pending = end === CLOSE_TAG_CUT ? { kind: "close" } : { kind: "raw", closeRe };
        return;
      } else if (rawName === "style") {
        const closeRe = /<\/style/gi;
        const end = rawBlockCloseEnd(html, gt + 1, limit, closeRe);
        if (end >= 0) {
          closeRe.lastIndex = gt + 1;
          const match = closeRe.exec(html);
          const bodyEnd = match && match.index < end ? match.index : end;
          if (this.visit(attrs, rawName, html.slice(gt + 1, bodyEnd)) === false) {
            this.stopped = true;
            return;
          }
          cursor = end;
          re.lastIndex = cursor;
          searchFrom = cursor;
          continue;
        }
        if (done) {
          this.stopped = true;
          return;
        }
        this.cursor = gt + 1;
        this.searchFrom = gt + 1;
        this.pending = end === CLOSE_TAG_CUT ? { kind: "close" } : { kind: "raw", closeRe };
        return;
      } else if (rawName === "meta") {
        if ((attrs.get("http-equiv") ?? "").trim().toLowerCase() === "content-security-policy") {
          if (this.onMetaCsp?.(attrs.get("content") ?? "") === false) {
            this.stopped = true;
            return;
          }
        }
      } else if (rawName === "base") {
        const href = attrs.get("href");
        if (href !== undefined) this.onBase?.(href);
      } else if (this.visit(attrs, rawName) === false) {
        this.stopped = true;
        return;
      }
      re.lastIndex = cursor;
      searchFrom = cursor;
    }

    // Only a text that goes on needs to know where the next piece starts.
    while (!done && cursor < limit) {
      const lt = html.indexOf("<", cursor);
      if (lt < 0) {
        cursor = limit;
        break;
      }
      const next = this.advanceMarkup(html, lt, limit, done);
      if (next === -2) {
        this.cursor = lt;
        this.searchFrom = lt;
        return;
      }
      if (next < 0 || next > limit) {
        this.stopped = true;
        return;
      }
      cursor = next;
    }
    this.cursor = cursor;
    this.searchFrom = cursor;
    if (capped) this.stopped = true;
  }

  private enterRetry(kind: "template" | "tag", length: number): void {
    this.pending = { kind };
    this.retryAt = Math.max(1, length * 2);
  }

  private advanceMarkup(html: string, lt: number, limit: number, done: boolean): number {
    if (html.startsWith("<!--", lt)) {
      const end = html.indexOf("-->", lt + 4);
      if (end >= 0 && end < limit) return end + 3;
      if (done) return -1;
      this.pending = { kind: "comment" };
      return -2;
    }
    const c1 = html.charCodeAt(lt + 1) | 0x20;
    if (c1 === 0x74 && matchesTagNameAt(html, lt + 1, "template")) {
      const gt = findTagEnd(html, lt + 9, limit);
      if (gt < 0) {
        if (done) return -1;
        this.enterRetry("template", html.length - lt);
        return -2;
      }
      const next = skipTemplateBlock(html, gt + 1, limit);
      if (next < limit) return next;
      if (done) return -1;
      this.enterRetry("template", html.length - lt);
      return -2;
    }
    for (const [name, closeRe] of RAW_BLOCK_CLOSE) {
      if (matchesTagNameAt(html, lt + 1, name)) {
        if (closeRe === null) return -1;
        const end = rawBlockCloseEnd(html, lt + 1 + name.length, limit, closeRe);
        if (end >= 0) return end;
        if (done) return -1;
        this.pending = end === CLOSE_TAG_CUT ? { kind: "close" } : { kind: "raw", closeRe };
        return -2;
      }
    }
    const gt = findTagEnd(html, lt + 1, limit);
    if (gt < 0) {
      if (done) return -1;
      this.enterRetry("tag", html.length - lt);
      return -2;
    }
    return gt + 1;
  }

  private compact(): void {
    if (this.stopped) {
      this.consumed += this.html.length;
      this.html = "";
      this.cursor = 0;
      this.searchFrom = 0;
      return;
    }
    const drop = this.cursor;
    if (drop > 0) {
      if (drop >= this.html.length) {
        this.consumed += this.html.length;
        this.html = "";
        this.cursor = 0;
        this.searchFrom = 0;
      } else {
        this.html = this.html.slice(drop);
        this.consumed += drop;
        this.cursor = 0;
        this.searchFrom = Math.max(0, this.searchFrom - drop);
      }
    }
    const kind = this.pending?.kind;
    const kept = kind === "close" ? 0 : RAW_BLOCK_TAIL_CHARS;
    if ((kind === "comment" || kind === "raw" || kind === "close") && this.html.length > kept) {
      const cut = this.html.length - kept;
      this.html = this.html.slice(cut);
      this.consumed += cut;
      this.cursor = 0;
      this.searchFrom = 0;
    }
  }
}

export interface ScannedEarlyScript {
  url: string;
  kind: "classic" | "module";
  async: boolean;
  defer: boolean;
  crossOrigin: string | null;
  integrity: string | null;
  nonce: string | null;
}

export type EarlyScannedResource =
  | {
      kind: "preload-style" | "preload-font" | "modulepreload";
      url: string;
      corsMode: "cors" | "no-cors";
    }
  | { kind: "preload-script"; url: string; corsMode: "cors" | "no-cors" }
  | { kind: "script"; script: ScannedEarlyScript };

export interface ScannedLinkPrefetches {
  stylesheets: ScannedStylesheetLink[];
  preloadScripts: string[];
  preloadStyles: ScannedStylesheetLink[];
  preloadFonts: ScannedStylesheetLink[];
  modulePreloads: ScannedStylesheetLink[];
  scripts: ScannedEarlyScript[];
}

const JS_SCRIPT_TYPES = new Set([
  "",
  "text/javascript",
  "application/javascript",
  "application/ecmascript",
  "text/ecmascript",
  "text/jscript",
]);

function scriptTypeKind(attrs: Map<string, string>): "classic" | "module" | null {
  if (attrs.has("nomodule")) return null;
  const raw = (attrs.get("type") ?? "").split(";")[0]?.trim().toLowerCase() ?? "";
  if (raw === "module") return "module";
  return JS_SCRIPT_TYPES.has(raw) ? "classic" : null;
}

export class LinkPrefetchCollector {
  readonly stylesheets: ScannedStylesheetLink[] = [];
  readonly preloadScripts: string[] = [];
  readonly preloadStyles: ScannedStylesheetLink[] = [];
  readonly preloadFonts: ScannedStylesheetLink[] = [];
  readonly modulePreloads: ScannedStylesheetLink[] = [];
  readonly scripts: ScannedEarlyScript[] = [];
  private readonly seenStylesheets = new Set<string>();
  private readonly seenPreloads = new Set<string>();
  private readonly seenOther = new Set<string>();
  private hasBase = false;

  constructor(
    private baseUrl: string,
    private readonly onStylesheet?: (link: ScannedStylesheetLink) => void,
    private readonly onResource?: (resource: EarlyScannedResource) => void,
  ) {}

  /** Only the first base of a document counts, and only for the links after it. */
  setBase(baseUrl: string): void {
    if (this.hasBase) return;
    this.hasBase = true;
    this.baseUrl = baseUrl;
  }

  private addLink(
    list: ScannedStylesheetLink[],
    kind: "preload-style" | "preload-font" | "modulepreload",
    attrs: Map<string, string>,
    corsMode: "cors" | "no-cors",
  ): void {
    const resolved = resolveHttpLinkUrl(attrs.get("href"), this.baseUrl);
    if (!resolved) return;
    const key = `${kind}\0${resolved}\0${corsMode}`;
    if (this.seenOther.has(key)) return;
    this.seenOther.add(key);
    list.push({ url: resolved, corsMode });
    this.onResource?.({ kind, url: resolved, corsMode });
  }

  visit(attrs: Map<string, string>, tagName = "link"): boolean {
    if (tagName === "script") {
      const kind = scriptTypeKind(attrs);
      const resolved = kind ? resolveHttpLinkUrl(attrs.get("src"), this.baseUrl) : null;
      if (
        kind &&
        resolved &&
        this.scripts.length < MAX_PRELOAD_SCRIPTS &&
        !this.seenOther.has(`script\0${kind}\0${resolved}`)
      ) {
        this.seenOther.add(`script\0${kind}\0${resolved}`);
        const script: ScannedEarlyScript = {
          url: resolved,
          kind,
          async: attrs.has("async"),
          defer: attrs.has("defer"),
          crossOrigin: attrs.has("crossorigin") ? (attrs.get("crossorigin") ?? "") : null,
          integrity: attrs.get("integrity") ?? null,
          nonce: attrs.get("nonce") ?? null,
        };
        this.scripts.push(script);
        this.onResource?.({ kind: "script", script });
      }
      return true;
    }
    const relTokens = (attrs.get("rel") ?? "").trim().toLowerCase().split(/\s+/);
    if (
      this.stylesheets.length < MAX_PREFETCH_STYLESHEETS &&
      !attrs.has("disabled") &&
      relTokens.includes("stylesheet") &&
      !relTokens.includes("alternate") &&
      isRenderBlockingMedia(attrs.get("media"))
    ) {
      const resolved = resolveHttpLinkUrl(attrs.get("href"), this.baseUrl);
      if (resolved) {
        const corsMode = normalizeCrossOrigin(attrs.get("crossorigin"));
        const key = `${resolved}\0${corsMode}`;
        if (!this.seenStylesheets.has(key)) {
          this.seenStylesheets.add(key);
          const nonce = attrs.get("nonce") ?? null;
          const integrity = attrs.get("integrity") ?? null;
          const link: ScannedStylesheetLink = {
            url: resolved,
            corsMode,
            ...(nonce ? { nonce } : {}),
            ...(integrity ? { integrity } : {}),
          };
          this.stylesheets.push(link);
          this.onStylesheet?.(link);
        }
      }
    }
    if (relTokens.includes("preload")) {
      const as = (attrs.get("as") ?? "").trim().toLowerCase();
      const corsMode = normalizeCrossOrigin(attrs.get("crossorigin"));
      if (as === "script" && this.preloadScripts.length < MAX_PRELOAD_SCRIPTS) {
        const resolved = resolveHttpLinkUrl(attrs.get("href"), this.baseUrl);
        if (resolved && !this.seenPreloads.has(resolved)) {
          this.seenPreloads.add(resolved);
          this.preloadScripts.push(resolved);
          this.onResource?.({ kind: "preload-script", url: resolved, corsMode });
        }
      } else if (as === "style" && this.preloadStyles.length < MAX_PREFETCH_STYLESHEETS) {
        this.addLink(this.preloadStyles, "preload-style", attrs, corsMode);
      } else if (as === "font" && this.preloadFonts.length < MAX_PRELOAD_SCRIPTS) {
        this.addLink(this.preloadFonts, "preload-font", attrs, corsMode);
      }
    }
    if (relTokens.includes("modulepreload") && this.modulePreloads.length < MAX_PRELOAD_SCRIPTS) {
      this.addLink(
        this.modulePreloads,
        "modulepreload",
        attrs,
        normalizeCrossOrigin(attrs.get("crossorigin")),
      );
    }
    return !(
      this.stylesheets.length >= MAX_PREFETCH_STYLESHEETS &&
      this.preloadScripts.length >= MAX_PRELOAD_SCRIPTS
    );
  }
}

/**
 * Extracts render-blocking stylesheets, preloads, modulepreloads and external script URLs in
 * document order, skipping comments, quoted attributes, and rawtext/RCDATA/template blocks.
 */
export function scanLinkPrefetches(
  html: string,
  baseUrl: string,
  documentUrl: string = baseUrl,
): ScannedLinkPrefetches {
  const collector = new LinkPrefetchCollector(baseUrl);
  const scanner = new LinkTagScanner(
    (attrs, tag) => collector.visit(attrs, tag),
    undefined,
    (href) => collector.setBase(documentBaseUrl(documentUrl, href)),
  );
  scanner.scan(html);
  return {
    stylesheets: collector.stylesheets,
    preloadScripts: collector.preloadScripts,
    preloadStyles: collector.preloadStyles,
    preloadFonts: collector.preloadFonts,
    modulePreloads: collector.modulePreloads,
    scripts: collector.scripts,
  };
}

function resolveHttpLinkUrl(href: string | undefined, baseUrl: string): string | null {
  const trimmed = href?.trim();
  if (!trimmed) return null;
  let resolved: URL;
  try {
    resolved = new URL(trimmed, baseUrl);
  } catch {
    return null;
  }
  if (
    (resolved.protocol !== "http:" && resolved.protocol !== "https:") ||
    resolved.hostname === "kitesurf.local"
  ) {
    return null;
  }
  return resolved.href;
}

export function cspMayRestrictStyles(cspHeaders: readonly string[]): boolean {
  for (const policy of cspHeaders) {
    if (/\b(?:style-src|style-src-elem|default-src)\b/i.test(policy)) return true;
  }
  return false;
}

function requestHeader(headers: Array<[string, string]>, name: string): string {
  const lower = name.toLowerCase();
  for (const [k, v] of headers) {
    if (k.toLowerCase() === lower) return v;
  }
  return "";
}

export interface StylesheetPrefetchOptions {
  pageUrl: string;
  pageOrigin: string;
  connectionId: string;
  mainFrameId: string;
  mainLoaderId: string;
  extraHeaders: Record<string, string>;
  cookieKey: string;
  referrerPolicy?: string;
  cspHeaders: readonly string[];
  quirksMode?: boolean;
  sandboxOutbound: SandboxOutboundOverride;
  /** Holds this navigation's early Network events until the document is announced. */
  networkHoldKey?: string;
}

export interface StartStylesheetPrefetchOptions extends StylesheetPrefetchOptions {
  /** The caller's `scanLinkPrefetches(html, baseUrl).stylesheets` from its single source scan. */
  scannedLinks: readonly ScannedStylesheetLink[];
}

type PrefetcherInternal = EarlyStylesheetPrefetch & { hasEntries(): boolean };

/**
 * Starts best-effort fetches for render-blocking `<link rel="stylesheet">` tags in parallel
 * with script prefetching and module walking. Each entry is consumed at most once.
 */
export function startStylesheetPrefetch(
  opts: StartStylesheetPrefetchOptions,
): PrefetchedStylesheets | null {
  const links = opts.scannedLinks;
  if (links.length === 0) return null;

  const connectionId = opts.connectionId;
  const eligible = connectionId
    ? links.filter((l) => !anyInterceptionMatches(connectionId, l.url, "Stylesheet"))
    : links;
  if (eligible.length === 0) return null;

  const prefetcher = createStylesheetPrefetcher({ ...opts, networkHoldKey: undefined });
  prefetcher.addLinks(eligible);
  if (!prefetcher.hasEntries()) {
    prefetcher.cancel();
    return null;
  }
  return prefetcher;
}

export function createEarlyStylesheetPrefetch(
  opts: StylesheetPrefetchOptions,
): EarlyStylesheetPrefetch {
  return createStylesheetPrefetcher(opts);
}

function createStylesheetPrefetcher(opts: StylesheetPrefetchOptions): PrefetcherInternal {
  const connectionId = opts.connectionId;
  const baseProps = {
    pageOrigin: opts.pageOrigin,
    pageUrl: opts.pageUrl,
    referrerPolicy: opts.referrerPolicy,
    mainFrameId: opts.mainFrameId,
    mainLoaderId: opts.mainLoaderId,
    extraHeaders: opts.extraHeaders,
    connectionId: opts.connectionId,
    cookieKey: opts.cookieKey,
    // The gate checks the stylesheet MIME itself, after CORS filtering.
    gated: true,
  };
  let outboundDeferred: ReturnType<SandboxOutboundOverride["parent"]> | null = null;
  let outboundNormal: ReturnType<SandboxOutboundOverride["parent"]> | null = null;
  const getOutbound = () => {
    if (deferEvents) {
      return (outboundDeferred ??= opts.sandboxOutbound.parent({
        ...baseProps,
        networkHoldKey: opts.networkHoldKey,
      }));
    }
    return (outboundNormal ??= opts.sandboxOutbound.parent(baseProps));
  };

  const controller = new AbortController();
  const entries = new Map<string, Promise<CachedStylesheet | null>>();
  const entryAborts = new Map<string, AbortController>();
  const liveStreams = new Set<() => void>();
  const earlyScripts = new Map<
    string,
    { promise: Promise<ParentScriptDescriptor>; abort: AbortController }
  >();
  const metaCsp: string[] = [];
  const counts: Record<EarlyResourceKind, number> = { Stylesheet: 0, Font: 0, Module: 0 };
  let cancelled = false;
  let batchBytes = 0;
  let active = 0;
  type SlotWaiter = { priority: number; wake: () => void };
  const waiters: SlotWaiter[] = [];
  const allCsp = (): string[] => [...opts.cspHeaders, ...metaCsp];
  const styleBlocked = (): boolean => cspMayRestrictStyles(allCsp());
  const fontBlocked = (): boolean =>
    allCsp().some((policy) => /\b(?:font-src|default-src)\b/i.test(policy));
  const scriptGate = () =>
    buildScriptGateContext(opts.pageUrl, { cspHeaders: opts.cspHeaders, metaCsp });
  const decisions = new Map<string, ResourceDecision>();
  const parserStyleDecisions: ParserStyleDecision[] = [];
  const decisionKey = (url: string, corsMode: string): string => `${url}\u0000${corsMode}`;
  const styleRequest = (
    url: string,
    corsMode: "cors" | "no-cors",
    link?: { nonce?: string | null; integrity?: string | null },
  ) => ({ url, nonce: link?.nonce ?? null, integrity: link?.integrity ?? null, corsMode });
  const refusal = (key: string, decision: { reason?: string; message?: string; reportOnly?: string }): CachedStylesheet => {
    const reason = decision.reason ?? "csp";
    const message = decision.message ?? "Stylesheet blocked by policy.";
    decisions.set(key, { allowed: false, reason, message,
      ...(decision.reportOnly === undefined ? {} : { reportOnly: decision.reportOnly }) });
    return { status: 403, headers: [], bytes: new Uint8Array(0), stream: null };
  };
  const scriptCspAllows = (url: string, nonce: string | null): boolean => {
    const gate = scriptGate();
    const target =
      gate.upgradeInsecureRequests && url.startsWith("http://") && opts.pageUrl.startsWith("https:")
        ? "https://" + url.slice(7)
        : url;
    const request = { url: target, documentUrl: opts.pageUrl, nonce, runtimeInserted: false };
    return cspAllowsScript(gate.policies, request).allowed;
  };
  // Own every handed-off stream: enforce a read deadline, keep its buffered head
  // charged against batchBytes until finished/cancelled, and cancel on teardown
  // even after take() has handed the Response to PageScript.
  const ownStream = (
    raw: ReadableStream<Uint8Array>,
    charged: number,
  ): ReadableStream<Uint8Array> => {
    const reader = raw.getReader();
    let remainingCharge = charged;
    let settled = false;
    let streamCtrl: ReadableStreamDefaultController<Uint8Array> | null = null;
    const finish = (): void => {
      if (settled) return;
      settled = true;
      clearTimeout(deadline);
      liveStreams.delete(abortStream);
      if (remainingCharge > 0) {
        batchBytes -= remainingCharge;
        remainingCharge = 0;
      }
    };
    const abortStream = (): void => {
      finish();
      void reader.cancel().catch(() => {});
      try {
        streamCtrl?.error(new DOMException("Prefetch stylesheet stream cancelled", "AbortError"));
      } catch {}
    };
    const deadline = setTimeout(abortStream, PREFETCH_TIMEOUT_MS);
    liveStreams.add(abortStream);
    return new ReadableStream<Uint8Array>(
      {
        start(c) {
          streamCtrl = c;
          if (cancelled) abortStream();
        },
        async pull(c) {
          if (settled) return;
          try {
            const { done, value } = await reader.read();
            if (settled) return;
            if (done) {
              finish();
              c.close();
            } else if (value) {
              c.enqueue(value);
            }
          } catch (err) {
            finish();
            try {
              c.error(err);
            } catch {}
          }
        },
        cancel(reason) {
          finish();
          void reader.cancel(reason).catch(() => {});
        },
      },
      { highWaterMark: 0 },
    );
  };

  const takeBestWaiter = (): SlotWaiter | undefined => {
    let best: SlotWaiter | undefined;
    let index = -1;
    for (let i = 0; i < waiters.length; i++) {
      const waiter = waiters[i];
      if (!waiter) continue;
      if (!best || waiter.priority < best.priority) {
        best = waiter;
        index = i;
      }
    }
    if (index < 0) return undefined;
    return waiters.splice(index, 1)[0];
  };
  const grantWaiters = (): void => {
    while (active < MAX_PREFETCH_CONCURRENCY) {
      const next = takeBestWaiter();
      if (!next) return;
      active++;
      next.wake();
    }
  };
  const releaseSlot = (): void => {
    active--;
    grantWaiters();
  };
  const acquireSlot = async (signal: AbortSignal, priority: number): Promise<boolean> => {
    if (controller.signal.aborted || signal.aborted) return false;
    if (active < MAX_PREFETCH_CONCURRENCY && waiters.length === 0) {
      active++;
      return true;
    }
    const granted = await new Promise<boolean>((resolve) => {
      const waiter: SlotWaiter = { priority, wake: () => resolve(true) };
      const clear = (): void => {
        controller.signal.removeEventListener("abort", onAbort);
        signal.removeEventListener("abort", onAbort);
      };
      const onAbort = (): void => {
        const index = waiters.indexOf(waiter);
        if (index >= 0) waiters.splice(index, 1);
        clear();
        resolve(false);
      };
      const wake = waiter.wake;
      waiter.wake = () => {
        clear();
        wake();
      };
      controller.signal.addEventListener("abort", onAbort, { once: true });
      signal.addEventListener("abort", onAbort, { once: true });
      waiters.push(waiter);
      grantWaiters();
    });
    if (!granted) return false;
    if (controller.signal.aborted || signal.aborted) {
      releaseSlot();
      return false;
    }
    return true;
  };

  const cancelEntry = (key: string): void => {
    const pending = entries.get(key);
    if (!pending) return;
    entries.delete(key);
    entryAborts.get(key)?.abort();
    entryAborts.delete(key);
    void pending.then((cached) => {
      if (cached?.stream) void cached.stream.cancel().catch(() => {});
    });
  };

  const cancelAll = (): void => {
    cancelled = true;
    for (const abort of entryAborts.values()) abort.abort();
    entryAborts.clear();
    for (const abortStream of [...liveStreams]) {
      abortStream();
    }
    liveStreams.clear();
    for (const pending of entries.values()) {
      void pending.then((cached) => {
        if (cached?.stream) void cached.stream.cancel().catch(() => {});
      });
    }
    entries.clear();
    for (const entry of earlyScripts.values()) entry.abort.abort();
    earlyScripts.clear();
    controller.abort();
  };

  const keyOf = (kind: EarlyResourceKind, url: string, corsMode: string): string =>
    kind === "Font" ? `Font\0${url}` : `${kind}\0${url}\0${corsMode}`;

  const addFetch = (
    kind: EarlyResourceKind,
    url: string,
    corsMode: "cors" | "no-cors",
    script: { nonce?: string | null; integrity?: string | null } = {},
  ): void => {
    if (cancelled) return;
    const limit = kind === "Module" ? MAX_PRELOAD_SCRIPTS : MAX_PREFETCH_STYLESHEETS;
    if (counts[kind] >= limit) return;
    const key = keyOf(kind, url, corsMode);
    if (entries.has(key)) return;
    if (
      connectionId &&
      anyInterceptionMatches(connectionId, url, kind === "Module" ? "Script" : kind)
    ) {
      return;
    }
    counts[kind] += 1;
    const entryAbort = new AbortController();
    entryAborts.set(key, entryAbort);
    const headers: Record<string, string> = {
      "x-kitesurf-resource-type": kind === "Module" ? "Script" : kind,
      "x-kitesurf-initiator": kind === "Module" ? "module-graph" : "parser",
      "x-kitesurf-allow-cross-origin": "1",
      // Match PageScript's trustedFetch default so cross-origin <link crossorigin> never sends
      // jar cookies and gets accepted under wildcard ACAO.
      "x-kitesurf-credentials": "same-origin",
    };
    if (kind === "Stylesheet") headers["x-kitesurf-stylesheet-cors"] = corsMode;
    if (kind === "Module") {
      headers["x-kitesurf-script-cors"] = "cors";
      headers["x-kitesurf-page-origin"] = opts.pageOrigin;
      if (opts.pageOrigin) headers["origin"] = opts.pageOrigin;
    }
    if (opts.connectionId) headers["x-kitesurf-connection-id"] = opts.connectionId;
    if (opts.mainFrameId) headers["x-kitesurf-frame-id"] = opts.mainFrameId;
    if (opts.cookieKey) headers["x-kitesurf-cookie-key"] = opts.cookieKey;

    const priority = kind === "Stylesheet" ? 0 : kind === "Module" ? 1 : 2;
    const promise = (async (): Promise<CachedStylesheet | null> => {
      if (!(await acquireSlot(entryAbort.signal, priority))) return null;
      const onParentAbort = () => entryAbort.abort();
      controller.signal.addEventListener("abort", onParentAbort, { once: true });
      const timer = setTimeout(() => entryAbort.abort(), PREFETCH_TIMEOUT_MS);
      let chargedBatch = 0;
      let kept = false;
      try {
        if (kind === "Font" && fontBlocked()) return null;
        if (kind === "Module") {
          const decision = await checkScriptBeforeFetch(scriptGate(), {
            url,
            nonce: script.nonce ?? null,
            module: true,
          });
          if (!decision.allowed || decision.upgradeTo) return null;
          const walk = await walkRedirects({
            url,
            signal: entryAbort.signal,
            headers,
            taintOriginFrom: opts.pageOrigin || undefined,
            fetchHop: (hopReq) => getOutbound().fetch(hopReq),
          });
          if (!walk.ok) return null;
          const resp = walk.response;
          if (!resp.ok || cancelled || entryAbort.signal.aborted) {
            await resp.body?.cancel().catch(() => {});
            return null;
          }
          const got = await readCapped(
            resp.body ? abortableBody(resp.body, entryAbort.signal) : null,
            MAX_DOCUMENT_BYTES,
          );
          if (got.bytes === null) {
            await got.rest.cancel().catch(() => {});
            return null;
          }
          if (cancelled || entryAbort.signal.aborted) return null;
          kept = true;
          return {
            status: resp.status,
            headers: extractStylesheetHeaders(resp),
            bytes: got.bytes,
            stream: null,
          };
        }
        const styleCtx = kind === "Stylesheet" ? scriptGate() : null;
        const styleReq = styleRequest(url, corsMode, script);
        const styleKey = decisionKey(url, corsMode);
        let fetchUrl = url;
        if (styleCtx) {
          const before = await styleBeforeFetch(styleCtx, styleReq);
          if (!before.allowed) return refusal(styleKey, before);
          if (before.upgradeTo !== undefined) fetchUrl = before.upgradeTo;
        }
        let resp: Response;
        let finalUrl = fetchUrl;
        if (styleCtx) {
          const redirectRefusal: { decision: { reason?: string; message?: string; reportOnly?: string } | null } = { decision: null };
          const walk = await walkRedirects({
            url: fetchUrl,
            signal: entryAbort.signal,
            headers,
            taintOriginFrom: opts.pageOrigin || undefined,
            fetchHop: (hopReq) => getOutbound().fetch(hopReq),
            checkRedirect: styleRedirectCheck(styleCtx, styleReq, (d) => { redirectRefusal.decision = d; }),
          });
          if (!walk.ok) {
            return redirectRefusal.decision ? refusal(styleKey, redirectRefusal.decision) : null;
          }
          resp = walk.response;
          finalUrl = walk.finalUrl;
        } else {
          resp = await getOutbound().fetch(
            new Request(fetchUrl, {
              method: "GET",
              headers,
              redirect: "manual",
              signal: entryAbort.signal,
            }),
          );
        }
        if (cancelled || entryAbort.signal.aborted) {
          await resp.body?.cancel().catch(() => {});
          return null;
        }
        const respHeaders = extractStylesheetHeaders(resp);
        const facts = (bytes: Uint8Array | null) => ({
          finalUrl, bytes, contentType: resp.headers.get("content-type"),
          contentTypeOptions: resp.headers.get(KITESURF_NOSNIFF_HEADER),
          corsVerdict: resp.headers.get(KITESURF_CORS_VERDICT_HEADER),
        });
        const streamGate = async (body: ReadableStream<Uint8Array> | null): Promise<CachedStylesheet | null> => {
          if (!styleCtx) return null;
          if (styleReq.integrity !== null) {
            await body?.cancel().catch(() => {});
            return refusal(styleKey, { reason: "sri-mismatch", message: "Stylesheet is too large to verify its integrity." });
          }
          const after = await styleAfterFetch(opts.pageOrigin, opts.quirksMode === true, styleReq, facts(null));
          if (!after.allowed) { await body?.cancel().catch(() => {}); return refusal(styleKey, after); }
          decisions.set(styleKey, { allowed: true, url: finalUrl, readable: after.readable === true });
          return null;
        };
        const readCap = Math.min(MAX_STYLESHEET_BYTES, MAX_PREFETCH_TOTAL_BYTES);
        if (declaredOverCap(resp.headers, readCap) || batchBytes >= MAX_PREFETCH_TOTAL_BYTES) {
          const blocked = await streamGate(resp.body);
          if (blocked) return blocked;
          if (!resp.body) {
            return {
              status: resp.status,
              headers: respHeaders,
              bytes: new Uint8Array(0),
              stream: null,
            };
          }
          return {
            status: resp.status,
            headers: respHeaders,
            bytes: null,
            stream: ownStream(resp.body, 0),
          };
        }
        const got = await readCappedBudgeted(
          resp.body ? abortableBody(resp.body, entryAbort.signal) : null,
          readCap,
          opts.connectionId,
          MAX_CONNECTION_READ_BYTES,
          (delta) => {
            batchBytes += delta;
            chargedBatch += delta;
            return batchBytes <= MAX_PREFETCH_TOTAL_BYTES;
          },
        );
        if (got.bytes !== null) {
          if (cancelled || entryAbort.signal.aborted) return null;
          if (styleCtx) {
            const after = await styleAfterFetch(opts.pageOrigin, opts.quirksMode === true, styleReq, facts(got.bytes));
            if (!after.allowed) return refusal(styleKey, after);
            decisions.set(styleKey, { allowed: true, url: finalUrl, body: styleDecoder.decode(got.bytes),
              readable: after.readable === true,
              ...(after.reportOnly === undefined ? {} : { reportOnly: after.reportOnly }) });
          }
          kept = true;
          return { status: resp.status, headers: respHeaders, bytes: got.bytes, stream: null };
        }
        if (got.failure === "error") {
          await got.rest.cancel().catch(() => {});
          return null;
        }
        // Over readCap, batch budget, or connection budget: hand the page the in-flight response
        // as a stream (replayed chunks plus unread tail) so it is never fetched a second time.
        if (cancelled || entryAbort.signal.aborted) {
          await got.rest.cancel().catch(() => {});
          return null;
        }
        const blockedStream = await streamGate(got.rest);
        if (blockedStream) return blockedStream;
        kept = true;
        return {
          status: resp.status,
          headers: respHeaders,
          bytes: null,
          stream: ownStream(got.rest, chargedBatch),
        };
      } catch {
        return null;
      } finally {
        if (!kept && chargedBatch > 0) batchBytes -= chargedBatch;
        clearTimeout(timer);
        controller.signal.removeEventListener("abort", onParentAbort);
        if (entryAborts.get(key) === entryAbort) entryAborts.delete(key);
        releaseSlot();
      }
    })();
    entries.set(key, promise);
  };

  const addScript = (script: ScannedEarlyScript): void => {
    if (cancelled) return;
    if (script.kind === "module") {
      addFetch("Module", script.url, "cors", { nonce: script.nonce });
      return;
    }
    if (earlyScripts.has(script.url)) return;
    const d: ParentScriptDescriptor = {
      src: script.url,
      kind: "classic",
      defer: script.defer,
      async: script.async,
      body: "",
      crossOrigin: script.crossOrigin,
      integrity: script.integrity,
      nonce: script.nonce,
    };
    const abort = new AbortController();
    const priority = script.async ? 4 : script.defer ? 3 : 0;
    const promise = (async () => {
      if (!(await acquireSlot(abort.signal, priority))) return d;
      try {
        const gate = scriptGate();
        const decision = await checkScriptBeforeFetch(gate, {
          url: script.url,
          integrity: script.integrity,
          nonce: script.nonce,
          module: false,
        });
        if (!decision.allowed) {
          d.blocked = {
            reason: decision.reason ?? "csp",
            message: decision.message ?? "blocked by policy",
          };
          return d;
        }
        if (decision.upgradeTo) d.resolvedSrc = decision.upgradeTo;
        return (
          (
            await prefetchExternalScripts({
              descriptors: [d],
              pageUrl: opts.pageUrl,
              connectionId: opts.connectionId,
              mainFrameId: opts.mainFrameId,
              mainLoaderId: opts.mainLoaderId,
              extraHeaders: opts.extraHeaders,
              cookieKey: opts.cookieKey,
              baseUrl: opts.pageUrl,
              sandboxOutbound: opts.sandboxOutbound,
              signal: abort.signal,
              gate,
              initiator: "parser",
              networkHoldKey: deferEvents ? opts.networkHoldKey : undefined,
            })
          )[0] ?? d
        );
      } finally {
        releaseSlot();
      }
    })().catch(() => d);
    earlyScripts.set(script.url, { promise, abort });
  };

  const takeScript = (
    descriptor: ParentScriptDescriptor,
    baseUrl: string,
  ): Promise<ParentScriptDescriptor | null> | null => {
    const resolved = resolveScriptUrl(descriptor.src ?? "", baseUrl);
    for (const key of [descriptor.resolvedSrc, resolved]) {
      if (!key) continue;
      const entry = earlyScripts.get(key);
      if (!entry) continue;
      earlyScripts.delete(key);
      return entry.promise;
    }
    return null;
  };

  const takeModule = (url: string): Promise<Response | null> | null => {
    const key = keyOf("Module", url, "cors");
    const pending = entries.get(key);
    if (!pending) return null;
    entries.delete(key);
    return pending.then((cached) => {
      if (!cached?.bytes) return null;
      return rpcSafeResponse(
        new Response(cached.bytes, { status: cached.status, headers: cached.headers }),
      );
    });
  };

  const lazyStyleFetch = (url: string, corsMode: "cors" | "no-cors"): Promise<Response | null> | null => {
    const ctx = scriptGate();
    let crossOrigin = true;
    try { crossOrigin = opts.pageOrigin === "" || new URL(url).origin !== opts.pageOrigin; } catch {}
    if (!styleBlocked() && !crossOrigin) return null;
    return (async (): Promise<Response | null> => {
      const req = styleRequest(url, corsMode);
      const key = decisionKey(url, corsMode);
      const deny = (decision: { reason?: string; message?: string; reportOnly?: string }): Response => {
        refusal(key, decision);
        return rpcSafeResponse(new Response(null, { status: 403 }));
      };
      const before = await styleBeforeFetch(ctx, req);
      if (!before.allowed) return deny(before);
      const headers: Record<string, string> = {
        "x-kitesurf-resource-type": "Stylesheet", "x-kitesurf-initiator": "parser",
        "x-kitesurf-allow-cross-origin": "1", "x-kitesurf-credentials": "same-origin",
        "x-kitesurf-stylesheet-cors": corsMode,
        ...(opts.connectionId ? { "x-kitesurf-connection-id": opts.connectionId } : {}),
        ...(opts.mainFrameId ? { "x-kitesurf-frame-id": opts.mainFrameId } : {}),
        ...(opts.cookieKey ? { "x-kitesurf-cookie-key": opts.cookieKey } : {}),
      };
      const redirectRefusal: { decision: { reason?: string; message?: string } | null } = { decision: null };
      const walk = await walkRedirects({ url: before.upgradeTo ?? url, headers,
        taintOriginFrom: opts.pageOrigin || undefined, fetchHop: (hopReq) => getOutbound().fetch(hopReq),
        checkRedirect: styleRedirectCheck(ctx, req, (d) => { redirectRefusal.decision = d; }) });
      if (!walk.ok) return redirectRefusal.decision ? deny(redirectRefusal.decision) : null;
      const resp = walk.response;
      const got = await readCapped(resp.body ? abortableBody(resp.body, controller.signal) : null, MAX_DOCUMENT_BYTES);
      if (got.bytes === null) { await got.rest.cancel().catch(() => {}); return null; }
      const after = await styleAfterFetch(opts.pageOrigin, opts.quirksMode === true, req, {
        finalUrl: walk.finalUrl, bytes: got.bytes, contentType: resp.headers.get("content-type"),
        contentTypeOptions: resp.headers.get(KITESURF_NOSNIFF_HEADER),
        corsVerdict: resp.headers.get(KITESURF_CORS_VERDICT_HEADER),
      });
      if (!after.allowed) return deny(after);
      decisions.set(key, { allowed: true, url: walk.finalUrl, body: styleDecoder.decode(got.bytes), readable: after.readable === true });
      return rpcSafeResponse(new Response(got.bytes.byteLength > 0 ? got.bytes : null, {
        status: resp.status, headers: extractStylesheetHeaders(resp),
      }));
    })().catch(() => null);
  };

  const addLinks = (links: readonly ScannedStylesheetLink[]): void => {
    for (const link of links) {
      addFetch("Stylesheet", link.url, link.corsMode, {
        nonce: link.nonce ?? null,
        integrity: link.integrity ?? null,
      });
    }
  };

  return {
    hasEntries(): boolean {
      return entries.size > 0 || earlyScripts.size > 0;
    },
    addLinks,
    addResource(kind, url, corsMode) {
      addFetch(kind, url, corsMode);
    },
    addScript,
    addMetaCsp(policy) {
      if (policy) metaCsp.push(policy);
    },
    parserStyles(): readonly ParserStyleDecision[] {
      return parserStyleDecisions;
    },
    styleDecisions(): ReadonlyMap<string, ResourceDecision> {
      return decisions;
    },
    takeScript,
    takeModule,
    finalize(links, cspHeaders, extra = {}) {
      deferEvents = false;
      for (const policy of extra.metaCsp ?? []) if (policy) metaCsp.push(policy);
      for (const decision of extra.parserStyles ?? []) parserStyleDecisions.push(decision);
      const combinedCsp = [...opts.cspHeaders, ...cspHeaders, ...metaCsp];
      const fontBlocked = combinedCsp.some((policy) =>
        /\b(?:font-src|default-src)\b/i.test(policy),
      );
      const keep = new Set<string>();
      for (const link of links) {
        if (connectionId && anyInterceptionMatches(connectionId, link.url, "Stylesheet")) continue;
        keep.add(keyOf("Stylesheet", link.url, link.corsMode));
      }
      for (const link of extra.modules ?? []) {
        if (!scriptCspAllows(link.url, link.nonce ?? null)) continue;
        if (connectionId && anyInterceptionMatches(connectionId, link.url, "Script")) continue;
        keep.add(keyOf("Module", link.url, "cors"));
      }
      if (!fontBlocked) {
        for (const link of extra.fonts ?? []) {
          if (connectionId && anyInterceptionMatches(connectionId, link.url, "Font")) continue;
          keep.add(keyOf("Font", link.url, link.corsMode));
        }
      }
      for (const key of [...entries.keys()]) {
        if (!keep.has(key)) cancelEntry(key);
      }
      for (const link of links) {
        if (keep.has(keyOf("Stylesheet", link.url, link.corsMode))) {
          addFetch("Stylesheet", link.url, link.corsMode, {
            nonce: link.nonce ?? null,
            integrity: link.integrity ?? null,
          });
        }
      }
      for (const link of extra.modules ?? []) {
        if (keep.has(keyOf("Module", link.url, "cors"))) {
          addFetch("Module", link.url, "cors", { nonce: link.nonce ?? null });
        }
      }
      if (extra.scripts) {
        const byUrl = new Map(extra.scripts.map((s) => [s.url, s]));
        for (const [url, entry] of [...earlyScripts]) {
          const script = byUrl.get(url);
          if (!script || !scriptCspAllows(url, script.nonce)) {
            entry.abort.abort();
            earlyScripts.delete(url);
          }
        }
        for (const script of extra.scripts) {
          if (scriptCspAllows(script.url, script.nonce) && !earlyScripts.has(script.url)) {
            addScript(script);
          }
        }
      }
      if (!fontBlocked) {
        for (const link of extra.fonts ?? []) {
          if (keep.has(keyOf("Font", link.url, link.corsMode))) {
            addFetch("Font", link.url, link.corsMode);
          }
        }
      }
      return entries.size > 0;
    },
    take(req: SessionOutboundRequest): Promise<Response | null> | null {
      if (req.method !== "GET") return null;
      if (requestHeader(req.headers, "x-kitesurf-initiator") !== "parser") return null;
      const resourceType = requestHeader(req.headers, "x-kitesurf-resource-type");
      let key: string;
      let corsMode: "cors" | "no-cors" = "no-cors";
      if (resourceType === "Stylesheet") {
        if (requestHeader(req.headers, "x-kitesurf-credentials") !== "same-origin") return null;
        const rawCors = requestHeader(req.headers, "x-kitesurf-stylesheet-cors");
        corsMode = rawCors === "cors" ? "cors" : "no-cors";
        key = keyOf("Stylesheet", req.url, corsMode);
      } else if (resourceType === "Font") {
        key = keyOf("Font", req.url, "no-cors");
      } else {
        return null;
      }
      const pending = entries.get(key);
      if (!pending) {
        return resourceType === "Stylesheet" ? lazyStyleFetch(req.url, corsMode) : null;
      }
      entries.delete(key);
      return pending.then((cached) => {
        if (!cached) return null;
        const body = cached.stream ?? (cached.bytes.byteLength > 0 ? cached.bytes : null);
        return rpcSafeResponse(
          new Response(body, { status: cached.status, headers: cached.headers }),
        );
      });
    },
    cancel(): void {
      cancelAll();
    },
  };
}

/** Lets the module walker consume a module fetch that started during the document download. */
export function withPrefetchedModules(
  inner: SandboxOutboundOverride,
  take: (url: string) => Promise<Response | null> | null,
): SandboxOutboundOverride {
  return {
    ...inner,
    parent(props) {
      const fetcher = inner.parent(props);
      return new Proxy(fetcher, {
        get(target, prop) {
          if (prop === "fetch") {
            return (input: RequestInfo | URL, init?: RequestInit): Promise<Response> => {
              const req = input instanceof Request ? input : new Request(input, init);
              const hit = take(req.url);
              if (hit) return hit.then((resp) => resp ?? target.fetch(req));
              return target.fetch(req);
            };
          }
          const value = Reflect.get(target, prop);
          return typeof value === "function" ? value.bind(target) : value;
        },
      });
    },
  };
}

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Prefetches render-blocking <link rel="stylesheet"> resources during Page.navigate
// in parallel with script prefetching and module walking, handing completed responses
// once to PageScript's session outbound.

import type { SessionOutboundRequest } from "@kitesurf/jsrpc-types/page-script";
import { anyInterceptionMatches } from "../cdp/fetch-interception.ts";
import {
  declaredOverCap,
  MAX_CONNECTION_READ_BYTES,
  MAX_STYLESHEET_BYTES,
  readCappedBudgeted,
} from "../read-capped.ts";
import { rpcSafeResponse, type SandboxOutboundOverride } from "./outbound.ts";

const MAX_PREFETCH_STYLESHEETS = 24;
const MAX_PRELOAD_SCRIPTS = 48;
const MAX_PREFETCH_TOTAL_BYTES = 4 * 1024 * 1024;
const MAX_PREFETCH_CONCURRENCY = 8;
const PREFETCH_TIMEOUT_MS = 10_000;
const MAX_SCAN_HTML_CHARS = 4 * 1024 * 1024;

export interface ScannedStylesheetLink {
  url: string;
  corsMode: "cors" | "no-cors";
}

export interface PrefetchedStylesheets {
  take(req: SessionOutboundRequest): Promise<Response | null> | null;
  cancel(): void;
}

export interface EarlyStylesheetPrefetch extends PrefetchedStylesheets {
  addLinks(links: readonly ScannedStylesheetLink[]): void;
  /** Adopts the final list, cancels other entries and stops deferring Network events. */
  finalize(links: readonly ScannedStylesheetLink[], cspHeaders: readonly string[]): boolean;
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
  let pos = 5; // skip "<link" or "<meta"
  const len = tag.length;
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

const TAG_OPEN_RE = /<(link|meta|base)(?=[\t\n\f\r />])/gi;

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
  private metaCspSeen = false;
  private pending: LinkScanPending | null = null;
  private retryAt = 0;

  constructor(
    private readonly visit: (attrs: Map<string, string>) => boolean | void,
    private readonly onMetaCsp?: () => boolean | void,
    private readonly onBase?: (href: string) => void,
  ) {}

  get sawMetaCsp(): boolean {
    return this.metaCspSeen;
  }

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
      const gt = findTagEnd(html, pos + 5, limit);
      if (gt < 0) {
        if (!done) {
          this.cursor = pos;
          this.searchFrom = pos;
          this.enterRetry("tag", html.length - pos);
          return;
        }
        break;
      }
      cursor = gt + 1;
      const attrs = parseTagAttributes(html.slice(pos, gt + 1));
      if (rawName === "meta") {
        if ((attrs.get("http-equiv") ?? "").trim().toLowerCase() === "content-security-policy") {
          this.metaCspSeen = true;
          if (this.onMetaCsp?.() === false) {
            this.stopped = true;
            return;
          }
        }
      } else if (rawName === "base") {
        const href = attrs.get("href");
        if (href !== undefined) this.onBase?.(href);
      } else if (this.visit(attrs) === false) {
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

function forEachLinkTag(html: string, visit: (attrs: Map<string, string>) => boolean | void): void {
  new LinkTagScanner(visit).scan(html);
}

export interface ScannedLinkPrefetches {
  stylesheets: ScannedStylesheetLink[];
  preloadScripts: string[];
}

export class LinkPrefetchCollector {
  readonly stylesheets: ScannedStylesheetLink[] = [];
  readonly preloadScripts: string[] = [];
  private readonly seenStylesheets = new Set<string>();
  private readonly seenPreloads = new Set<string>();
  private hasBase = false;

  constructor(
    private baseUrl: string,
    private readonly onStylesheet?: (link: ScannedStylesheetLink) => void,
  ) {}

  /** Only the first base of a document counts, and only for the links after it. */
  setBase(baseUrl: string): void {
    if (this.hasBase) return;
    this.hasBase = true;
    this.baseUrl = baseUrl;
  }

  visit(attrs: Map<string, string>): boolean {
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
          const link = { url: resolved, corsMode };
          this.stylesheets.push(link);
          this.onStylesheet?.(link);
        }
      }
    }
    if (
      this.preloadScripts.length < MAX_PRELOAD_SCRIPTS &&
      relTokens.includes("preload") &&
      (attrs.get("as") ?? "").trim().toLowerCase() === "script"
    ) {
      const resolved = resolveHttpLinkUrl(attrs.get("href"), this.baseUrl);
      if (resolved && !this.seenPreloads.has(resolved)) {
        this.seenPreloads.add(resolved);
        this.preloadScripts.push(resolved);
      }
    }
    return !(
      this.stylesheets.length >= MAX_PREFETCH_STYLESHEETS &&
      this.preloadScripts.length >= MAX_PRELOAD_SCRIPTS
    );
  }
}

/**
 * Extracts render-blocking stylesheets and `<link rel="preload" as="script">` URLs in document
 * order, skipping comments, quoted attributes, and rawtext/RCDATA/template/noscript blocks.
 */
export function scanLinkPrefetches(html: string, baseUrl: string): ScannedLinkPrefetches {
  const collector = new LinkPrefetchCollector(baseUrl);
  forEachLinkTag(html, (attrs) => collector.visit(attrs));
  return { stylesheets: collector.stylesheets, preloadScripts: collector.preloadScripts };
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
  if (cspMayRestrictStyles(opts.cspHeaders)) return null;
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
  };
  let deferEvents = opts.networkHoldKey !== undefined;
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
  let cancelled = false;
  let batchBytes = 0;
  let active = 0;
  let started = 0;
  const waiters: Array<() => void> = [];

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

  const acquireSlot = async (signal: AbortSignal): Promise<boolean> => {
    if (controller.signal.aborted || signal.aborted) return false;
    if (active < MAX_PREFETCH_CONCURRENCY) {
      active++;
      return true;
    }
    await new Promise<void>((resolve) => {
      const onAbort = () => resolve();
      controller.signal.addEventListener("abort", onAbort, { once: true });
      signal.addEventListener("abort", onAbort, { once: true });
      waiters.push(() => {
        controller.signal.removeEventListener("abort", onAbort);
        signal.removeEventListener("abort", onAbort);
        resolve();
      });
    });
    if (controller.signal.aborted || signal.aborted) return false;
    active++;
    return true;
  };
  const releaseSlot = (): void => {
    active--;
    const next = waiters.shift();
    if (next) next();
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
    controller.abort();
  };

  const addLink = (link: ScannedStylesheetLink): void => {
    if (cancelled) return;
    if (cspMayRestrictStyles(opts.cspHeaders)) return;
    if (started >= MAX_PREFETCH_STYLESHEETS) return;
    const { url, corsMode } = link;
    const key = `${url}\0${corsMode}`;
    if (entries.has(key)) return;
    if (connectionId && anyInterceptionMatches(connectionId, url, "Stylesheet")) return;
    started += 1;
    const entryAbort = new AbortController();
    entryAborts.set(key, entryAbort);
    const headers: Record<string, string> = {
      "x-kitesurf-resource-type": "Stylesheet",
      "x-kitesurf-initiator": "parser",
      "x-kitesurf-allow-cross-origin": "1",
      "x-kitesurf-stylesheet-cors": corsMode,
      // Match PageScript's trustedFetch default so cross-origin <link crossorigin> never sends
      // jar cookies and gets accepted under wildcard ACAO.
      "x-kitesurf-credentials": "same-origin",
    };
    if (opts.connectionId) headers["x-kitesurf-connection-id"] = opts.connectionId;
    if (opts.mainFrameId) headers["x-kitesurf-frame-id"] = opts.mainFrameId;
    if (opts.cookieKey) headers["x-kitesurf-cookie-key"] = opts.cookieKey;

    const promise = (async (): Promise<CachedStylesheet | null> => {
      if (!(await acquireSlot(entryAbort.signal))) return null;
      const onParentAbort = () => entryAbort.abort();
      controller.signal.addEventListener("abort", onParentAbort, { once: true });
      const timer = setTimeout(() => entryAbort.abort(), PREFETCH_TIMEOUT_MS);
      let chargedBatch = 0;
      let kept = false;
      try {
        const resp = await getOutbound().fetch(
          new Request(url, {
            method: "GET",
            headers,
            redirect: "manual",
            signal: entryAbort.signal,
          }),
        );
        const respHeaders = extractStylesheetHeaders(resp);
        const readCap = Math.min(MAX_STYLESHEET_BYTES, MAX_PREFETCH_TOTAL_BYTES);
        if (declaredOverCap(resp.headers, readCap) || batchBytes >= MAX_PREFETCH_TOTAL_BYTES) {
          if (cancelled || entryAbort.signal.aborted) {
            await resp.body?.cancel().catch(() => {});
            return null;
          }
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
          resp.body,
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

  const addLinks = (links: readonly ScannedStylesheetLink[]): void => {
    for (const link of links) addLink(link);
  };

  return {
    hasEntries(): boolean {
      return entries.size > 0;
    },
    addLinks,
    finalize(links: readonly ScannedStylesheetLink[], cspHeaders: readonly string[]): boolean {
      deferEvents = false;
      if (cspMayRestrictStyles(cspHeaders)) {
        cancelAll();
        return false;
      }
      const keep = new Set<string>();
      for (const link of links) {
        if (connectionId && anyInterceptionMatches(connectionId, link.url, "Stylesheet")) continue;
        keep.add(`${link.url}\0${link.corsMode}`);
      }
      for (const key of [...entries.keys()]) {
        if (!keep.has(key)) cancelEntry(key);
      }
      for (const link of links) {
        if (keep.has(`${link.url}\0${link.corsMode}`)) addLink(link);
      }
      return entries.size > 0;
    },
    take(req: SessionOutboundRequest): Promise<Response | null> | null {
      if (req.method !== "GET") return null;
      if (requestHeader(req.headers, "x-kitesurf-resource-type") !== "Stylesheet") return null;
      if (requestHeader(req.headers, "x-kitesurf-initiator") !== "parser") return null;
      if (requestHeader(req.headers, "x-kitesurf-credentials") !== "same-origin") return null;
      const rawCors = requestHeader(req.headers, "x-kitesurf-stylesheet-cors");
      const corsMode = rawCors === "cors" ? "cors" : "no-cors";
      const key = `${req.url}\0${corsMode}`;
      const pending = entries.get(key);
      if (!pending) return null;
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

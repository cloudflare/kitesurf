// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// HTML shared declarative refresh steps for <meta http-equiv="refresh">.
// https://html.spec.whatwg.org/multipage/semantics.html#shared-declarative-refresh-steps

const ALLOWED_REFRESH_PROTOCOLS = new Set(["http:", "https:"]);
const MAX_REFRESH_DELAY_MS = 2_147_483_647;

export interface ParsedMetaRefresh {
  delaySeconds: number;
  url: string;
}

export interface MetaElementLike {
  readonly tagName?: string | null;
  readonly isConnected?: boolean;
  readonly ownerDocument?: unknown;
  getAttribute?: (name: string) => string | null;
  getRootNode?: () => unknown;
}

export interface MetaRefreshDocumentLike {
  readonly baseURI?: string | null;
  querySelectorAll?: (selector: string) => ArrayLike<MetaElementLike> | Iterable<MetaElementLike>;
}

export interface MetaRefreshControllerOptions {
  scheduleTimer: (callback: () => void, delayMs: number) => unknown;
  clearTimer: (handle: unknown) => void;
  onNavigate: (url: string) => void;
  isClosed?: () => boolean;
}

export interface MetaRefreshController {
  processDocument(doc: MetaRefreshDocumentLike | null, currentUrl: string): boolean;
  processElement(
    element: MetaElementLike | null | undefined,
    doc: MetaRefreshDocumentLike | null,
    currentUrl: string,
  ): boolean;
  cancel(markNavigated?: boolean): void;
  reset(): void;
  readonly willRefresh: boolean;
}

function isAsciiWhitespace(code: number): boolean {
  return code === 0x09 || code === 0x0a || code === 0x0c || code === 0x0d || code === 0x20;
}

function isAsciiDigit(code: number): boolean {
  return code >= 0x30 && code <= 0x39;
}

function skipAsciiWhitespace(input: string, startPos: number): number {
  let pos = startPos;
  while (pos < input.length && isAsciiWhitespace(input.charCodeAt(pos))) {
    pos++;
  }
  return pos;
}

function unquoteRefreshUrl(input: string, startPos: number): string {
  let pos = startPos;
  let quote = 0;
  if (pos < input.length) {
    const ch = input.charCodeAt(pos);
    if (ch === 0x27 || ch === 0x22) {
      quote = ch;
      pos++;
    }
  }
  const rest = input.slice(pos);
  if (quote === 0) return rest;
  const endQuote = rest.indexOf(String.fromCharCode(quote));
  return endQuote >= 0 ? rest.slice(0, endQuote) : rest;
}

function matchUrlPrefixEnd(input: string, startPos: number): number {
  let pos = startPos + 1;
  const second = input.charCodeAt(pos);
  if (second !== 0x52 && second !== 0x72) return -1;
  pos++;
  const third = input.charCodeAt(pos);
  if (third !== 0x4c && third !== 0x6c) return -1;
  pos++;
  pos = skipAsciiWhitespace(input, pos);
  if (pos >= input.length || input.charCodeAt(pos) !== 0x3d) return -1;
  return skipAsciiWhitespace(input, pos + 1);
}

function extractRefreshUrlString(input: string, startPos: number): string {
  const first = input.charCodeAt(startPos);
  if (first !== 0x55 && first !== 0x75) {
    return unquoteRefreshUrl(input, startPos);
  }
  const afterEquals = matchUrlPrefixEnd(input, startPos);
  if (afterEquals < 0) return input.slice(startPos);
  return unquoteRefreshUrl(input, afterEquals);
}

function resolveSafeRefreshUrl(rawUrl: string, baseUrl: string): string | null {
  let parsed: URL;
  try {
    parsed = baseUrl ? new URL(rawUrl, baseUrl) : new URL(rawUrl);
  } catch {
    return null;
  }
  if (!ALLOWED_REFRESH_PROTOCOLS.has(parsed.protocol)) return null;
  return parsed.href;
}

/** Clamps declarative refresh seconds to a safe 32-bit timer millisecond delay. */
export function refreshDelayMs(delaySeconds: number): number {
  if (!Number.isFinite(delaySeconds) || delaySeconds <= 0) return 0;
  const ms = delaySeconds * 1000;
  return ms >= MAX_REFRESH_DELAY_MS ? MAX_REFRESH_DELAY_MS : ms;
}

/** Parses a `<meta http-equiv="refresh">` `content` value per HTML shared declarative refresh. */
export function parseMetaRefreshContent(
  content: string,
  baseUrl: string,
  currentUrl: string,
): ParsedMetaRefresh | null {
  if (typeof content !== "string" || content.length === 0) return null;

  let pos = skipAsciiWhitespace(content, 0);
  if (pos >= content.length) return null;

  const digitsStart = pos;
  while (pos < content.length && isAsciiDigit(content.charCodeAt(pos))) {
    pos++;
  }
  const timeString = content.slice(digitsStart, pos);

  let delaySeconds = 0;
  if (timeString.length === 0) {
    if (content.charCodeAt(pos) !== 0x2e) return null;
  } else {
    delaySeconds = Number.parseInt(timeString, 10);
    if (!Number.isFinite(delaySeconds) || delaySeconds < 0) return null;
  }

  // Ignore any fractional digits and dots after the integer delay.
  while (pos < content.length) {
    const ch = content.charCodeAt(pos);
    if (!isAsciiDigit(ch) && ch !== 0x2e) break;
    pos++;
  }

  if (pos >= content.length) {
    const url = resolveSafeRefreshUrl(currentUrl, "");
    return url === null ? null : { delaySeconds, url };
  }

  const delim = content.charCodeAt(pos);
  if (delim !== 0x3b && delim !== 0x2c && !isAsciiWhitespace(delim)) {
    return null;
  }

  pos = skipAsciiWhitespace(content, pos);
  if (pos < content.length) {
    const sep = content.charCodeAt(pos);
    if (sep === 0x3b || sep === 0x2c) pos++;
  }
  pos = skipAsciiWhitespace(content, pos);

  if (pos >= content.length) {
    const url = resolveSafeRefreshUrl(currentUrl, "");
    return url === null ? null : { delaySeconds, url };
  }

  const rawUrl = extractRefreshUrlString(content, pos);
  const url = resolveSafeRefreshUrl(rawUrl, baseUrl || currentUrl);
  if (url === null) return null;
  return { delaySeconds, url };
}

function isRefreshMetaElement(element: MetaElementLike): boolean {
  if (String(element.tagName ?? "").toUpperCase() !== "META") return false;
  const httpEquiv = element.getAttribute?.("http-equiv");
  return typeof httpEquiv === "string" && httpEquiv.toLowerCase() === "refresh";
}

function isInDocumentTree(element: MetaElementLike, doc: MetaRefreshDocumentLike): boolean {
  if (element.isConnected === false) return false;
  if (element.ownerDocument !== undefined && element.ownerDocument !== doc) return false;
  if (typeof element.getRootNode === "function" && element.getRootNode() !== doc) return false;
  return true;
}

/** Tracks per-document declarative refresh state, selecting only the first valid refresh meta. */
export function createMetaRefreshController(
  options: MetaRefreshControllerOptions,
): MetaRefreshController {
  let willRefresh = false;
  let navigated = false;
  let timerHandle: unknown = null;
  let hasTimer = false;
  let generation = 0;

  const clearPendingTimer = (): void => {
    if (!hasTimer) return;
    const handle = timerHandle;
    timerHandle = null;
    hasTimer = false;
    try {
      options.clearTimer(handle);
    } catch {}
  };

  const scheduleRefresh = (parsed: ParsedMetaRefresh): boolean => {
    if (willRefresh || navigated || options.isClosed?.()) return false;
    willRefresh = true;
    const activeGeneration = generation;
    const delayMs = refreshDelayMs(parsed.delaySeconds);
    hasTimer = true;
    timerHandle = options.scheduleTimer(() => {
      if (generation !== activeGeneration || navigated || options.isClosed?.()) return;
      timerHandle = null;
      hasTimer = false;
      options.onNavigate(parsed.url);
    }, delayMs);
    return true;
  };

  const processElement = (
    element: MetaElementLike | null | undefined,
    doc: MetaRefreshDocumentLike | null,
    currentUrl: string,
  ): boolean => {
    if (willRefresh || navigated || options.isClosed?.() || !element || !doc) return false;
    if (!isRefreshMetaElement(element)) return false;
    if (!isInDocumentTree(element, doc)) return false;
    const content = element.getAttribute?.("content");
    if (typeof content !== "string" || content.length === 0) return false;
    const baseUrl =
      typeof doc.baseURI === "string" && doc.baseURI.length > 0 ? doc.baseURI : currentUrl;
    const parsed = parseMetaRefreshContent(content, baseUrl, currentUrl);
    if (!parsed) return false;
    return scheduleRefresh(parsed);
  };

  const processDocument = (doc: MetaRefreshDocumentLike | null, currentUrl: string): boolean => {
    if (willRefresh || navigated || options.isClosed?.() || !doc) return false;
    if (typeof doc.querySelectorAll !== "function") return false;
    let metas: ArrayLike<MetaElementLike> | Iterable<MetaElementLike>;
    try {
      metas = doc.querySelectorAll("meta[http-equiv]");
    } catch {
      return false;
    }
    for (const element of Array.from(metas)) {
      if (processElement(element, doc, currentUrl)) return true;
    }
    return false;
  };

  const cancel = (markNavigated = true): void => {
    generation++;
    if (markNavigated) navigated = true;
    clearPendingTimer();
  };

  const reset = (): void => {
    generation++;
    willRefresh = false;
    navigated = false;
    clearPendingTimer();
  };

  return {
    processDocument,
    processElement,
    cancel,
    reset,
    get willRefresh(): boolean {
      return willRefresh;
    },
  };
}

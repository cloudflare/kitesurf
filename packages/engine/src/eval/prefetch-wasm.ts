// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Finds and preloads bounded WebAssembly modules referenced by page scripts.

import type { SandboxOutboundOverride } from "./outbound.ts";
import { localTraceParentProps } from "../tracing-local.ts";
import { readCappedBytes, readCappedText } from "../read-capped.ts";
import { walkRedirects } from "./redirect-walk.ts";

export interface WasmBakeManifestEntry {
  size: number;
  sha256: string;
  head16: string;
  tail16: string;
  bytesB64?: string;
}

export interface WasmBake {
  modules: Record<string, ArrayBuffer>;
  manifest: Record<string, WasmBakeManifestEntry>;
  errors: Record<string, string>;
}

const MAX_WASM_URLS = 8;
const MAX_WASM_LITERAL_RESOLUTIONS = 256;
const MAX_TOTAL_WASM_BYTES = 48 * 1024 * 1024;
const PREFETCH_WASM_DEADLINE_MS = 10_000;
const MAX_SINGLE_WASM_BYTES = MAX_TOTAL_WASM_BYTES;
const TINY_MODULE_MAX_BYTES = 64;
const MAX_INLINE_WASM_LABEL_PREFIX_CHARS = 24;
const MAX_WASM_LITERAL_SPECIFIER_CHARS = 512;
const MAX_BLOCKED_MESSAGE_BYTES = 4 * 1024;

const WASM_LITERAL_RE = new RegExp(
  "[\"'`]([^\"'`\\s]{1," + MAX_WASM_LITERAL_SPECIFIER_CHARS + "}\\.wasm)[\"'`]",
  "g",
);

const INLINE_WASM_B64_PREFIX = "AGFzbQEAAAA";
const INLINE_WASM_B64_RE = new RegExp(
  "[\"'`](" + INLINE_WASM_B64_PREFIX + "[A-Za-z0-9+/]*={0,2})[\"'`]",
  "g",
);
const MIN_WASM_BYTES = 8;

// Wasm modules written as string literals, `"\x00\x61\x73\x6d…"`, as the wasm spec-test scripts
// build them. The harness that compiles them is usually a different script, so the `WebAssembly`
// gate looks at the whole page. One spec-test page has up to 2,558 such literals, about 560 KB.
// The scan keeps twice what the bake takes, so literals that fail to validate leave room.
const WASM_MAGIC = "\0asm";
// A magic byte in each spelling the decoder reads: `\xHH`, `\uHHHH`, `\u{H…}` or the raw char.
function magicByteRe(hex: string, raw: string): string {
  const h = hex.replace(/[a-f]/g, (c) => `[${c}${c.toUpperCase()}]`);
  const braced = hex === "00" ? "0+" : "0*" + h;
  return String.raw`(?:\\x${h}|\\u00${h}|\\u\{${braced}\}|${raw})`;
}
const LINE_CONTINUATIONS = String.raw`(?:\\(?:\r\n?|[\n\u2028\u2029]))*`;
// A quote that opens a literal whose value starts with the magic. The magic's text holds no
// quote, so the lookaheads from different quotes read disjoint text.
const STRING_WASM_START_RE = new RegExp(
  "[\"'\\x60](?=" +
    LINE_CONTINUATIONS +
    magicByteRe("00", String.raw`\\0|\x00`) +
    LINE_CONTINUATIONS +
    magicByteRe("61", "a") +
    LINE_CONTINUATIONS +
    magicByteRe("73", "s") +
    LINE_CONTINUATIONS +
    magicByteRe("6d", "m") +
    ")",
  "g",
);
// One escape: `\xHH`, `\uHHHH`, `\u{H…}`, `\0`, a line continuation or `\c`. A bare backslash
// is left over only by a malformed escape or legacy octal.
const STRING_ESCAPE_RE =
  /\\(?:x([0-9a-fA-F]{2})|u([0-9a-fA-F]{4})|u\{([0-9a-fA-F]+)\}|(0)(?![0-7])|(\r\n?|[\n\u2028\u2029])|([^xu0-7]))|\\/g;
const NON_LATIN1_RE = /[^\x00-\xff]/;
// The scan reads each character once; this cap bounds its CPU time per script. The largest
// spec-test script is 5.05 MB.
const MAX_STRING_WASM_SCAN_CHARS = 6 * 1024 * 1024;
const MAX_STRING_WASM_MODULES = 4096;
const MAX_STRING_WASM_BYTES = 8 * 1024 * 1024;
const MAX_STRING_WASM_SCAN_LITERALS = MAX_STRING_WASM_MODULES * 2;
const MAX_STRING_WASM_SCAN_BYTES = MAX_STRING_WASM_BYTES * 2;
const STRING_WASM_ERROR_KEY = "inline-wasm@string";

function inlineWasmKey(sha256: string): string {
  return "inline-wasm:sha256:" + sha256;
}

export function scanForInlineWasm(sources: Array<{ body: string }>): string[] {
  const found: string[] = [];
  const seen = new Set<string>();
  for (const { body } of sources) {
    if (!body || body.indexOf("WebAssembly") === -1) continue;
    if (body.indexOf(INLINE_WASM_B64_PREFIX) === -1) continue;
    INLINE_WASM_B64_RE.lastIndex = 0;
    let m: RegExpExecArray | null;
    while ((m = INLINE_WASM_B64_RE.exec(body)) !== null) {
      const lit = m[1];
      if (!lit || seen.has(lit)) continue;
      seen.add(lit);
      found.push(lit);
      if (found.length >= MAX_WASM_URLS) return found;
    }
  }
  return found;
}

interface StringWasmScan {
  found: Uint8Array[];
  // Decoded values as latin1 strings, to dedupe by content.
  seen: Set<string>;
  bytesLeft: number;
}

// The distinct string and template literals of the page's scripts whose value is a wasm binary,
// as bytes, in source order. This is a lexical scan, not a parse: a literal in a comment counts
// too. It costs bake budget and can hide a real literal, but never yields wrong bytes, because the
// bake validates each module and the page matches it by sha256.
export function scanForWasmStringLiterals(sources: Array<{ body: string }>): Uint8Array[] {
  if (!sources.some(({ body }) => !!body && body.indexOf("WebAssembly") !== -1)) return [];
  const scan: StringWasmScan = {
    found: [],
    seen: new Set(),
    bytesLeft: MAX_STRING_WASM_SCAN_BYTES,
  };
  for (const { body } of sources) {
    if (scan.found.length >= MAX_STRING_WASM_SCAN_LITERALS) break;
    if (scan.bytesLeft < MIN_WASM_BYTES) break;
    if (!body || body.length > MAX_STRING_WASM_SCAN_CHARS) continue;
    scanScriptForWasmStrings(body, scan);
  }
  return scan.found;
}

// Stops at the literal cap, and skips a literal longer than the bytes left. Each quote type has its
// own cursor at the end of its last literal, so a false start, as in a comment or a regex, hides
// only quotes of its own type, and each character is read once per type. The closing quote can
// open the next literal. Skipped quotes cost a bake, never wrong bytes.
function scanScriptForWasmStrings(body: string, scan: StringWasmScan): void {
  STRING_WASM_START_RE.lastIndex = 0;
  const resume = new Map<number, number>();
  let m: RegExpExecArray | null;
  try {
    while ((m = STRING_WASM_START_RE.exec(body)) !== null) {
      const quote = body.charCodeAt(m.index);
      if (m.index < (resume.get(quote) ?? 0)) continue;
      const stop = literalStop(body, m.index);
      resume.set(quote, stop);
      if (body.charCodeAt(stop) !== quote) continue;
      const value = decodeStringLiteral(body.slice(m.index + 1, stop));
      if (value === null || !value.startsWith(WASM_MAGIC) || scan.seen.has(value)) continue;
      if (value.length > scan.bytesLeft) continue;
      scan.seen.add(value);
      scan.bytesLeft -= value.length;
      const bytes = new Uint8Array(value.length);
      for (let i = 0; i < value.length; i++) bytes[i] = value.charCodeAt(i);
      scan.found.push(bytes);
      if (scan.found.length >= MAX_STRING_WASM_SCAN_LITERALS) return;
    }
  } catch {
    // A match that outgrows V8's regexp stack throws; keep what was found.
  }
}

// The index of the quote that closes the literal opened at `open`, or of the first character that
// cannot continue it: a raw line terminator, a template substitution or the end of the script.
function literalStop(body: string, open: number): number {
  const quote = body.charCodeAt(open);
  let i = open + 1;
  while (i < body.length) {
    const c = body.charCodeAt(i);
    if (c === quote || c === 0x0a || c === 0x0d) return i;
    if (quote === 0x60 && c === 0x24 && body.charCodeAt(i + 1) === 0x7b) return i;
    if (c !== 0x5c) i += 1;
    else i += body.charCodeAt(i + 1) === 0x0d && body.charCodeAt(i + 2) === 0x0a ? 3 : 2;
  }
  return body.length;
}

// The value of a literal's raw text, or null if an escape is malformed or legacy octal, or a code
// unit is above 0xFF.
function decodeStringLiteral(raw: string): string | null {
  let ok = true;
  const value = raw.replace(
    STRING_ESCAPE_RE,
    (_m, x?: string, u4?: string, braced?: string, zero?: string, eol?: string, c?: string) => {
      if (eol !== undefined) return "";
      if (zero !== undefined) return "\0";
      if (c !== undefined) {
        const i = "nrtbfv".indexOf(c);
        return i < 0 ? c : "\n\r\t\b\f\v".charAt(i);
      }
      const hex = x ?? u4 ?? braced;
      const unit = hex === undefined ? NaN : parseInt(hex, 16);
      if (!(unit <= 0xff)) ok = false;
      return ok ? String.fromCharCode(unit) : "";
    },
  );
  return ok && !NON_LATIN1_RE.test(value) ? value : null;
}

interface LiteralBakeBudget {
  modules: number;
  bytes: number;
}

// Validates one literal module and records it under its digest. Returns why it was skipped, or
// null once it is baked or was already baked.
async function bakeLiteralModule(
  u8: Uint8Array,
  bake: WasmBake,
  budget: LiteralBakeBudget,
): Promise<string | null> {
  if (budget.modules <= 0) return "skipped: wasm bake module-count cap reached";
  if (u8.length < MIN_WASM_BYTES) return "skipped: shorter than the wasm preamble";
  if (u8.length > budget.bytes) return "skipped: total .wasm bake budget exceeded";
  const whole = u8.byteOffset === 0 && u8.byteLength === u8.buffer.byteLength;
  const buf = whole && u8.buffer instanceof ArrayBuffer ? u8.buffer : u8.slice().buffer;
  try {
    if (
      typeof WebAssembly !== "undefined" &&
      typeof WebAssembly.validate === "function" &&
      !WebAssembly.validate(buf)
    ) {
      return "skipped: failed WebAssembly.validate";
    }
  } catch {}
  const sha = await sha256Hex(buf);
  const key = inlineWasmKey(sha);
  if (Object.prototype.hasOwnProperty.call(bake.modules, key)) return null;
  const bytes = new Uint8Array(buf);
  const entry: WasmBakeManifestEntry = {
    size: buf.byteLength,
    sha256: sha,
    head16: b64(bytes.subarray(0, 16)),
    tail16: b64(bytes.subarray(Math.max(0, bytes.length - 16))),
  };
  if (buf.byteLength <= TINY_MODULE_MAX_BYTES) entry.bytesB64 = b64(bytes);
  bake.modules[key] = buf;
  bake.manifest[key] = entry;
  budget.modules--;
  budget.bytes -= buf.byteLength;
  return null;
}

function bakedBytes(bake: WasmBake): number {
  let total = 0;
  for (const buf of Object.values(bake.modules)) total += buf.byteLength;
  return total;
}

export async function bakeInlineWasm(literals: string[], bake: WasmBake): Promise<WasmBake> {
  const budget: LiteralBakeBudget = {
    modules: MAX_WASM_URLS - Object.keys(bake.modules).length,
    bytes: MAX_TOTAL_WASM_BYTES - bakedBytes(bake),
  };
  for (const lit of literals) {
    const label = "inline-wasm@" + lit.slice(0, MAX_INLINE_WASM_LABEL_PREFIX_CHARS) + "…";
    try {
      const bin = atob(lit);
      const u8 = new Uint8Array(bin.length);
      for (let i = 0; i < bin.length; i++) u8[i] = bin.charCodeAt(i);
      const skipped = await bakeLiteralModule(u8, bake, budget);
      if (skipped) bake.errors[label] = skipped;
    } catch (err) {
      bake.errors[label] = err instanceof Error ? err.message : String(err);
    }
  }
  return bake;
}

/** Bakes wasm string literals; skips are summed under one error entry, not one per literal. */
export async function bakeWasmStringLiterals(
  literals: Uint8Array[],
  bake: WasmBake,
): Promise<WasmBake> {
  const budget: LiteralBakeBudget = {
    modules: MAX_STRING_WASM_MODULES,
    bytes: Math.min(MAX_STRING_WASM_BYTES, MAX_TOTAL_WASM_BYTES - bakedBytes(bake)),
  };
  const skips = new Map<string, number>();
  for (const lit of literals) {
    let skipped: string | null;
    try {
      skipped = await bakeLiteralModule(lit, bake, budget);
    } catch (err) {
      skipped = err instanceof Error ? err.message : String(err);
    }
    if (skipped) skips.set(skipped, (skips.get(skipped) ?? 0) + 1);
  }
  if (skips.size > 0) {
    bake.errors[STRING_WASM_ERROR_KEY] = [...skips]
      .map(([reason, count]) => `${count}× ${reason}`)
      .join("; ");
  }
  return bake;
}

function b64(bytes: Uint8Array): string {
  let s = "";
  for (const byte of bytes) s += String.fromCharCode(byte);
  return btoa(s);
}

function sha256Hex(buf: ArrayBuffer): Promise<string> {
  return crypto.subtle.digest("SHA-256", buf).then((d) => {
    const u8 = new Uint8Array(d);
    let hex = "";
    for (const byte of u8) hex += byte.toString(16).padStart(2, "0");
    return hex;
  });
}

const CONCAT_LOOKBEHIND_CHARS = 80;

// A leading-slash literal joined at runtime to a base URL (`base + "/x.wasm"` or a `.concat`
// argument) would resolve to a bogus page path, so the scan skips it.
function isConcatenatedWasmSuffix(body: string, quoteIndex: number, literal: string): boolean {
  if (!literal.startsWith("/")) return false;
  let i = quoteIndex - 1;
  while (i >= 0 && /\s/.test(body.charAt(i))) i--;
  if (i < 0) return false;
  const prev = body.charCodeAt(i);
  if (prev === 0x2b) return true;
  if (prev !== 0x2c) return false;
  return isConcatArgument(body, i);
}

function isConcatArgument(body: string, commaIndex: number): boolean {
  let depth = 0;
  const stop = Math.max(0, commaIndex - CONCAT_LOOKBEHIND_CHARS);
  for (let i = commaIndex - 1; i >= stop; i--) {
    const c = body.charCodeAt(i);
    if (c === 0x29 || c === 0x5d || c === 0x7d) {
      depth += 1;
    } else if (c === 0x28 || c === 0x5b || c === 0x7b) {
      if (depth > 0) {
        depth -= 1;
        continue;
      }
      if (c !== 0x28) return false;
      let nameEnd = i;
      while (nameEnd > stop && /\s/.test(body.charAt(nameEnd - 1))) nameEnd--;
      return body.slice(Math.max(stop, nameEnd - 7), nameEnd) === ".concat";
    }
  }
  return false;
}

export function scanForWasmUrls(sources: Array<{ body: string; baseUrl: string }>): string[] {
  const found: string[] = [];
  const seen = new Set<string>();
  let resolutions = 0;
  for (const { body, baseUrl } of sources) {
    if (!body || body.indexOf("WebAssembly") === -1) continue;
    const seenLiterals = new Set<string>();
    WASM_LITERAL_RE.lastIndex = 0;
    let m: RegExpExecArray | null;
    while ((m = WASM_LITERAL_RE.exec(body)) !== null) {
      const literal = m[1];
      if (!literal || seenLiterals.has(literal)) continue;
      if (isConcatenatedWasmSuffix(body, m.index, literal)) continue;
      if (resolutions >= MAX_WASM_LITERAL_RESOLUTIONS) {
        console.warn(
          `[kitesurf-wasm] MAX_WASM_LITERAL_RESOLUTIONS=${MAX_WASM_LITERAL_RESOLUTIONS} reached; ` +
            `later .wasm literals not prefetched`,
        );
        return found;
      }
      seenLiterals.add(literal);
      resolutions++;
      let abs: string;
      try {
        abs = new URL(literal, baseUrl || undefined).toString();
      } catch {
        continue;
      }
      if (!/^https?:/.test(abs)) continue;
      if (seen.has(abs)) continue;
      seen.add(abs);
      found.push(abs);
      if (found.length >= MAX_WASM_URLS) return found;
    }
  }
  return found;
}

interface PrefetchWasmModulesOptions {
  urls: string[];
  pageUrl: string;
  connectionId: string;
  mainFrameId?: string;
  mainLoaderId?: string;
  extraHeaders?: Record<string, string>;
  cookieKey: string;
  sandboxOutbound: SandboxOutboundOverride;
}

export async function prefetchWasmModules({
  urls,
  pageUrl,
  connectionId,
  mainFrameId = "",
  mainLoaderId = "",
  extraHeaders = {},
  cookieKey,
  sandboxOutbound,
}: PrefetchWasmModulesOptions): Promise<WasmBake> {
  const bake: WasmBake = { modules: {}, manifest: {}, errors: {} };
  if (urls.length === 0) return bake;

  let pageOrigin = "";
  try {
    const u = new URL(pageUrl);
    pageOrigin = u.protocol + "//" + u.host;
  } catch {
    for (const u of urls) bake.errors[u] = "unparsable page URL: " + pageUrl;
    return bake;
  }

  const outbound = sandboxOutbound.parent({
    ...localTraceParentProps(),
    pageOrigin,
    mainFrameId,
    mainLoaderId,
    extraHeaders,
    connectionId,
    cookieKey,
  });

  let totalBytes = 0;
  const deadlineCtrl = new AbortController();
  const deadlineTimer = setTimeout(() => deadlineCtrl.abort(), PREFETCH_WASM_DEADLINE_MS);
  try {
    await Promise.all(
      urls.map(async (wasmUrl) => {
        const ctrl = new AbortController();
        const onDeadline = () => ctrl.abort();
        deadlineCtrl.signal.addEventListener("abort", onDeadline);
        try {
          const headers: Record<string, string> = {
            "x-kitesurf-resource-type": "Fetch",
            "x-kitesurf-initiator": "wasm-prefetch",
            "x-kitesurf-page-origin": pageOrigin,
          };
          if (connectionId) headers["x-kitesurf-connection-id"] = connectionId;
          if (mainFrameId) headers["x-kitesurf-frame-id"] = mainFrameId;
          let cross = false;
          try {
            cross = new URL(wasmUrl).origin !== new URL(pageUrl).origin;
          } catch {}
          if (cross) headers["origin"] = pageOrigin;
          const walk = await walkRedirects({
            url: wasmUrl,
            signal: ctrl.signal,
            headers,
            taintOriginFrom: pageOrigin || undefined,
            fetchHop: (hopReq) => outbound.fetch(hopReq),
          });
          if (!walk.ok) {
            bake.errors[wasmUrl] = ".wasm fetch too many redirects";
            return;
          }
          const res = walk.response;
          const blockedReason = res.headers.get("x-kitesurf-blocked");
          if (res.status === 403 && blockedReason) {
            const denial = await readCappedText(res, MAX_BLOCKED_MESSAGE_BYTES, connectionId);
            bake.errors[wasmUrl] = denial.ok ? denial.text : ".wasm fetch blocked";
            return;
          }
          if (!res.ok) {
            void res.body?.cancel().catch(() => {});
            bake.errors[wasmUrl] = ".wasm fetch returned HTTP " + res.status;
            return;
          }
          const remaining = MAX_TOTAL_WASM_BYTES - totalBytes;
          const clHeader = res.headers.get("content-length");
          const cl = clHeader ? parseInt(clHeader, 10) : NaN;
          if (Number.isFinite(cl) && cl > remaining) {
            void res.body?.cancel().catch(() => {});
            bake.errors[wasmUrl] =
              "skipped: total .wasm bake budget exceeded (" + cl + " bytes over cap)";
            return;
          }
          const capped = await readCappedBytes(
            res,
            Math.min(remaining, MAX_SINGLE_WASM_BYTES),
            connectionId,
            MAX_SINGLE_WASM_BYTES,
          );
          if (!capped.ok) {
            bake.errors[wasmUrl] =
              capped.failure === "error"
                ? "skipped: .wasm body failed mid-stream"
                : "skipped: exceeded .wasm bake byte budget mid-stream";
            return;
          }
          const buf = capped.bytes.buffer;
          try {
            if (
              typeof WebAssembly !== "undefined" &&
              typeof WebAssembly.validate === "function" &&
              !WebAssembly.validate(buf)
            ) {
              bake.errors[wasmUrl] = "skipped: failed WebAssembly.validate";
              return;
            }
          } catch {}
          // Reads run concurrently: re-check the live total, as a sibling may have been admitted
          // after this read's snapshot. The check and the charge below have no await between them.
          if (buf.byteLength > MAX_TOTAL_WASM_BYTES - totalBytes) {
            bake.errors[wasmUrl] =
              "skipped: total .wasm bake budget exceeded (" + buf.byteLength + " bytes over cap)";
            return;
          }
          totalBytes += buf.byteLength;
          const u8 = new Uint8Array(buf);
          const entry: WasmBakeManifestEntry = {
            size: buf.byteLength,
            sha256: await sha256Hex(buf),
            head16: b64(u8.subarray(0, 16)),
            tail16: b64(u8.subarray(Math.max(0, u8.length - 16))),
          };
          if (buf.byteLength <= TINY_MODULE_MAX_BYTES) entry.bytesB64 = b64(u8);
          bake.modules[wasmUrl] = buf;
          bake.manifest[wasmUrl] = entry;
        } catch (err) {
          bake.errors[wasmUrl] = deadlineCtrl.signal.aborted
            ? ".wasm prefetch exceeded the shared navigate deadline"
            : err instanceof Error
              ? err.message
              : String(err);
        } finally {
          deadlineCtrl.signal.removeEventListener("abort", onDeadline);
        }
      }),
    );
  } finally {
    clearTimeout(deadlineTimer);
  }
  return bake;
}

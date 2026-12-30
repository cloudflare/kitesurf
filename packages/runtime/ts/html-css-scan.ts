// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// HTML attribute, CSS URL and subresource scanning helpers for runtime.

import { textDecoder } from "./constants.ts";
import type { FontMeta, HtmlDecodeResult, SubresourceSpec } from "./types.ts";

const CSS_URL_RE = /url\(\s*(?:"([^"]*)"|'([^']*)'|([^)\s]+))\s*\)/gi;
const CSS_IMPORT_RE =
  /@import\s+(?:url\(\s*(?:"([^"]*)"|'([^']*)'|([^)\s]+))\s*\)|"([^"]*)"|'([^']*)')/gi;
const FONT_EXT_RE = /\.(?:woff2?|ttf|otf|eot)$/i;

type SubresourceKind = "Script" | "Stylesheet" | "Font" | "Image";
type CssKind = "stylesheet" | "font" | "image";

interface FontFaceBlock {
  start: number;
  end: number;
  family: string;
  weight: string;
  weightMin: number;
  weightMax: number;
  style: string;
}

function namedHtmlEntity(lower: string): string | null {
  if (lower === "amp") return "&";
  if (lower === "lt") return "<";
  if (lower === "gt") return ">";
  if (lower === "quot") return '"';
  if (lower === "apos") return "'";
  return null;
}

function decodeHtmlEntity(entity: string, match: string): string {
  const lower = entity.toLowerCase();
  const named = namedHtmlEntity(lower);
  if (named !== null) return named;
  if (lower.startsWith("#x")) {
    const code = Number.parseInt(lower.slice(2), 16);
    return Number.isFinite(code) ? String.fromCodePoint(code) : match;
  }
  if (lower.startsWith("#")) {
    const code = Number.parseInt(lower.slice(1), 10);
    return Number.isFinite(code) ? String.fromCodePoint(code) : match;
  }
  return match;
}

export function decodeHtmlAttr(raw: string): string {
  if (!raw || !raw.includes("&")) return raw;
  return raw.replace(
    /&(#x[0-9a-f]+|#[0-9]+|amp|lt|gt|quot|apos);/gi,
    (match: string, entity: string): string => decodeHtmlEntity(entity, match),
  );
}

function setAttrOnce(attrs: Record<string, string>, name: string, value: string): void {
  if (Object.hasOwn(attrs, name)) return;
  Object.defineProperty(attrs, name, {
    value,
    enumerable: true,
    configurable: true,
    writable: true,
  });
}

export function tagAttrs(tag: string): Record<string, string> {
  const attrs: Record<string, string> = {};
  const body = tag.replace(/^<\s*[a-z0-9-]+/i, "").replace(/\/?>$/, "");
  const re = /([^\s=/>]+)(?:\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+)))?/g;
  let match: RegExpExecArray | null;
  while ((match = re.exec(body)) !== null) {
    const name = match[1].toLowerCase();
    const value = decodeHtmlAttr(match[2] ?? match[3] ?? match[4] ?? "");
    setAttrOnce(attrs, name, value);
  }
  return attrs;
}

export function firstSrcsetUrl(raw: string): string {
  const text = String(raw ?? "").trim();
  if (!text) return "";
  if (!/^data:/i.test(text)) {
    let end = text.length;
    for (let i = 0; i < text.length; i += 1) {
      if (/[\s,]/.test(text[i])) {
        end = i;
        break;
      }
    }
    return text.slice(0, end);
  }
  let i = 0;
  while (i < text.length && !/\s/.test(text[i])) i += 1;
  return text.slice(0, i).replace(/,$/, "");
}

export function looksLikeSvgBytes(bytes: Uint8Array | null | undefined): boolean {
  if (!bytes) return false;
  let i = 0;
  while (i < bytes.length && i < 512 && /\s/.test(String.fromCharCode(bytes[i]))) i += 1;
  if (bytes[i] !== 0x3c) return false;
  const head = textDecoder.decode(bytes.subarray(i, Math.min(bytes.length, i + 256))).toLowerCase();
  return head.startsWith("<?xml") || head.startsWith("<!--") || head.startsWith("<svg");
}

export function imageUrlPathname(url: string): string {
  const raw = String(url || "").trim();
  if (!raw) return "";
  try {
    return new URL(raw).pathname.toLowerCase();
  } catch {}
  return raw.split(/[?#]/, 1)[0].toLowerCase();
}

export function sniffImageContentType(bytes: Uint8Array | null | undefined): string {
  if (!bytes || bytes.length < 4) return "";
  if (bytes[0] === 0x89 && bytes[1] === 0x50 && bytes[2] === 0x4e && bytes[3] === 0x47) {
    return "image/png";
  }
  if (bytes[0] === 0xff && bytes[1] === 0xd8) return "image/jpeg";
  if (bytes[0] === 0x47 && bytes[1] === 0x49 && bytes[2] === 0x46) return "image/gif";
  if (
    bytes.length >= 12 &&
    bytes[0] === 0x52 &&
    bytes[1] === 0x49 &&
    bytes[2] === 0x46 &&
    bytes[3] === 0x46 &&
    bytes[8] === 0x57 &&
    bytes[9] === 0x45 &&
    bytes[10] === 0x42 &&
    bytes[11] === 0x50
  ) {
    return "image/webp";
  }
  if (bytes[0] === 0x42 && bytes[1] === 0x4d) return "image/bmp";
  return "";
}

export function normalizeImageContentType(
  url: string,
  contentType: string,
  bytes: Uint8Array | null | undefined,
): string {
  const raw = String(contentType || "").trim();
  const essence = raw.split(";")[0].trim().toLowerCase();
  if (essence.startsWith("image/")) return raw;
  const sniffed = sniffImageContentType(bytes);
  if (sniffed) return sniffed;
  if (imageUrlPathname(url).endsWith(".svg") || looksLikeSvgBytes(bytes)) {
    return "image/svg+xml";
  }
  return raw || "application/octet-stream";
}

export function insertScriptBeforeBodyClose(html: string, scriptTag: string): string {
  const lower = html.toLowerCase();
  const bodyAt = lower.lastIndexOf("</body");
  if (bodyAt >= 0) return html.slice(0, bodyAt) + scriptTag + html.slice(bodyAt);
  const htmlAt = lower.lastIndexOf("</html");
  if (htmlAt >= 0) return html.slice(0, htmlAt) + scriptTag + html.slice(htmlAt);
  return html + scriptTag;
}

export function findCssBlockEnd(css: string, open: number): number {
  let depth = 0;
  for (let i = open; i < css.length; i++) {
    if (css[i] === "{") depth++;
    else if (css[i] === "}") {
      depth--;
      if (depth === 0) return i;
    }
  }
  return css.length;
}

function parseWeightOne(token: string): number | null {
  const text = token.trim().toLowerCase();
  if (!text) return null;
  if (text === "normal") return 400;
  if (text === "bold" || text === "bolder") return 700;
  if (text === "lighter") return 300;
  const n = Number(text);
  return Number.isFinite(n) ? n : null;
}

function parseWeightRange(raw: string): [number, number] | null {
  const parts = String(raw || "")
    .trim()
    .split(/\s+/)
    .filter(Boolean);
  if (parts.length === 2) {
    const a = parseWeightOne(parts[0]);
    const b = parseWeightOne(parts[1]);
    if (a !== null && b !== null) return [Math.min(a, b), Math.max(a, b)];
  }
  if (parts.length === 0) return null;
  const value = parseWeightOne(parts.join(" "));
  return value === null ? null : [value, value];
}

export function parseFontWeightToken(raw: string): string | null {
  const range = parseWeightRange(raw);
  if (!range) return null;
  return range[0] === range[1] ? String(range[0]) : `${range[0]} ${range[1]}`;
}

export function parseFontStyleToken(raw: string): string | null {
  const text = String(raw || "")
    .trim()
    .toLowerCase();
  if (text.startsWith("italic")) return "italic";
  if (text.startsWith("oblique")) return "oblique";
  return "normal";
}

function cssDescriptor(body: string, name: string): string {
  const re = new RegExp(`${name}\\s*:\\s*([^;{}]+)`, "i");
  const match = re.exec(body);
  return match ? match[1] : "";
}

export function fontFaceBlocks(css: string): FontFaceBlock[] {
  const blocks: FontFaceBlock[] = [];
  for (const match of css.matchAll(/@font-face\s*\{/gi)) {
    const start = match.index ?? 0;
    const open = css.indexOf("{", start);
    if (open < 0) continue;
    const end = findCssBlockEnd(css, open);
    const body = css.slice(open + 1, end).replace(/\/\*[\s\S]*?\*\//g, " ");
    const familyRaw = cssDescriptor(body, "font-family");
    const family = familyRaw
      .trim()
      .split(",")[0]
      .trim()
      .replace(/^["']|["']$/g, "")
      .trim();
    const weightRaw = cssDescriptor(body, "font-weight");
    const styleRaw = cssDescriptor(body, "font-style");
    const weight = parseFontWeightToken(weightRaw) ?? "400";
    const range = parseWeightRange(weightRaw);
    const weightMin = range ? range[0] : 400;
    const weightMax = range ? range[1] : 400;
    const style = parseFontStyleToken(styleRaw) ?? "normal";
    blocks.push({ start, end, family, weight, weightMin, weightMax, style });
  }
  return blocks;
}

export function cssUrlKind(raw: string, inFontFace: boolean): "font" | "image" | null {
  if (inFontFace) return "font";
  if (/^data:font\//i.test(raw)) return "font";
  try {
    if (FONT_EXT_RE.test(new URL(raw, "http://kitesurf.local/").pathname)) return "font";
  } catch {}
  return "image";
}

export function isLegacyFontUrl(raw: string): boolean {
  const path = String(raw ?? "")
    .trim()
    .split(/[?#]/, 1)[0]
    .toLowerCase();
  return path.endsWith(".eot") || path.endsWith(".svg");
}

export function scanCssUrls(
  css: string,
  push: (kind: CssKind, rawUrl: string, fontMeta?: FontMeta | null) => void,
): void {
  const blocks = fontFaceBlocks(css);
  const faceAt = (index: number): FontFaceBlock | null =>
    blocks.find((block) => index >= block.start && index <= block.end) ?? null;
  const importSpans: Array<[number, number]> = [];
  for (const match of css.matchAll(CSS_IMPORT_RE)) {
    const index = match.index ?? 0;
    importSpans.push([index, index + match[0].length]);
    const raw = match[1] ?? match[2] ?? match[3] ?? match[4] ?? match[5] ?? "";
    push("stylesheet", raw);
  }
  const inImport = (index: number): boolean =>
    importSpans.some(([start, end]) => index >= start && index <= end);
  for (const match of css.matchAll(CSS_URL_RE)) {
    const index = match.index ?? 0;
    if (inImport(index)) continue;
    const raw = match[1] ?? match[2] ?? match[3] ?? "";
    const face = faceAt(index);
    if (face && isLegacyFontUrl(raw)) continue;
    const kind = cssUrlKind(raw, Boolean(face));
    if (!kind) continue;
    const meta: FontMeta | null =
      kind === "font" && face && face.family
        ? {
            family: face.family,
            weight: face.weight,
            weightMin: face.weightMin,
            weightMax: face.weightMax,
            style: face.style || "normal",
          }
        : null;
    push(kind, raw, meta);
  }
}

export function absolutizeCssUrls(css: string, baseUrl: string): string {
  return String(css ?? "").replace(
    CSS_URL_RE,
    (
      match: string,
      dq: string | undefined,
      sq: string | undefined,
      bare: string | undefined,
    ): string => {
      const raw = String(dq ?? sq ?? bare ?? "").trim();
      if (!raw || /^(?:data:|blob:|https?:|file:|\/\/|#)/i.test(raw)) return match;
      try {
        const abs = new URL(raw, baseUrl).href;
        return `url("${abs}")`;
      } catch {
        return match;
      }
    },
  );
}

export function applyFontMetaToContentType(
  contentType: string,
  meta: FontMeta | null | undefined,
): string {
  const base =
    String(contentType || "")
      .split(";")[0]
      .trim() || "font/woff2";
  if (!meta || !meta.family) return base;
  const parts = [base, `x-kitesurf-font-family=${encodeURIComponent(meta.family)}`];
  const range =
    meta.weightMin !== undefined && meta.weightMax !== undefined
      ? ([meta.weightMin, meta.weightMax] as const)
      : parseWeightRange(meta.weight);
  if (range) {
    parts.push(`x-kitesurf-font-weight-min=${encodeURIComponent(range[0])}`);
    parts.push(`x-kitesurf-font-weight-max=${encodeURIComponent(range[1])}`);
  }
  if (meta.style) parts.push(`x-kitesurf-font-style=${encodeURIComponent(meta.style)}`);
  return parts.join("; ");
}

export function cleanCssCdata(text: string): string {
  let cleaned = String(text ?? "");
  cleaned = cleaned.replace(/^\s*(?:\/\*<!\[CDATA\[\*\/|<!\[CDATA\[)/i, "");
  cleaned = cleaned.replace(/\s*(?:\/\*\]\]>\*\/|\/\/\]\]>|\]\]>)\s*$/i, "");
  return cleaned;
}

export function stripXhtmlStyleCdata(html: string): string {
  const text = typeof html === "string" ? html : String(html ?? "");
  if (!text || !text.includes("<![CDATA[")) return text;
  return text.replace(
    /(<style\b[^>]*>)([\s\S]*?)(<\/style\s*>)/gi,
    (_match: string, open: string, body: string, close: string): string =>
      open + cleanCssCdata(body) + close,
  );
}

export function charsetFromContentType(contentType: string): string {
  const match = /charset\s*=\s*"?([^\s;"]+)"?/i.exec(String(contentType || ""));
  return match ? match[1].trim().toLowerCase() : "";
}

export function bomCharsetLabel(bytes: Uint8Array | null | undefined): string {
  if (!bytes) return "";
  if (bytes.length >= 3 && bytes[0] === 0xef && bytes[1] === 0xbb && bytes[2] === 0xbf) {
    return "utf-8";
  }
  if (bytes.length >= 2 && bytes[0] === 0xff && bytes[1] === 0xfe) return "utf-16le";
  if (bytes.length >= 2 && bytes[0] === 0xfe && bytes[1] === 0xff) return "utf-16be";
  return "";
}

function byteLabelHead(bytes: Uint8Array): string {
  const limit = Math.min(bytes.length, 1024);
  let head = "";
  for (let i = 0; i < limit; i += 1) {
    const byte = bytes[i];
    head += byte === 0 ? " " : String.fromCharCode(byte);
  }
  return head;
}

export function metaCharsetLabel(bytes: Uint8Array | null | undefined): string {
  if (!bytes) return "";
  const head = byteLabelHead(bytes);
  const direct = /<meta\s+[^>]*charset\s*=\s*["']?\s*([a-z0-9][a-z0-9._:-]*)/i.exec(head);
  if (direct) return direct[1].toLowerCase();
  for (const tag of head.matchAll(/<meta\b[^>]*>/gi)) {
    const text = tag[0];
    if (!/http-equiv\s*=\s*["']?content-type/i.test(text)) continue;
    const match = /content\s*=\s*["'][^"']*charset\s*=\s*([a-z0-9][a-z0-9._:-]*)/i.exec(text);
    if (match) return match[1].toLowerCase();
  }
  return "";
}

function decodeBytesWithLabel(bytes: Uint8Array, label: string): string | null {
  try {
    return new TextDecoder(label).decode(bytes);
  } catch {
    return null;
  }
}

export function decodeHtmlResponseBytes(bytes: Uint8Array, contentType: string): HtmlDecodeResult {
  const label =
    charsetFromContentType(contentType) ||
    bomCharsetLabel(bytes) ||
    metaCharsetLabel(bytes) ||
    "utf-8";
  if (label === "utf-8") {
    try {
      return { text: textDecoder.decode(bytes), charset: "utf-8" };
    } catch {
      return { text: "", charset: "" };
    }
  }
  const decoded = decodeBytesWithLabel(bytes, label);
  if (decoded !== null) return { text: decoded, charset: label };
  try {
    return { text: textDecoder.decode(bytes), charset: "utf-8" };
  } catch {
    return { text: "", charset: "" };
  }
}

function attrValue(attrs: Record<string, string>, name: string): string {
  return Object.hasOwn(attrs, name) ? attrs[name] : "";
}

function attrPresent(attrs: Record<string, string>, name: string): boolean {
  return Object.hasOwn(attrs, name);
}

function resolveSubresourceUrl(value: string, baseUrl: string): string {
  if (/^data:/i.test(value)) {
    try {
      return new URL(value).href;
    } catch {
      return value;
    }
  }
  try {
    return new URL(value, baseUrl).href;
  } catch {
    return "";
  }
}

function cssSpecKind(kind: CssKind): "Stylesheet" | "Font" | "Image" {
  if (kind === "stylesheet") return "Stylesheet";
  if (kind === "font") return "Font";
  return "Image";
}

function fontMetaKey(meta: FontMeta | null | undefined): string {
  return meta && meta.family ? meta.family : "";
}

export function scanSubresources(html: string, baseUrl: string): SubresourceSpec[] {
  const out: SubresourceSpec[] = [];
  const seen = new Set<string>();
  const push = (
    raw: string | null | undefined,
    kind: SubresourceKind,
    cors: string,
    meta: FontMeta | null,
  ): SubresourceSpec | null => {
    const value = String(raw ?? "").trim();
    if (!value) return null;
    const url = resolveSubresourceUrl(value, baseUrl);
    if (!url) return null;
    if (!/^https?:/i.test(url) && !/^data:/i.test(url)) return null;
    const key = `${kind}:${url}:${cors}:${fontMetaKey(meta)}`;
    if (seen.has(key)) return null;
    seen.add(key);
    const sub: SubresourceSpec = { url, kind, cors };
    if (meta && meta.family) sub.fontMeta = meta;
    out.push(sub);
    return sub;
  };
  const pushCss = (cssText: string): void => {
    scanCssUrls(cssText, (kind, rawUrl, fontMeta) => {
      push(rawUrl, cssSpecKind(kind), "no-cors", fontMeta ?? null);
    });
  };
  for (const match of html.matchAll(/<script\b[^>]*>/gi)) {
    const attrs = tagAttrs(match[0]);
    if (!attrPresent(attrs, "src")) continue;
    const type = attrValue(attrs, "type").trim().toLowerCase();
    if (type === "module") continue;
    push(
      attrValue(attrs, "src"),
      "Script",
      attrPresent(attrs, "crossorigin") ? "cors" : "no-cors",
      null,
    );
  }
  for (const match of html.matchAll(/<link\b[^>]*>/gi)) {
    const attrs = tagAttrs(match[0]);
    const rel = attrValue(attrs, "rel").toLowerCase().split(/\s+/);
    if (!attrPresent(attrs, "href")) continue;
    const cors = attrPresent(attrs, "crossorigin") ? "cors" : "no-cors";
    if (rel.includes("stylesheet")) {
      const sub = push(attrValue(attrs, "href"), "Stylesheet", cors, null);
      if (sub) {
        sub.nonce = attrValue(attrs, "nonce") || null;
        sub.integrity = attrValue(attrs, "integrity") || null;
      }
      continue;
    }
    if (!rel.includes("preload")) continue;
    const as = attrValue(attrs, "as").toLowerCase();
    if (as === "font") push(attrValue(attrs, "href"), "Font", cors, null);
    else if (as === "image") push(attrValue(attrs, "href"), "Image", cors, null);
  }
  for (const match of html.matchAll(/<picture\b[^>]*>([\s\S]*?)<\/picture>/gi)) {
    const picture = match[1] || "";
    for (const sourceTag of picture.matchAll(/<source\b[^>]*>/gi)) {
      const attrs = tagAttrs(sourceTag[0]);
      const type = attrValue(attrs, "type").trim().toLowerCase();
      if (type && !type.startsWith("image/")) continue;
      const candidate = firstSrcsetUrl(attrValue(attrs, "srcset") || attrValue(attrs, "src"));
      if (!candidate) continue;
      push(candidate, "Image", attrPresent(attrs, "crossorigin") ? "cors" : "no-cors", null);
    }
  }
  for (const match of html.matchAll(/<img\b[^>]*>/gi)) {
    const attrs = tagAttrs(match[0]);
    const candidate = attrValue(attrs, "src") || firstSrcsetUrl(attrValue(attrs, "srcset"));
    if (!candidate) continue;
    push(candidate, "Image", attrPresent(attrs, "crossorigin") ? "cors" : "no-cors", null);
  }
  for (const match of html.matchAll(/<style\b[^>]*>([\s\S]*?)<\/style>/gi)) {
    pushCss(match[1] || "");
  }
  for (const match of html.matchAll(/\bstyle\s*=\s*(?:"([^"]*)"|'([^']*)')/gi)) {
    pushCss(match[1] ?? match[2] ?? "");
  }
  return out;
}

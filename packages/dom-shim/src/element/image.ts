// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Implements HTMLImageElement attributes and connects images to load-state handling.

import type { WrapperInfo } from "../node-base.js";
import type * as Idl from "../idl/types.generated.js";
import { HTML_NS } from "../constants.js";
import { getInternalState } from "../internal-state.js";
import { ksGlobalByKey } from "../state.js";
import { parseUrlForNode } from "../text-encoding.js";
import { nodeScrollInfoSafe } from "../layout/scroll.js";
import {
  defineReflectedBoolean,
  defineReflectedCrossOrigin,
  defineReflectedEnum,
  defineReflectedEnumWithDefaults,
  defineReflectedString,
  defineReflectedStringNullEmpty,
  defineReflectedUnsignedLong,
  defineReflectedUrl,
  htmlParseInteger,
  REFERRER_POLICY_KEYWORDS,
} from "./reflect.js";
import {
  currentImageRequestGen,
  imageLoadResults,
  imageNaturalSizeFor,
  invalidateImageLoadStateFor,
  isActiveImageDocument,
  pendingImageReloads,
  registerPendingImageDecode,
} from "./load-events.js";
import { attributeChangeSteps } from "./element.js";
import type { Element } from "./element.js";
import { HTMLElement, checkInternalConstruct } from "./html-element.js";

// The reflections below the class install these.
type ReflectedImageMember =
  | "alt"
  | "srcset"
  | "crossOrigin"
  | "useMap"
  | "isMap"
  | "referrerPolicy"
  | "decoding"
  | "loading"
  | "fetchPriority"
  | "name"
  | "lowsrc"
  | "align"
  | "hspace"
  | "vspace"
  | "longDesc"
  | "border";
interface HTMLImageElement extends Pick<Idl.HTMLImageElement, ReflectedImageMember> {
  get sizes(): Idl.HTMLImageElement["sizes"];
  set sizes(value: Idl.HTMLImageElement["sizes"]);
}

// src comes from Element, so it is inherited rather than an own member of
// this prototype. The image sizes reflection replaces Element's shared <link>
// accessor at runtime, but the installer cannot narrow the inherited type.
class HTMLImageElement extends HTMLElement implements Idl.HTMLImageElement {
  constructor(nodeId: number, info: WrapperInfo, token?: symbol) {
    super(nodeId, info);
    checkInternalConstruct(token, "HTMLImageElement");
  }
  get width() {
    return imageDimension(this, "width", 0);
  }
  set width(v) {
    setImageDimension(this, "width", v);
  }
  get height() {
    return imageDimension(this, "height", 1);
  }
  set height(v) {
    setImageDimension(this, "height", v);
  }
  get naturalWidth() {
    return densityCorrectedNaturalSize(this)?.[0] ?? 0;
  }
  get naturalHeight() {
    return densityCorrectedNaturalSize(this)?.[1] ?? 0;
  }
  get complete() {
    // Broken and decoded requests are complete; pending reloads are not.
    // https://html.spec.whatwg.org/#dom-img-complete
    if (!hasImageSource(this)) return true;
    if (pendingImageReloads.has(this._id)) return false;
    if (imageNaturalSizeFor(this)) return true;
    return imageLoadResults.has(this._id);
  }
  get currentSrc() {
    return selectedImageSource(this).currentSrc;
  }
  decode(): Promise<void> {
    // HTML §4.8.4.3.7: queue a microtask before checking active document / request state so
    // synchronous mutations right after decode() (adoption into an inert doc, src change/removal)
    // abort the decode promise.
    const startGen = currentImageRequestGen(this._id);
    return Promise.resolve().then(() => {
      if (currentImageRequestGen(this._id) !== startGen) {
        return Promise.reject(decodeError());
      }
      if (!isActiveImageDocument(this)) return Promise.reject(decodeError());
      const reloading = pendingImageReloads.has(this._id);
      if (!reloading && imageNaturalSizeFor(this)) return undefined;
      if (!reloading && imageLoadResults.get(this._id) === false) {
        return Promise.reject(decodeError());
      }
      if (!hasImageSource(this)) return Promise.reject(decodeError());
      return new Promise<void>((resolve, reject) => {
        let unregister: () => void = () => {};
        const settle = (finish: () => void) => {
          this.removeEventListener("load", onLoad);
          this.removeEventListener("error", onError);
          unregister();
          finish();
        };
        const onLoad = () => settle(resolve);
        const onError = () => settle(() => reject(decodeError()));
        // A new src or srcset aborts the request this promise waits on.
        const onAbort = () => settle(() => reject(decodeError()));
        unregister = registerPendingImageDecode(this._id, onAbort);
        this.addEventListener("load", onLoad, { once: true });
        this.addEventListener("error", onError, { once: true });
      });
    });
  }
  [attributeChangeSteps](localName: string, value: string | null): void {
    super[attributeChangeSteps](localName, value);
    // https://html.spec.whatwg.org/#relevant-mutations
    if (localName === "src" || localName === "srcset" || localName === "sizes") {
      invalidateImageLoadStateFor(this);
      return;
    }
    if (localName === "crossorigin") {
      // Only a CORS state change re-runs the request; "" and "anonymous" agree.
      const nextState = normalizeCrossOriginState(value);
      const prevState = prevCrossOriginState.get(this) ?? null;
      if (nextState !== prevState) {
        prevCrossOriginState.set(this, nextState);
        invalidateImageLoadStateFor(this);
      }
      return;
    }
    if (localName === "referrerpolicy") {
      const nextState = normalizeReferrerPolicyState(value);
      const prevState = prevReferrerPolicyState.get(this) ?? "";
      if (nextState !== prevState) {
        prevReferrerPolicyState.set(this, nextState);
        invalidateImageLoadStateFor(this);
      }
      return;
    }
    if (localName === "loading") {
      // Leaving "lazy" unblocks an incomplete deferred request; an already-loaded image
      // has no pending lazy load resumption steps, so changing loading is a no-op.
      const lc = value === null ? "" : value.toLowerCase();
      if (lc !== "lazy" && !this.complete) invalidateImageLoadStateFor(this);
    }
  }
}

// The CORS state the request was made with: null, "anonymous" or "use-credentials".
// https://html.spec.whatwg.org/#cors-settings-attribute
const prevCrossOriginState = new WeakMap<HTMLImageElement, string | null>();
function normalizeCrossOriginState(value: string | null): string | null {
  if (value === null) return null;
  return value.toLowerCase() === "use-credentials" ? "use-credentials" : "anonymous";
}
const prevReferrerPolicyState = new WeakMap<HTMLImageElement, string>();
function normalizeReferrerPolicyState(value: string | null): string {
  if (value === null) return "";
  const lc = value.toLowerCase();
  return (REFERRER_POLICY_KEYWORDS as readonly string[]).includes(lc) ? lc : "";
}

function hasImageSource(el: HTMLImageElement): boolean {
  let src: string | null = null;
  let srcset: string | null = null;
  try {
    src = el.getAttribute("src");
  } catch {}
  try {
    srcset = el.getAttribute("srcset");
  } catch {}
  return (src !== null && src !== "") || (srcset !== null && srcset !== "");
}

function decodeError(): Error {
  try {
    return new DOMException("The source image cannot be decoded.", "EncodingError");
  } catch {
    return new Error("The source image cannot be decoded.");
  }
}

// Rendered images report their layout size; unrendered ones use attributes.
// https://html.spec.whatwg.org/#dom-img-width
function imageDimension(el: HTMLImageElement, attrName: "width" | "height", axis: 0 | 1): number {
  const info = nodeScrollInfoSafe(el._id);
  if (info && info.hasBox) {
    return Math.round(axis === 0 ? info.contentWidth : info.contentHeight);
  }
  const raw = el.getAttribute(attrName);
  if (raw != null) {
    const n = htmlParseInteger(raw);
    if (n != null && n >= 0) return n;
  }
  return densityCorrectedNaturalSize(el)?.[axis] ?? 0;
}
function setImageDimension(
  el: HTMLImageElement,
  attrName: "width" | "height",
  value: number,
): void {
  const u = value >>> 0;
  el.setAttribute(attrName, String(u > 2147483647 ? 0 : u));
}

// An image's intrinsic size is its decoded size divided by the selected
// source's pixel density. https://html.spec.whatwg.org/#dom-img-naturalwidth
function densityCorrectedNaturalSize(el: HTMLImageElement): [number, number] | null {
  const raw = imageNaturalSizeFor(el);
  if (!raw) return null;
  const { density } = selectedImageSource(el);
  if (!Number.isFinite(density)) return [0, 0];
  if (density <= 0 || density === 1) return raw;
  return [Math.floor(raw[0] / density), Math.floor(raw[1] / density)];
}

// One candidate of a source set: the URL, the width descriptor and the pixel
// density the source set gives it. https://html.spec.whatwg.org/#concept-image-source
interface ImageSource {
  url: string;
  width: number | null;
  density: number;
}

interface SelectedImageSource {
  seq: number;
  currentSrc: string;
  density: number;
}

// currentSrc, naturalWidth and naturalHeight all read the selection, so it is
// kept for one mutation sequence per element.
const selectedSourceCache = new WeakMap<HTMLImageElement, SelectedImageSource>();

function selectedImageSource(el: HTMLImageElement): SelectedImageSource {
  const seq = getInternalState().mutationSeq | 0;
  const hit = selectedSourceCache.get(el);
  if (hit && hit.seq === seq) return hit;
  let currentSrc = "";
  let density = 1;
  try {
    const source = selectImageSource(sourceSetFor(el), devicePixelRatio());
    if (source) {
      currentSrc = resolveImageUrl(source.url, el);
      density = source.density;
    }
  } catch {}
  const selected: SelectedImageSource = { seq, currentSrc, density };
  selectedSourceCache.set(el, selected);
  return selected;
}

// The URL of the selected source, parsed with the document's character encoding, or the raw
// value when it does not parse.
function resolveImageUrl(raw: string, el: Element): string {
  try {
    return parseUrlForNode(el, raw, el.baseURI || "about:blank").href;
  } catch {
    return raw;
  }
}

function devicePixelRatio(): number {
  const ratio = ksGlobalByKey["devicePixelRatio"];
  return typeof ratio === "number" && Number.isFinite(ratio) && ratio > 0 ? ratio : 1;
}

// Evaluates a media condition the way matchMedia does. A shim without
// matchMedia has no viewport to query, so the condition is treated as matching.
function mediaMatches(condition: string): boolean {
  const matchMedia = ksGlobalByKey["matchMedia"];
  if (typeof matchMedia !== "function") return true;
  try {
    const list: unknown = Reflect.apply(matchMedia, ksGlobalByKey, [condition]);
    if (typeof list !== "object" || list === null) return true;
    return Reflect.get(list, "matches") !== false;
  } catch {
    return true;
  }
}

const SUPPORTED_IMAGE_TYPES = new Set([
  "image/png",
  "image/jpeg",
  "image/jpg",
  "image/gif",
  "image/webp",
  "image/svg+xml",
  "image/bmp",
  "image/x-icon",
  "image/vnd.microsoft.icon",
  "image/avif",
]);
// A <source type> is an image MIME type; parameters do not change support.
function isSupportedImageType(type: string): boolean {
  const essence = type.split(";")[0].trim().toLowerCase();
  return SUPPORTED_IMAGE_TYPES.has(essence);
}

function isHtmlElement(el: Element, localName: string): boolean {
  return el.namespaceURI === HTML_NS && el.localName === localName;
}

// The source set of an img: a parent <picture>'s matching <source>, or the
// img's own srcset, then src as a 1x fallback.
// https://html.spec.whatwg.org/#update-the-source-set
function sourceSetFor(el: HTMLImageElement): ImageSource[] {
  let candidates: SrcsetCandidate[] = [];
  let sizes: string | null = null;
  const parent = el.parentElement;
  if (parent && isHtmlElement(parent, "picture")) {
    for (const child of Array.from<Element>(parent.children)) {
      if (child === el) break;
      if (!isHtmlElement(child, "source")) continue;
      const media = child.getAttribute("media");
      if (media !== null && media !== "" && !mediaMatches(media)) continue;
      const type = child.getAttribute("type");
      if (type !== null && type !== "" && !isSupportedImageType(type)) continue;
      const srcset = child.getAttribute("srcset");
      const parsed = srcset === null ? [] : parseSrcsetAttribute(srcset);
      if (parsed.length > 0) {
        candidates = parsed;
        sizes = child.getAttribute("sizes");
        break;
      }
    }
  }
  if (candidates.length === 0) {
    const srcset = el.getAttribute("srcset");
    candidates = srcset === null ? [] : parseSrcsetAttribute(srcset);
    sizes = el.getAttribute("sizes");
  }
  const sourceSize = parseSourceSize(sizes);
  const sources: ImageSource[] = [];
  let hasWidth = false;
  let hasOneX = false;
  for (const candidate of candidates) {
    if (candidate.width !== null) {
      hasWidth = true;
      const density = sourceSize > 0 ? candidate.width / sourceSize : Infinity;
      sources.push({ url: candidate.url, width: candidate.width, density });
      continue;
    }
    if (candidate.density === 1) hasOneX = true;
    sources.push({ url: candidate.url, width: null, density: candidate.density });
  }
  // src is the 1x fallback only when no width or 1x descriptor already covers it.
  const src = el.getAttribute("src");
  if (!hasWidth && !hasOneX && src !== null && src !== "") {
    sources.push({ url: src, width: null, density: 1 });
  }
  return sources;
}

// Deduplicates by density, sorts ascending, then takes the smallest density at
// least the device pixel ratio, or the largest density when all are below.
// https://html.spec.whatwg.org/#select-an-image-source
function selectImageSource(sources: readonly ImageSource[], dpr: number): ImageSource | null {
  const seen = new Set<number>();
  const unique: ImageSource[] = [];
  for (const source of sources) {
    if (seen.has(source.density)) continue;
    seen.add(source.density);
    unique.push(source);
  }
  if (unique.length === 0) return null;
  unique.sort((a, b) => a.density - b.density);
  for (const source of unique) {
    if (source.density >= dpr) return source;
  }
  return unique[unique.length - 1];
}

// One candidate of a srcset attribute: the URL and its width or density
// descriptor. https://html.spec.whatwg.org/#parse-a-srcset-attribute
interface SrcsetCandidate {
  url: string;
  width: number | null;
  density: number;
}

// ASCII whitespace is tab, LF, FF, CR and space only. Vertical tab, NBSP and
// the other Unicode spaces are part of a URL. https://infra.spec.whatwg.org/#ascii-whitespace
function isAsciiWhitespace(code: number): boolean {
  return code === 0x09 || code === 0x0a || code === 0x0c || code === 0x0d || code === 0x20;
}

// A single linear pass with no backtracking, so a pathological attribute cannot
// stall the parser. Invalid candidates are skipped, not fatal.
function parseSrcsetAttribute(value: string): SrcsetCandidate[] {
  const candidates: SrcsetCandidate[] = [];
  const length = value.length;
  let position = 0;
  for (;;) {
    while (position < length) {
      const code = value.charCodeAt(position);
      if (code !== 0x2c && !isAsciiWhitespace(code)) break;
      position++;
    }
    if (position >= length) return candidates;
    let url = "";
    while (position < length) {
      const code = value.charCodeAt(position);
      if (isAsciiWhitespace(code)) break;
      url += value[position];
      position++;
    }
    const descriptors: string[] = [];
    if (url.charCodeAt(url.length - 1) === 0x2c) {
      // A URL ending in a comma carries no descriptors.
      let end = url.length;
      while (end > 0 && url.charCodeAt(end - 1) === 0x2c) end--;
      url = url.slice(0, end);
    } else {
      const tokenized = tokenizeDescriptors(value, position);
      descriptors.push(...tokenized.descriptors);
      position = tokenized.position;
    }
    const candidate = candidateFromDescriptors(url, descriptors);
    if (candidate) candidates.push(candidate);
  }
}

// Splits a descriptor list on ASCII whitespace, keeping parenthesized text
// together, and stops at the comma that ends the candidate.
function tokenizeDescriptors(
  value: string,
  start: number,
): { descriptors: string[]; position: number } {
  const descriptors: string[] = [];
  const length = value.length;
  let position = start;
  let current = "";
  let inParens = false;
  for (;;) {
    if (position >= length) {
      if (!inParens && current !== "") descriptors.push(current);
      return { descriptors, position };
    }
    const code = value.charCodeAt(position);
    const char = value[position];
    if (inParens) {
      if (code === 0x29) inParens = false;
      current += char;
      position++;
      continue;
    }
    if (isAsciiWhitespace(code)) {
      if (current !== "") {
        descriptors.push(current);
        current = "";
      }
      position++;
      while (position < length && isAsciiWhitespace(value.charCodeAt(position))) position++;
      continue;
    }
    if (code === 0x2c) {
      position++;
      return { descriptors, position };
    }
    if (code === 0x28) inParens = true;
    current += char;
    position++;
  }
}

// Validates the descriptors of one candidate. Any error discards the candidate.
function candidateFromDescriptors(
  url: string,
  descriptors: readonly string[],
): SrcsetCandidate | null {
  let width: number | null = null;
  let density: number | null = null;
  let futureCompatH = false;
  let error = false;
  for (const descriptor of descriptors) {
    const last = descriptor.charCodeAt(descriptor.length - 1);
    const number = descriptor.slice(0, -1);
    if (last === 0x77) {
      // w: a positive non-zero integer.
      const parsed = parseValidNonNegativeInteger(number);
      if (parsed !== null && parsed > 0 && width === null && density === null) width = parsed;
      else error = true;
      continue;
    }
    if (last === 0x78) {
      // x: a non-negative floating-point density; huge exponents become Infinity.
      const parsed = parseValidFloatingPoint(number);
      if (parsed !== null && parsed >= 0 && width === null && density === null && !futureCompatH) {
        density = parsed;
      } else error = true;
      continue;
    }
    if (last === 0x68) {
      // h: a future-compatible height, accepted only alongside a width.
      const parsed = parseValidNonNegativeInteger(number);
      if (parsed !== null && parsed > 0 && !futureCompatH && density === null) futureCompatH = true;
      else error = true;
      continue;
    }
    error = true;
  }
  // A height without a width is not a usable candidate.
  if (futureCompatH && width === null) error = true;
  if (error) return null;
  return { url, width, density: density === null ? 1 : density };
}

// https://html.spec.whatwg.org/#valid-non-negative-integer
function parseValidNonNegativeInteger(text: string): number | null {
  if (text.length === 0) return null;
  for (let i = 0; i < text.length; i++) {
    const code = text.charCodeAt(i);
    if (code < 0x30 || code > 0x39) return null;
  }
  return Number(text);
}

// https://html.spec.whatwg.org/#valid-floating-point-number
const FLOATING_POINT = /^-?(?:\d+(?:\.\d+)?|\.\d+)(?:[eE][+-]?\d+)?$/;
function parseValidFloatingPoint(text: string): number | null {
  if (!FLOATING_POINT.test(text)) return null;
  return Number(text);
}

// The source size of a sizes attribute, in CSS pixels.
// https://html.spec.whatwg.org/#parse-a-sizes-attribute
function parseSourceSize(sizes: string | null): number {
  if (sizes === null) return viewportWidth();
  for (const entry of splitTopLevel(sizes, 0x2c)) {
    const trimmed = entry.trim();
    if (trimmed === "") continue;
    const split = splitSizesEntry(trimmed);
    if (!split) continue;
    if (split.condition !== null && !mediaMatches(split.condition)) continue;
    const px = parseSizesLength(split.value);
    if (px === null || !Number.isFinite(px) || px < 0) continue;
    return px;
  }
  return viewportWidth();
}

// Splits on a separator that is not inside parentheses, so calc() and media
// conditions stay whole.
function splitTopLevel(text: string, separator: number): string[] {
  const out: string[] = [];
  let depth = 0;
  let start = 0;
  for (let i = 0; i < text.length; i++) {
    const code = text.charCodeAt(i);
    if (code === 0x28) depth++;
    else if (code === 0x29) {
      if (depth > 0) depth--;
    } else if (code === separator && depth === 0) {
      out.push(text.slice(start, i));
      start = i + 1;
    }
  }
  out.push(text.slice(start));
  return out;
}

// An entry is an optional media condition followed by a source size value.
function splitSizesEntry(entry: string): { condition: string | null; value: string } | null {
  if (parseSizesLength(entry) !== null) return { condition: null, value: entry };
  for (let i = entry.length - 1; i > 0; i--) {
    if (!isAsciiWhitespace(entry.charCodeAt(i))) continue;
    const condition = entry.slice(0, i).trim();
    const value = entry.slice(i + 1).trim();
    if (condition === "" || value === "") continue;
    if (parseSizesLength(value) === null) continue;
    return { condition, value };
  }
  return null;
}

const SIZES_LENGTH =
  /^([-+]?(?:\d+(?:\.\d+)?|\.\d+))(px|vw|vh|vmin|vmax|em|rem|ex|ch|cm|mm|in|pt|pc|q)?$/i;
function parseSizesLength(text: string): number | null {
  const trimmed = text.trim();
  if (trimmed === "") return null;
  if (/^calc\(/i.test(trimmed) && trimmed.endsWith(")")) {
    return parseCalc(trimmed.slice(5, -1));
  }
  const match = SIZES_LENGTH.exec(trimmed);
  if (!match) return null;
  const n = Number(match[1]);
  if (!Number.isFinite(n)) return null;
  return lengthToPx(n, (match[2] || "px").toLowerCase());
}

// A simple calc(): lengths and unitless numbers combined with + and -.
const CALC_TERM = /^(\d+(?:\.\d+)?|\.\d+)(px|vw|vh|vmin|vmax|em|rem|ex|ch|cm|mm|in|pt|pc|q)?/i;
function parseCalc(expression: string): number | null {
  let total = 0;
  let sign = 1;
  let index = 0;
  for (;;) {
    while (index < expression.length && isAsciiWhitespace(expression.charCodeAt(index))) index++;
    if (index >= expression.length) return total;
    const operator = expression[index];
    if (operator === "+" || operator === "-") {
      sign = operator === "-" ? -1 : 1;
      index++;
      continue;
    }
    const match = CALC_TERM.exec(expression.slice(index));
    if (!match) return null;
    const n = Number(match[1]);
    if (!Number.isFinite(n)) return null;
    total += sign * lengthToPx(n, (match[2] || "px").toLowerCase());
    sign = 1;
    index += match[0].length;
  }
}

const ROOT_FONT_SIZE_PX = 16;
function lengthToPx(n: number, unit: string): number {
  switch (unit) {
    case "vw":
      return (n * viewportWidth()) / 100;
    case "vh":
      return (n * viewportHeight()) / 100;
    case "vmin":
      return (n * Math.min(viewportWidth(), viewportHeight())) / 100;
    case "vmax":
      return (n * Math.max(viewportWidth(), viewportHeight())) / 100;
    case "em":
    case "rem":
    case "ex":
    case "ch":
      return n * ROOT_FONT_SIZE_PX;
    case "cm":
      return (n * 96) / 2.54;
    case "mm":
      return (n * 96) / 25.4;
    case "in":
      return n * 96;
    case "pt":
      return (n * 96) / 72;
    case "pc":
      return n * ROOT_FONT_SIZE_PX;
    case "q":
      return (n * 96) / 101.6;
    default:
      return n;
  }
}

function viewportWidth(): number {
  const width = ksGlobalByKey["innerWidth"];
  return typeof width === "number" && Number.isFinite(width) && width > 0 ? width : 1024;
}
function viewportHeight(): number {
  const height = ksGlobalByKey["innerHeight"];
  return typeof height === "number" && Number.isFinite(height) && height > 0 ? height : 768;
}

defineReflectedString(HTMLImageElement.prototype, "alt", "alt");
defineReflectedStringNullEmpty(HTMLImageElement.prototype, "border", "border");
defineReflectedUrl(HTMLImageElement.prototype, "longDesc", "longdesc");
defineReflectedString(HTMLImageElement.prototype, "name", "name");
defineReflectedString(HTMLImageElement.prototype, "sizes", "sizes");
defineReflectedString(HTMLImageElement.prototype, "srcset", "srcset");
defineReflectedString(HTMLImageElement.prototype, "useMap", "usemap");
defineReflectedEnumWithDefaults(
  HTMLImageElement.prototype,
  "decoding",
  "decoding",
  ["sync", "async", "auto"],
  "auto",
  "auto",
);
defineReflectedEnumWithDefaults(
  HTMLImageElement.prototype,
  "loading",
  "loading",
  ["eager", "lazy"],
  "eager",
  "eager",
);
defineReflectedBoolean(HTMLImageElement.prototype, "isMap", "ismap");
defineReflectedUnsignedLong(HTMLImageElement.prototype, "hspace", "hspace", 0);
defineReflectedUnsignedLong(HTMLImageElement.prototype, "vspace", "vspace", 0);
defineReflectedUrl(HTMLImageElement.prototype, "lowsrc", "lowsrc");
defineReflectedEnum(
  HTMLImageElement.prototype,
  "referrerPolicy",
  "referrerpolicy",
  REFERRER_POLICY_KEYWORDS,
);
defineReflectedCrossOrigin(HTMLImageElement.prototype);
defineReflectedString(HTMLImageElement.prototype, "align", "align");
defineReflectedEnumWithDefaults(
  HTMLImageElement.prototype,
  "fetchPriority",
  "fetchpriority",
  ["high", "low", "auto"],
  "auto",
  "auto",
);

export { HTMLImageElement };

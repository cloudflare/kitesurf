// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Implements HTMLImageElement attributes and connects images to load-state handling.

import type { WrapperInfo } from "../node-base.js";
import type * as Idl from "../idl/types.generated.js";
import { HTML_NS } from "../constants.js";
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
    return imageNaturalSizeFor(this)?.[0] ?? 0;
  }
  get naturalHeight() {
    return imageNaturalSizeFor(this)?.[1] ?? 0;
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
    return selectedImageSource(this);
  }
  decode(): Promise<void> {
    // Queue a microtask so synchronous mutations right after decode() abort the promise.
    const startGen = currentImageRequestGen(this._id);
    const rejectDecode = () => Promise.reject(decodeError());
    return Promise.resolve().then(() => {
      if (currentImageRequestGen(this._id) !== startGen || !isActiveImageDocument(this)) {
        return rejectDecode();
      }
      const reloading = pendingImageReloads.has(this._id);
      if (!reloading && imageNaturalSizeFor(this)) return undefined;
      if ((!reloading && imageLoadResults.get(this._id) === false) || !hasImageSource(this)) {
        return rejectDecode();
      }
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
        unregister = registerPendingImageDecode(this._id, onError);
        this.addEventListener("load", onLoad, { once: true });
        this.addEventListener("error", onError, { once: true });
      });
    });
  }
  override [attributeChangeSteps](localName: string, value: string | null): void {
    super[attributeChangeSteps](localName, value);
    // https://html.spec.whatwg.org/#relevant-mutations
    if (localName === "src" || localName === "srcset" || localName === "sizes") {
      invalidateImageLoadStateFor(this);
      return;
    }
    if (localName === "crossorigin") {
      // Only a CORS state change re-runs the request; "" and "anonymous" agree.
      const next = normalizeCrossOriginState(value);
      if (next !== (prevCrossOriginState.get(this) ?? null)) {
        prevCrossOriginState.set(this, next);
        invalidateImageLoadStateFor(this);
      }
      return;
    }
    if (localName === "referrerpolicy") {
      const next = normalizeReferrerPolicyState(value);
      if (next !== (prevReferrerPolicyState.get(this) ?? "")) {
        prevReferrerPolicyState.set(this, next);
        invalidateImageLoadStateFor(this);
      }
      return;
    }
    if (localName === "loading") {
      // Leaving "lazy" unblocks an incomplete deferred request.
      const lc = value === null ? "" : value.toLowerCase();
      if (lc !== "lazy" && !this.complete) invalidateImageLoadStateFor(this);
    }
  }
}

// CORS state the request was made with: null, "anonymous" or "use-credentials".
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
  return imageNaturalSizeFor(el)?.[axis] ?? 0;
}

function setImageDimension(
  el: HTMLImageElement,
  attrName: "width" | "height",
  value: number,
): void {
  const u = value >>> 0;
  el.setAttribute(attrName, String(u > 2147483647 ? 0 : u));
}

interface ImageCandidate {
  url: string;
  width: number | null;
  density: number;
}

interface WidthCandidate extends ImageCandidate {
  width: number;
}

function selectedImageSource(el: HTMLImageElement): string {
  try {
    let candidates: ImageCandidate[] = [];
    let sizes: string | null = el.getAttribute("sizes");
    const parent = el.parentElement;
    if (parent && parent.namespaceURI === HTML_NS && parent.localName === "picture") {
      for (const child of Array.from<Element>(parent.children)) {
        if (child === el) break;
        if (child.namespaceURI !== HTML_NS || child.localName !== "source") continue;
        const media = child.getAttribute("media");
        if (media && !mediaMatches(media)) continue;
        const type = child.getAttribute("type");
        if (type && !SUPPORTED_IMAGE_TYPES.has((type.split(";")[0] ?? "").trim().toLowerCase()))
          continue;
        const parsed = parseSrcsetAttribute(child.getAttribute("srcset") ?? "");
        if (parsed.length > 0) {
          candidates = parsed;
          sizes = child.getAttribute("sizes") ?? sizes;
          break;
        }
      }
    }
    if (candidates.length === 0) {
      candidates = parseSrcsetAttribute(el.getAttribute("srcset") ?? "");
    }
    const source = selectImageSource(candidates, devicePixelRatio(), parseSourceSize(sizes));
    const raw = source ?? el.getAttribute("src") ?? "";
    if (raw === "") return "";
    try {
      return parseUrlForNode(el, raw, el.baseURI || "about:blank").href;
    } catch {
      return raw;
    }
  } catch {
    return "";
  }
}

function positiveGlobalNumber(key: string, fallback: number): number {
  const value = ksGlobalByKey[key];
  return typeof value === "number" && Number.isFinite(value) && value > 0 ? value : fallback;
}

const devicePixelRatio = () => positiveGlobalNumber("devicePixelRatio", 1);

const viewportWidth = () => positiveGlobalNumber("innerWidth", 1024);

// Use the shim's matchMedia evaluation so media conditions agree with CSS.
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
  "image/x-png",
  "image/apng",
  "image/jpeg",
  "image/jpg",
  "image/pjpeg",
  "image/gif",
  "image/webp",
  "image/svg+xml",
]);

// Mirrors the wasm loader: width candidates use the sizes target, else the largest
// density wins. https://html.spec.whatwg.org/#select-an-image-source
function selectImageSource(
  candidates: readonly ImageCandidate[],
  dpr: number,
  sourceSize: number,
): string | null {
  const widths = candidates.filter(
    (candidate): candidate is WidthCandidate => candidate.width !== null,
  );
  if (widths.length > 0) {
    const target = sourceSize * dpr;
    let bestTarget: WidthCandidate | null = null;
    let bestWidth: WidthCandidate | null = null;
    for (const candidate of widths) {
      if (bestWidth === null || candidate.width > bestWidth.width) bestWidth = candidate;
      if (
        candidate.width >= target &&
        (bestTarget === null || candidate.width < bestTarget.width)
      ) {
        bestTarget = candidate;
      }
    }
    return (bestTarget ?? bestWidth)?.url ?? null;
  }
  let best: ImageCandidate | null = null;
  for (const candidate of candidates) {
    if (best === null || candidate.density > best.density) best = candidate;
  }
  return best?.url ?? null;
}

// ASCII whitespace is tab, LF, FF, CR and space only. Vertical tab, NBSP and
// the other Unicode spaces are part of a URL. https://infra.spec.whatwg.org/#ascii-whitespace
function isAsciiWhitespace(code: number): boolean {
  return code === 0x09 || code === 0x0a || code === 0x0c || code === 0x0d || code === 0x20;
}

// One linear pass with no backtracking, so a pathological attribute cannot stall.
// Invalid candidates are skipped, not fatal.
function parseSrcsetAttribute(value: string): ImageCandidate[] {
  const candidates: ImageCandidate[] = [];
  let i = 0;
  while (i < value.length) {
    while (i < value.length && (value[i] === "," || isAsciiWhitespace(value.charCodeAt(i)))) i++;
    if (i >= value.length) break;
    const urlStart = i;
    while (i < value.length && !isAsciiWhitespace(value.charCodeAt(i))) i++;
    let url = value.slice(urlStart, i);
    let descriptor = "";
    if (url.endsWith(",")) {
      url = url.slice(0, -1);
    } else {
      while (i < value.length && isAsciiWhitespace(value.charCodeAt(i))) i++;
      const descStart = i;
      while (i < value.length && value[i] !== ",") i++;
      descriptor = value.slice(descStart, i).trim();
    }
    if (i < value.length && value[i] === ",") i++;
    if (url === "") continue;
    const candidate = candidateFromDescriptor(url, descriptor);
    if (candidate) candidates.push(candidate);
  }
  return candidates;
}

const WIDTH_DESCRIPTOR = /^(?:\s*(\d+)w(?:\s+(\d+)h)?|\s*(\d+)h\s+(\d+)w)\s*$/;

const DENSITY_DESCRIPTOR = /^\s*([+-]?(?:\d+(?:\.\d+)?|\.\d+)(?:[eE][+-]?\d+)?)x\s*$/;

function candidateFromDescriptor(url: string, descriptor: string): ImageCandidate | null {
  if (descriptor === "") return { url, width: null, density: 1 };
  const widthMatch = WIDTH_DESCRIPTOR.exec(descriptor);
  if (widthMatch) {
    const width = Number(widthMatch[1] ?? widthMatch[4]);
    const height = Number(widthMatch[2] ?? widthMatch[3] ?? "1");
    if (!(width > 0) || !(height > 0)) return null;
    return { url, width, density: 1 };
  }
  const densityMatch = DENSITY_DESCRIPTOR.exec(descriptor);
  if (!densityMatch) return null;
  const density = Number(densityMatch[1]);
  return Number.isFinite(density) && density > 0 ? { url, width: null, density } : null;
}

function parseSourceSize(sizes: string | null): number {
  if (sizes === null) return viewportWidth();
  let depth = 0;
  let start = 0;
  // Split on commas outside parentheses, so calc() and media conditions stay whole.
  for (let i = 0; i <= sizes.length; i++) {
    const code = i < sizes.length ? sizes.charCodeAt(i) : 0x2c;
    if (code === 0x28) depth++;
    else if (code === 0x29) {
      if (depth > 0) depth--;
    }
    if (code !== 0x2c || depth !== 0) continue;
    const split = splitSizesEntry(sizes.slice(start, i).trim());
    start = i + 1;
    if (!split) continue;
    if (split.condition !== null && !mediaMatches(split.condition)) continue;
    const px = parseSizesLength(split.value);
    if (px !== null && Number.isFinite(px) && px >= 0) return px;
  }
  return viewportWidth();
}

function splitSizesEntry(entry: string): { condition: string | null; value: string } | null {
  if (parseSizesLength(entry) !== null) return { condition: null, value: entry };
  for (let i = entry.length - 1; i > 0; i--) {
    if (!isAsciiWhitespace(entry.charCodeAt(i))) continue;
    const condition = entry.slice(0, i).trim();
    const value = entry.slice(i + 1).trim();
    if (condition && value && parseSizesLength(value) !== null) return { condition, value };
  }
  return null;
}

const SIZES_LENGTH = /^([+-]?(?:\d+(?:\.\d+)?|\.\d+))(px|vw|em|rem)$/i;

// The sizes attribute only matches px, vw, em and rem; the reference font is 16px.
function lengthToPx(text: string, unit: string): number {
  const value = Number(text);
  if (!Number.isFinite(value)) return 0;
  if (unit === "vw") return (value * viewportWidth()) / 100;
  return unit === "px" ? value : value * 16;
}

function parseSizesLength(text: string, depth = 0): number | null {
  const trimmed = text.trim();
  if (trimmed.startsWith("calc(") && trimmed.endsWith(")")) {
    const value = parseCalc(trimmed.slice(5, -1), depth);
    if (value === null) return null;
    return depth === 0 ? Math.max(0, value) : value;
  }
  if (trimmed === "0") return 0;
  const match = SIZES_LENGTH.exec(trimmed);
  if (!match) return null;
  const n = Number(match[1]);
  return Number.isFinite(n) ? lengthToPx(match[1] ?? "", (match[2] ?? "").toLowerCase()) : null;
}

// Left-to-right + and - inside calc(); clamp only the final result.
function parseCalc(expression: string, depth = 0): number | null {
  if (depth > 8 || expression.trim() === "") return null;
  let total = 0;
  let sign = 1;
  let start = 0;
  let parens = 0;
  let pendingTerm = false;
  for (let i = 0; i < expression.length; i++) {
    const char = expression[i];
    if (char === "(") {
      parens++;
      continue;
    }
    if (char === ")") {
      if (parens === 0) return null;
      parens--;
      continue;
    }
    if (parens !== 0 || (char !== "+" && char !== "-")) continue;
    const term = expression.slice(start, i).trim();
    if (term === "") {
      sign = char === "-" ? -1 : 1;
      start = i + 1;
      pendingTerm = true;
      continue;
    }
    const value = parseSizesLength(term, depth + 1);
    if (value === null) return null;
    total += sign * value;
    sign = char === "-" ? -1 : 1;
    start = i + 1;
    pendingTerm = true;
  }
  if (parens !== 0) return null;
  const tail = expression.slice(start).trim();
  if (tail === "") return pendingTerm ? null : total;
  const value = parseSizesLength(tail, depth + 1);
  if (value === null) return null;
  return total + sign * value;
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

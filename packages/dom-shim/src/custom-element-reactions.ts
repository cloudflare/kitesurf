// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// The [CEReactions] scope depth and the parsed-markup batch queue that page-script's custom
// element engine upgrades through, plus the constructor and `{ extends }` validators the
// registry uses. Markup setters are [CEReactions]: what they parse upgrades when the outermost
// one returns, so a constructor sees its element in place rather than in insertAdjacentHTML's
// scratch element.

import { ksInternals } from "./internals.js";
import { dom, inScriptlessDocument, registerDocumentResetHook } from "./state.js";

export interface CustomElementConstructorLike {
  new (...args: unknown[]): object;
  readonly prototype: object;
}

const VALID_HTML_BUILTIN_TAGS: ReadonlySet<string> = new Set([
  "a",
  "abbr",
  "acronym",
  "address",
  "area",
  "article",
  "aside",
  "audio",
  "b",
  "base",
  "basefont",
  "bdi",
  "bdo",
  "big",
  "blockquote",
  "body",
  "br",
  "button",
  "canvas",
  "caption",
  "center",
  "cite",
  "code",
  "col",
  "colgroup",
  "data",
  "datalist",
  "dd",
  "del",
  "details",
  "dfn",
  "dialog",
  "dir",
  "div",
  "dl",
  "dt",
  "em",
  "embed",
  "fieldset",
  "figcaption",
  "figure",
  "font",
  "footer",
  "form",
  "frame",
  "frameset",
  "h1",
  "h2",
  "h3",
  "h4",
  "h5",
  "h6",
  "head",
  "header",
  "hgroup",
  "hr",
  "html",
  "i",
  "iframe",
  "img",
  "input",
  "ins",
  "kbd",
  "label",
  "legend",
  "li",
  "link",
  "main",
  "map",
  "mark",
  "marquee",
  "menu",
  "menuitem",
  "meta",
  "meter",
  "nav",
  "noembed",
  "noframes",
  "noscript",
  "object",
  "ol",
  "optgroup",
  "option",
  "output",
  "p",
  "param",
  "picture",
  "plaintext",
  "pre",
  "progress",
  "q",
  "rb",
  "rp",
  "rt",
  "rtc",
  "ruby",
  "s",
  "samp",
  "script",
  "search",
  "section",
  "select",
  "slot",
  "small",
  "source",
  "span",
  "strike",
  "strong",
  "style",
  "sub",
  "summary",
  "sup",
  "table",
  "tbody",
  "td",
  "template",
  "textarea",
  "tfoot",
  "th",
  "thead",
  "time",
  "title",
  "tr",
  "track",
  "tt",
  "u",
  "ul",
  "var",
  "video",
  "wbr",
  "xmp",
]);

let depth = 0;
let parsed: number[][] = [];

const CONSTRUCT_TRAP: ProxyHandler<Function> = {
  construct(): object {
    return {};
  },
};

export function withCustomElementReactions<T>(run: () => T): T {
  depth++;
  try {
    return run();
  } finally {
    depth--;
    flushParsedBatches();
  }
}

// PageScript installs the hook with its first definition, so a page without custom elements
// records nothing; a document with no browsing context has no registry to upgrade from.
export function recordParsedChildren(parent: { _id: number }): void {
  if (depth === 0 || typeof ksInternals.upgradeParsedCustomElements !== "function") return;
  if (inScriptlessDocument(parent)) return;
  parsed.push(Array.from(dom.childIds(parent._id)));
}

/** Spec-exact `IsConstructor(value)` that NEVER accesses `value.prototype`. */
export function isConstructorNoSideEffects(value: unknown): value is CustomElementConstructorLike {
  if (typeof value !== "function") return false;
  try {
    // The trap answers with a fresh object, so the target's own body and getters never run.
    Reflect.construct(new Proxy(value, CONSTRUCT_TRAP), []);
    return true;
  } catch {
    return false;
  }
}

/** True when `tagName` is a valid built-in HTML element local name for `{ extends }`. */
export function isValidBuiltinExtendsName(tagName: string): boolean {
  return VALID_HTML_BUILTIN_TAGS.has(tagName);
}

function flushParsedBatches(): void {
  if (depth !== 0 || parsed.length === 0) return;
  const batches = parsed;
  parsed = [];
  const upgrade = ksInternals.upgradeParsedCustomElements;
  if (typeof upgrade !== "function") return;
  for (const ids of batches) {
    try {
      upgrade(ids);
    } catch {}
  }
}

function resetCustomElementReactionState(): void {
  depth = 0;
  parsed = [];
}

registerDocumentResetHook(resetCustomElementReactionState);

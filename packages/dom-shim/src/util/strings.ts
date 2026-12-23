// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Provides shared string conversions for CSS, HTML, and DOM name handling.

export function asciiLowercase(s: string): string {
  let out = "";
  for (let i = 0; i < s.length; i++) {
    const c = s.charCodeAt(i);
    out += c >= 0x41 && c <= 0x5a ? String.fromCharCode(c + 0x20) : s[i];
  }
  return out;
}

export function camelToDash(s: unknown): string {
  return String(s).replace(/[A-Z]/g, (c) => "-" + c.toLowerCase());
}

const VENDOR_PREFIXES = ["webkit", "moz", "ms", "o"];

export function cssPropCamelToKebab(s: unknown): string {
  const str = String(s);
  if (str.length === 0) return str;
  if (str.startsWith("--")) return str;
  let kebab = str.replace(/[A-Z]/g, (c) => "-" + c.toLowerCase());
  for (const p of VENDOR_PREFIXES) {
    if (kebab.startsWith(p + "-")) {
      kebab = "-" + kebab;
      break;
    }
  }
  return kebab;
}

export function styleDeclKey(prop: string | symbol): string | symbol {
  if (typeof prop !== "string") return prop;
  if (prop === "cssFloat") return "float";
  return prop.indexOf("-") >= 0 ? cssPropToCamel(prop) : prop;
}

export function cssPropToCamel(s: unknown): string {
  const str = String(s);
  if (str.startsWith("--")) return str;
  const body = str.startsWith("-") ? str.slice(1) : str;
  return body.replace(/-([a-z])/g, (_, c) => c.toUpperCase());
}

// CSS Syntax whitespace, narrower than JavaScript's \s.
function isCssWhitespaceCode(c: number): boolean {
  return c === 0x20 || c === 0x09 || c === 0x0a || c === 0x0d || c === 0x0c;
}

// Scans both ends instead of matching an anchored alternation: a regex retries
// the `$` alternative at every offset of a long inner whitespace run, which is
// quadratic on a value that is mostly spaces.
function trimCssWhitespace(value: string): string {
  let start = 0;
  let end = value.length;
  while (start < end && isCssWhitespaceCode(value.charCodeAt(start))) start++;
  while (end > start && isCssWhitespaceCode(value.charCodeAt(end - 1))) end--;
  return start === 0 && end === value.length ? value : value.slice(start, end);
}

// Returns the index of the last character of the quoted string or comment that
// starts at `i`, or `text.length` when it runs to the end of the text. Callers
// that need termination compare the result against the length: an unterminated
// string is a parse error, an unterminated comment is not.
function skipCssConstruct(text: string, i: number): number {
  const quote = text[i];
  if (quote === '"' || quote === "'") {
    for (let j = i + 1; j < text.length; j++) {
      if (text[j] === "\\") j++;
      else if (text[j] === quote) return j;
    }
    return text.length;
  }
  for (let j = i + 2; j + 1 < text.length; j++) {
    if (text[j] === "*" && text[j + 1] === "/") return j + 1;
  }
  return text.length;
}

// Splits a declaration block on top-level `;`, leaving quoted strings,
// comments, and (), [], {} groups intact.
export function splitDeclarations(cssText: string): string[] {
  const out: string[] = [];
  let start = 0;
  let depth = 0;
  for (let i = 0; i < cssText.length; i++) {
    const ch = cssText[i];
    if (ch === "\\") {
      i++;
      continue;
    }
    if (ch === '"' || ch === "'" || (ch === "/" && cssText[i + 1] === "*")) {
      i = skipCssConstruct(cssText, i);
      continue;
    }
    if (ch === "(" || ch === "[" || ch === "{") {
      depth++;
      continue;
    }
    if (ch === ")" || ch === "]" || ch === "}") {
      if (depth > 0) depth--;
      continue;
    }
    if (ch === ";" && depth === 0) {
      out.push(cssText.slice(start, i));
      start = i + 1;
    }
  }
  if (start < cssText.length) out.push(cssText.slice(start));
  return out;
}

// Finds the top-level `:` that separates a property name from its value,
// skipping colons inside quoted strings, comments, and grouping characters.
export function parseDeclarationText(decl: string): { name: string; value: string } | null {
  let depth = 0;
  for (let i = 0; i < decl.length; i++) {
    const ch = decl[i];
    if (ch === "\\") {
      i++;
      continue;
    }
    if (ch === '"' || ch === "'" || (ch === "/" && decl[i + 1] === "*")) {
      i = skipCssConstruct(decl, i);
      continue;
    }
    if (ch === "(" || ch === "[" || ch === "{") {
      depth++;
      continue;
    }
    if (ch === ")" || ch === "]" || ch === "}") {
      if (depth > 0) depth--;
      continue;
    }
    if (ch === ":" && depth === 0) {
      const name = trimCssWhitespace(decl.slice(0, i));
      if (!name) return null;
      return { name, value: decl.slice(i + 1) };
    }
  }
  return null;
}

export function parseCssTextInto(cssText: unknown, out: Record<string, string>): void {
  const decls = String(cssText).split(";");
  for (const decl of decls) {
    const trimmed = decl.trim();
    if (!trimmed) continue;
    const idx = trimmed.indexOf(":");
    if (idx <= 0) continue;
    const name = trimmed.slice(0, idx).trim();
    const value = trimmed.slice(idx + 1).trim();
    if (!name) continue;
    out[cssPropToCamel(name)] = value;
  }
}

export function serializeStyleData(data: Record<string, unknown>): string {
  const parts: string[] = [];
  for (const k of Object.keys(data)) {
    const v = data[k];
    if (v == null || v === "") continue;
    if (typeof k === "string" && k.startsWith("__")) continue;
    parts.push(cssPropCamelToKebab(k) + ": " + v + ";");
  }
  return parts.join(" ");
}

export function escapeHtmlText(s: unknown): string {
  return String(s).replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;");
}

export function escapeHtmlAttr(s: unknown): string {
  return String(s).replace(/&/g, "&amp;").replace(/"/g, "&quot;").replace(/</g, "&lt;");
}

// CSSOM "serialize an identifier".
// https://drafts.csswg.org/cssom/#serialize-an-identifier
export function cssEscape(s: unknown): string {
  const str = String(s);
  const length = str.length;
  let result = "";
  const firstCodeUnit = length > 0 ? str.charCodeAt(0) : -1;

  for (let i = 0; i < length; i++) {
    const codeUnit = str.charCodeAt(i);
    if (codeUnit === 0x0000) {
      result += "\uFFFD";
    } else if (
      (codeUnit >= 0x0001 && codeUnit <= 0x001f) ||
      codeUnit === 0x007f ||
      (i === 0 && codeUnit >= 0x0030 && codeUnit <= 0x0039) ||
      (i === 1 && codeUnit >= 0x0030 && codeUnit <= 0x0039 && firstCodeUnit === 0x002d)
    ) {
      result += "\\" + codeUnit.toString(16) + " ";
    } else if (i === 0 && length === 1 && codeUnit === 0x002d) {
      result += "\\" + str.charAt(i);
    } else if (
      codeUnit >= 0x0080 ||
      codeUnit === 0x002d ||
      codeUnit === 0x005f ||
      (codeUnit >= 0x0030 && codeUnit <= 0x0039) ||
      (codeUnit >= 0x0041 && codeUnit <= 0x005a) ||
      (codeUnit >= 0x0061 && codeUnit <= 0x007a)
    ) {
      result += str.charAt(i);
    } else {
      result += "\\" + str.charAt(i);
    }
  }
  return result;
}

// CSSOM "serialize a string", quotes included. Escaping per code point keeps astral characters
// whole, and hex escapes keep controls such as a newline from reading as a line continuation.
export function cssString(s: unknown): string {
  let out = '"';
  for (const ch of String(s)) {
    const cp = ch.codePointAt(0) ?? 0;
    if (cp === 0) out += "\uFFFD";
    else if (cp < 0x20 || cp === 0x7f) out += "\\" + cp.toString(16) + " ";
    else if (ch === '"' || ch === "\\") out += "\\" + ch;
    else out += ch;
  }
  return out + '"';
}

// A thrown value's message, else the value as a string. Reads `message`
// the way `(e as { message?: unknown })?.message` would, primitives
// included.
export function errorMessage(e: unknown): string {
  if (e == null) return String(e);
  const message: unknown = Reflect.get(Object(e), "message");
  return message != null ? String(message) : String(e);
}

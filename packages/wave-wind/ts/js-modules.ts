// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Static module scanning, import rewriting, and bundle assembly for wave-wind.

import { MAX_IMPORT_SCAN_CHARS } from "./constants.ts";
import { tagAttrs } from "./html-css-scan.ts";
import type { ModuleEntry } from "./types.ts";

interface EscapeResult {
  text: string;
  next: number;
}

interface WordInfo {
  word: string;
  end: number;
}

interface StringInfo {
  end: number;
  value: string;
}

interface ImportStringResult {
  value: string | null;
  end: number;
  interpolated: boolean;
}

interface ImportScriptsState {
  source: string;
  n: number;
  i: number;
  lastSig: string;
  out: string[];
}

interface EditCursor {
  i: number;
  lastSig: string;
}

interface ImportEmitResult {
  nextPos: number;
  lastSig: string;
}

interface SpecifierEntry {
  imported: string;
  importedLiteral: boolean;
  alias: string;
  aliasLiteral: boolean;
}

interface BindingResult {
  names: string[];
  pos: number;
}

interface ObjectKeyResult {
  keyWord: string | null;
  pos: number;
}

const REGEX_KEYWORDS = new Set<string>([
  "return",
  "typeof",
  "case",
  "delete",
  "void",
  "in",
  "new",
  "throw",
  "else",
  "do",
  "yield",
  "await",
  "instanceof",
]);

const isIdStart = (ch: string): boolean =>
  (ch >= "a" && ch <= "z") ||
  (ch >= "A" && ch <= "Z") ||
  ch === "_" ||
  ch === "$";

const isIdPart = (ch: string): boolean => isIdStart(ch) || (ch >= "0" && ch <= "9");

const isImportRegexStart = (lastSig: string): boolean =>
  lastSig === "" || "([{=,:;!&|?+-*%^~<>".includes(lastSig);

const decodeUnicodeEscapeAt = (raw: string, index: number): EscapeResult => {
  if (raw[index + 1] === "{") {
    const end = raw.indexOf("}", index + 2);
    const hex = end >= 0 ? raw.slice(index + 2, end) : "";
    if (/^[0-9a-fA-F]+$/.test(hex)) {
      return { text: String.fromCodePoint(parseInt(hex, 16)), next: end };
    }
    return { text: "", next: index };
  }
  const hex = raw.slice(index + 1, index + 5);
  if (/^[0-9a-fA-F]{4}$/.test(hex)) {
    return { text: String.fromCharCode(parseInt(hex, 16)), next: index + 4 };
  }
  return { text: "", next: index };
};

const decodeEscapeAt = (raw: string, index: number): EscapeResult => {
  const esc = raw[index];
  if (esc === "n") return { text: "\n", next: index };
  if (esc === "r") return { text: "\r", next: index };
  if (esc === "t") return { text: "\t", next: index };
  if (esc === "b") return { text: "\b", next: index };
  if (esc === "f") return { text: "\f", next: index };
  if (esc === "v") return { text: "\v", next: index };
  if (esc === "\n") return { text: "", next: index };
  if (esc === "\r") return { text: "", next: raw[index + 1] === "\n" ? index + 1 : index };
  if (esc === "x") {
    const hex = raw.slice(index + 1, index + 3);
    if (/^[0-9a-fA-F]{2}$/.test(hex)) {
      return { text: String.fromCharCode(parseInt(hex, 16)), next: index + 2 };
    }
    return { text: "x", next: index };
  }
  if (esc === "u") return decodeUnicodeEscapeAt(raw, index);
  return { text: esc, next: index };
};

export function decodeJsStringLiteral(raw: string): string {
  let out = "";
  for (let i = 0; i < raw.length; i++) {
    const ch = raw[i];
    if (ch !== "\\") {
      out += ch;
      continue;
    }
    i += 1;
    if (i >= raw.length) break;
    const decoded = decodeEscapeAt(raw, i);
    out += decoded.text;
    i = decoded.next;
  }
  return out;
}

const skipLineCommentAt = (source: string, pos: number): number => {
  let p = pos + 2;
  while (p < source.length && source[p] !== "\n" && source[p] !== "\r") p += 1;
  return p;
};

const skipBlockCommentAt = (source: string, pos: number): number => {
  const end = source.indexOf("*/", pos + 2);
  if (end < 0) return source.length + 2;
  return end + 2;
};

const skipRegexAt = (source: string, start: number): number => {
  let j = start + 1;
  let inClass = false;
  const n = source.length;
  while (j < n) {
    const ch = source[j];
    if (ch === "\\") {
      j += 2;
      continue;
    }
    if (ch === "[") inClass = true;
    else if (ch === "]") inClass = false;
    else if (ch === "/" && !inClass) {
      j += 1;
      break;
    } else if (ch === "\n" || ch === "\r") break;
    j += 1;
  }
  while (j < n && isIdPart(source[j])) j += 1;
  return j;
};

const readWordAt = (source: string, start: number): WordInfo | null => {
  if (!isIdStart(source[start])) return null;
  let j = start + 1;
  while (j < source.length && isIdPart(source[j])) j += 1;
  return { word: source.slice(start, j), end: j };
};

const skipTemplateHole = (source: string, start: number): number => {
  let j = start;
  let depth = 1;
  while (j < source.length && depth > 0) {
    if (source[j] === "{") depth += 1;
    else if (source[j] === "}") depth -= 1;
    j += 1;
  }
  return j;
};

const readImportString = (source: string, start: number): ImportStringResult => {
  const quote = source[start];
  let j = start + 1;
  let raw = "";
  let interpolated = false;
  while (j < source.length) {
    const ch = source[j];
    if (ch === "\\") {
      raw += ch;
      if (j + 1 < source.length) {
        raw += source[j + 1];
        j += 2;
      } else {
        j += 1;
      }
      continue;
    }
    if (quote === "`" && ch === "$" && source[j + 1] === "{") {
      interpolated = true;
      j = skipTemplateHole(source, j + 2);
      continue;
    }
    if (ch === quote) {
      j += 1;
      break;
    }
    if (quote !== "`" && (ch === "\n" || ch === "\r")) break;
    raw += ch;
    j += 1;
  }
  return {
    value: interpolated ? null : decodeJsStringLiteral(raw),
    end: j,
    interpolated,
  };
};

const skipImportComment = (state: ImportScriptsState): boolean => {
  const source = state.source;
  if (source[state.i] !== "/") return false;
  if (source[state.i + 1] === "/") {
    state.i = skipLineCommentAt(source, state.i);
    return true;
  }
  if (source[state.i + 1] === "*") {
    state.i = skipBlockCommentAt(source, state.i);
    return true;
  }
  return false;
};

const skipImportTrivia = (state: ImportScriptsState): void => {
  while (state.i < state.n) {
    if (/\s/.test(state.source[state.i])) {
      state.i += 1;
      continue;
    }
    if (!skipImportComment(state)) break;
  }
};

const skipImportExpression = (state: ImportScriptsState): void => {
  let depth = 0;
  const source = state.source;
  const n = state.n;
  while (state.i < n) {
    const ch = source[state.i];
    if (ch === "'" || ch === '"' || ch === "`") {
      state.i = readImportString(source, state.i).end;
      continue;
    }
    if (skipImportComment(state)) continue;
    if (ch === "(" || ch === "[" || ch === "{") {
      depth += 1;
      state.i += 1;
      continue;
    }
    if (ch === ")" || ch === "]" || ch === "}") {
      if (depth === 0) return;
      depth -= 1;
      state.i += 1;
      continue;
    }
    if (ch === "," && depth === 0) return;
    state.i += 1;
  }
};

const readImportArguments = (state: ImportScriptsState, out: string[]): void => {
  const source = state.source;
  const n = state.n;
  state.i += 1;
  while (state.i < n) {
    skipImportTrivia(state);
    if (state.i >= n) break;
    const ch = source[state.i];
    if (ch === ")") {
      state.i += 1;
      break;
    }
    if (ch === ",") {
      state.i += 1;
      continue;
    }
    let literal: string | null = null;
    if (ch === "'" || ch === '"' || ch === "`") {
      const lit = readImportString(source, state.i);
      if (!lit.interpolated && lit.value !== null) literal = lit.value;
      state.i = lit.end;
      skipImportTrivia(state);
      if (state.i < n && source[state.i] !== "," && source[state.i] !== ")") {
        literal = null;
        skipImportExpression(state);
      }
    } else {
      skipImportExpression(state);
    }
    if (literal !== null) out.push(literal);
    if (state.i < n && source[state.i] === ",") {
      state.i += 1;
      continue;
    }
    if (state.i < n && source[state.i] === ")") {
      state.i += 1;
      break;
    }
    if (state.i >= n) break;
    state.i += 1;
  }
};

export function importScriptsLiterals(source: string): string[] {
  const out: string[] = [];
  if (
    typeof source !== "string" ||
    source.length > MAX_IMPORT_SCAN_CHARS ||
    !source.includes("importScripts")
  ) {
    return out;
  }
  const state: ImportScriptsState = {
    source,
    n: source.length,
    i: 0,
    lastSig: "",
    out,
  };
  while (state.i < state.n) {
    const ch = state.source[state.i];
    if (/\s/.test(ch)) {
      state.i += 1;
      continue;
    }
    if (skipImportComment(state)) continue;
    if (ch === "'" || ch === '"' || ch === "`") {
      state.i = readImportString(state.source, state.i).end;
      state.lastSig = "s";
      continue;
    }
    if (ch === "/" && isImportRegexStart(state.lastSig)) {
      state.i = skipRegexAt(state.source, state.i);
      state.lastSig = "r";
      continue;
    }
    if (isIdStart(ch)) {
      const wordInfo = readWordAt(state.source, state.i);
      if (wordInfo) {
        state.i = wordInfo.end;
        state.lastSig = REGEX_KEYWORDS.has(wordInfo.word) ? "" : "a";
        if (wordInfo.word !== "importScripts") continue;
        skipImportTrivia(state);
        if (state.source[state.i] !== "(") continue;
        readImportArguments(state, out);
        continue;
      }
    }
    state.lastSig = ch;
    state.i += 1;
  }
  return out;
}

export function resolveModuleSpecifier(spec: string, base: string): string | null {
  try {
    return new URL(spec, base).href;
  } catch {
    return spec;
  }
}

// Self-contained so buildModuleBundle can embed it for runtime dynamic import() chunks.
export function transformModuleSource(
  source: string,
  moduleUrl: string,
  options?: { forWorker?: boolean },
): { code: string; specs: string[] } {
  void options?.forWorker;
  const code = String(source ?? "");
  const n = code.length;
  const moduleBase = String(moduleUrl || "");
  const out: string[] = [];
  const specs: string[] = [];
  const deferredExports: Array<[string, string]> = [];
  const hoistedExports: string[] = [];
  const emit = (text: string): void => {
    out.push(text);
  };
  const pushSpec = (spec: string): void => {
    specs.push(String(spec));
  };
  const resolveSpec = (spec: string): string => {
    try {
      return new URL(String(spec), moduleBase).href;
    } catch {
      return String(spec);
    }
  };
  const regexKeywords = new Set<string>([
    "return",
    "typeof",
    "case",
    "delete",
    "void",
    "in",
    "new",
    "throw",
    "else",
    "do",
    "yield",
    "await",
    "instanceof",
  ]);
  const isIdStart = (ch: string): boolean =>
    (ch >= "a" && ch <= "z") ||
    (ch >= "A" && ch <= "Z") ||
    ch === "_" ||
    ch === "$";
  const isIdPart = (ch: string): boolean => isIdStart(ch) || (ch >= "0" && ch <= "9");
  const isRegexStart = (last: string): boolean =>
    last === "" || "([{}=,:;!&|?+-*%^~<>".includes(last);
  const skipLineComment = (pos: number): number => {
    let p = pos + 2;
    while (p < n && code[p] !== "\n" && code[p] !== "\r") p += 1;
    return p;
  };
  const skipBlockComment = (pos: number): number => {
    const end = code.indexOf("*/", pos + 2);
    return end < 0 ? n : end + 2;
  };
  const skipTrivia = (pos: number): number => {
    let p = pos;
    while (p < n) {
      const ch = code[p];
      if (/\s/.test(ch)) {
        p += 1;
        continue;
      }
      if (ch === "/" && code[p + 1] === "/") {
        p = skipLineComment(p);
        continue;
      }
      if (ch === "/" && code[p + 1] === "*") {
        p = skipBlockComment(p);
        continue;
      }
      break;
    }
    return p;
  };
  const decodeUnicodeEscape = (raw: string, index: number): EscapeResult => {
    if (raw[index + 1] === "{") {
      const end = raw.indexOf("}", index + 2);
      const hex = end >= 0 ? raw.slice(index + 2, end) : "";
      if (/^[0-9a-fA-F]+$/.test(hex)) {
        return { text: String.fromCodePoint(parseInt(hex, 16)), next: end };
      }
      return { text: "", next: index };
    }
    const hex = raw.slice(index + 1, index + 5);
    if (/^[0-9a-fA-F]{4}$/.test(hex)) {
      return { text: String.fromCharCode(parseInt(hex, 16)), next: index + 4 };
    }
    return { text: "", next: index };
  };
  const decodeEscape = (raw: string, index: number): EscapeResult => {
    const esc = raw[index];
    if (esc === "n") return { text: "\n", next: index };
    if (esc === "r") return { text: "\r", next: index };
    if (esc === "t") return { text: "\t", next: index };
    if (esc === "b") return { text: "\b", next: index };
    if (esc === "f") return { text: "\f", next: index };
    if (esc === "v") return { text: "\v", next: index };
    if (esc === "\n") return { text: "", next: index };
    if (esc === "\r") return { text: "", next: raw[index + 1] === "\n" ? index + 1 : index };
    if (esc === "x") {
      const hex = raw.slice(index + 1, index + 3);
      if (/^[0-9a-fA-F]{2}$/.test(hex)) {
        return { text: String.fromCharCode(parseInt(hex, 16)), next: index + 2 };
      }
      return { text: "x", next: index };
    }
    if (esc === "u") return decodeUnicodeEscape(raw, index);
    return { text: esc, next: index };
  };
  const decodeRaw = (raw: string): string => {
    let s = "";
    for (let p = 0; p < raw.length; p += 1) {
      const ch = raw[p];
      if (ch !== "\\") {
        s += ch;
        continue;
      }
      p += 1;
      if (p >= raw.length) break;
      const decoded = decodeEscape(raw, p);
      s += decoded.text;
      p = decoded.next;
    }
    return s;
  };
  const readString = (start: number): StringInfo => {
    const quote = code[start];
    let j = start + 1;
    let raw = "";
    while (j < n) {
      const ch = code[j];
      if (ch === "\\") {
        raw += ch;
        if (j + 1 < n) {
          raw += code[j + 1];
          j += 2;
        } else {
          j += 1;
        }
        continue;
      }
      if (ch === quote) {
        j += 1;
        break;
      }
      if (ch === "\n" || ch === "\r") break;
      raw += ch;
      j += 1;
    }
    return { end: j, value: decodeRaw(raw) };
  };
  const skipRegex = (start: number): number => {
    let j = start + 1;
    let inClass = false;
    while (j < n) {
      const ch = code[j];
      if (ch === "\\") {
        j += 2;
        continue;
      }
      if (ch === "[") inClass = true;
      else if (ch === "]") inClass = false;
      else if (ch === "/" && !inClass) {
        j += 1;
        break;
      } else if (ch === "\n" || ch === "\r") break;
      j += 1;
    }
    while (j < n && isIdPart(code[j])) j += 1;
    return j;
  };
  const readWord = (start: number): WordInfo | null => {
    if (!isIdStart(code[start])) return null;
    let j = start + 1;
    while (j < n && isIdPart(code[j])) j += 1;
    return { word: code.slice(start, j), end: j };
  };
  const skipTemplateExpr = (start: number): number => {
    let p = start;
    let depth = 1;
    let last = "";
    while (p < n && depth > 0) {
      const c = code[p];
      if (/\s/.test(c)) {
        p += 1;
        continue;
      }
      if (c === "'" || c === '"') {
        p = readString(p).end;
        last = "s";
        continue;
      }
      if (c === "`") {
        p = skipTemplate(p);
        last = "s";
        continue;
      }
      if (c === "/" && code[p + 1] === "/") {
        p = skipLineComment(p);
        continue;
      }
      if (c === "/" && code[p + 1] === "*") {
        p = skipBlockComment(p);
        continue;
      }
      if (c === "/" && isRegexStart(last)) {
        p = skipRegex(p);
        last = "r";
        continue;
      }
      if (isIdStart(c)) {
        const w = readWord(p);
        if (w) {
          last = regexKeywords.has(w.word) ? "" : "a";
          p = w.end;
        } else {
          last = c;
          p += 1;
        }
        continue;
      }
      if (c === "{") {
        depth += 1;
        last = "{";
      } else if (c === "}") {
        depth -= 1;
        last = "}";
      } else {
        last = c;
      }
      p += 1;
    }
    return p;
  };
  const skipTemplate = (start: number): number => {
    let p = start + 1;
    while (p < n) {
      const ch = code[p];
      if (ch === "\\") {
        p += 2;
        continue;
      }
      if (ch === "`") return p + 1;
      if (ch === "$" && code[p + 1] === "{") {
        p = skipTemplateExpr(p + 2);
        continue;
      }
      p += 1;
    }
    return n;
  };
  const findMatching = (start: number, open: string, close: string): number => {
    let depth = 0;
    let pos = start;
    while (pos < n) {
      const ch = code[pos];
      if (ch === "'" || ch === '"') {
        pos = readString(pos).end;
        continue;
      }
      if (ch === "`") {
        pos = skipTemplate(pos);
        continue;
      }
      if (ch === "/" && code[pos + 1] === "/") {
        pos = skipLineComment(pos);
        continue;
      }
      if (ch === "/" && code[pos + 1] === "*") {
        pos = skipBlockComment(pos);
        continue;
      }
      if (ch === open) depth += 1;
      else if (ch === close) {
        depth -= 1;
        if (depth === 0) return pos;
      }
      pos += 1;
    }
    return -1;
  };
  const splitSpecifierParts = (text: string): string[] => {
    const parts: string[] = [];
    let start = 0;
    let quote = "";
    let depth = 0;
    for (let p = 0; p < text.length; p += 1) {
      const ch = text[p];
      if (quote) {
        if (ch === "\\") p += 1;
        else if (ch === quote) quote = "";
        continue;
      }
      if (ch === '"' || ch === "'") {
        quote = ch;
        continue;
      }
      if (ch === "(" || ch === "[" || ch === "{") depth += 1;
      else if (ch === ")" || ch === "]" || ch === "}") depth = Math.max(0, depth - 1);
      else if (ch === "," && depth === 0) {
        parts.push(text.slice(start, p));
        start = p + 1;
      }
    }
    parts.push(text.slice(start));
    return parts;
  };
  const parseSpecifierEntry = (part: string): SpecifierEntry | null => {
    const m =
      /^(?:([A-Za-z_$][\w$]*)|("(?:[^"\\]|\\.)*")|('(?:[^'\\]|\\.)*'))(?:\s+as\s+(?:([A-Za-z_$][\w$]*)|("(?:[^"\\]|\\.)*")|('(?:[^'\\]|\\.)*')))?$/.exec(
        part,
      );
    if (!m) return null;
    let imported = "";
    let importedLiteral = false;
    if (m[1]) imported = m[1];
    else {
      const lit = m[2] || m[3] || "";
      imported = decodeRaw(lit.slice(1, -1));
      importedLiteral = true;
    }
    let alias = "";
    let aliasLiteral = false;
    if (m[4]) alias = m[4];
    else if (m[5] || m[6]) {
      alias = decodeRaw((m[5] || m[6] || "").slice(1, -1));
      aliasLiteral = true;
    } else if (!importedLiteral) alias = m[1] || "";
    return { imported, importedLiteral, alias, aliasLiteral };
  };
  const parseSpecifierParts = (text: string): SpecifierEntry[] => {
    const entries: SpecifierEntry[] = [];
    for (const raw of splitSpecifierParts(text)) {
      const part = raw.trim();
      if (!part) continue;
      const entry = parseSpecifierEntry(part);
      if (entry) entries.push(entry);
    }
    return entries;
  };
  const breaksAfterNewline = (pos: number): boolean => {
    const q = skipTrivia(pos);
    if (q >= n) return true;
    const next = code[q];
    return (
      !".[(*+-/%=<>&|^?!:".includes(next) && next !== "}" && next !== "]" && next !== ")"
    );
  };
  const skipInitializerUntil = (start: number, stops: string[]): number => {
    let pos = start;
    let depth = 0;
    let last = "=";
    while (pos < n) {
      const ch = code[pos];
      if (ch === "'" || ch === '"') {
        pos = readString(pos).end;
        last = "s";
        continue;
      }
      if (ch === "`") {
        pos = skipTemplate(pos);
        last = "s";
        continue;
      }
      if (ch === "/" && code[pos + 1] === "/") {
        pos = skipLineComment(pos);
        continue;
      }
      if (ch === "/" && code[pos + 1] === "*") {
        pos = skipBlockComment(pos);
        continue;
      }
      if (ch === "/" && isRegexStart(last)) {
        pos = skipRegex(pos);
        last = "r";
        continue;
      }
      if (ch === "(" || ch === "[" || ch === "{") {
        depth += 1;
        pos += 1;
        last = ch;
        continue;
      }
      if (ch === ")" || ch === "]" || ch === "}") {
        if (depth === 0) break;
        depth -= 1;
        pos += 1;
        last = ch;
        continue;
      }
      if (depth === 0) {
        if (stops.includes(ch)) break;
        if ((ch === "\n" || ch === "\r") && breaksAfterNewline(pos)) break;
      }
      if (isIdStart(ch)) {
        const w = readWord(pos);
        if (w) {
          last = regexKeywords.has(w.word) ? "" : "a";
          pos = w.end;
          continue;
        }
      }
      if (!/\s/.test(ch)) last = ch;
      pos += 1;
    }
    return pos;
  };
  const isSpreadAt = (pos: number): boolean =>
    code[pos] === "." && code[pos + 1] === "." && code[pos + 2] === ".";
  const appendNames = (names: string[], more: readonly string[]): void => {
    for (const nm of more) names.push(nm);
  };
  const parseObjectKey = (start: number): ObjectKeyResult | null => {
    const ch = code[start];
    if (ch === '"' || ch === "'") return { keyWord: null, pos: readString(start).end };
    if (ch === "[") {
      const close = findMatching(start, "[", "]");
      if (close < 0) return null;
      return { keyWord: null, pos: close + 1 };
    }
    if (isIdStart(ch)) {
      const id = readWord(start);
      if (!id) return null;
      return { keyWord: id.word, pos: id.end };
    }
    return null;
  };
  const parseObjectProperty = (start: number, names: string[]): number | null => {
    let pos: number;
    if (isSpreadAt(start)) {
      const rest = parseBindingPattern(start + 3);
      if (!rest) return null;
      appendNames(names, rest.names);
      pos = rest.pos;
    } else {
      const key = parseObjectKey(start);
      if (!key) return null;
      pos = skipTrivia(key.pos);
      if (code[pos] === ":") {
        const sub = parseBindingPattern(pos + 1);
        if (!sub) return null;
        appendNames(names, sub.names);
        pos = sub.pos;
      } else {
        if (!key.keyWord) return null;
        names.push(key.keyWord);
        pos = skipTrivia(pos);
        if (code[pos] === "=") pos = skipTrivia(skipInitializerUntil(pos + 1, [",", "}"]));
      }
    }
    pos = skipTrivia(pos);
    if (code[pos] === ",") return skipTrivia(pos + 1);
    if (code[pos] === "=") return skipTrivia(skipInitializerUntil(pos + 1, [",", "}"]));
    if (code[pos] === "}") return pos;
    return null;
  };
  const parseObjectBinding = (start: number, names: string[]): number | null => {
    let pos = skipTrivia(start + 1);
    while (pos < n && code[pos] !== "}") {
      if (code[pos] === ",") {
        pos = skipTrivia(pos + 1);
        continue;
      }
      const next = parseObjectProperty(pos, names);
      if (next === null) return null;
      pos = next;
    }
    if (code[pos] !== "}") return null;
    return pos + 1;
  };
  const parseArrayBinding = (start: number, names: string[]): number | null => {
    let pos = skipTrivia(start + 1);
    while (pos < n && code[pos] !== "]") {
      if (code[pos] === ",") {
        pos = skipTrivia(pos + 1);
        continue;
      }
      if (isSpreadAt(pos)) pos = skipTrivia(pos + 3);
      const sub = parseBindingPattern(pos);
      if (!sub) return null;
      appendNames(names, sub.names);
      pos = skipTrivia(sub.pos);
      if (code[pos] === ",") pos = skipTrivia(pos + 1);
      else if (code[pos] !== "]") break;
    }
    if (code[pos] !== "]") return null;
    return pos + 1;
  };
  const parseBindingPattern = (start: number): BindingResult | null => {
    let pos = skipTrivia(start);
    const names: string[] = [];
    const ch = code[pos];
    if (isIdStart(ch)) {
      const id = readWord(pos);
      if (!id) return null;
      names.push(id.word);
      pos = id.end;
    } else if (ch === "{") {
      const next = parseObjectBinding(pos, names);
      if (next === null) return null;
      pos = next;
    } else if (ch === "[") {
      const next = parseArrayBinding(pos, names);
      if (next === null) return null;
      pos = next;
    } else {
      return null;
    }
    pos = skipTrivia(pos);
    if (code[pos] === "=") {
      pos = skipInitializerUntil(pos + 1, [",", ";"]);
      pos = skipTrivia(pos);
    }
    return { names, pos };
  };
  const collectVarDeclNames = (keywordEnd: number): void => {
    let pos = skipTrivia(keywordEnd);
    for (let guard = 0; guard < 64; guard += 1) {
      const bound = parseBindingPattern(pos);
      if (!bound || bound.names.length === 0) break;
      for (const name of bound.names) deferredExports.push([name, name]);
      pos = skipTrivia(bound.pos);
      if (code[pos] === ",") {
        pos = skipTrivia(pos + 1);
        continue;
      }
      break;
    }
  };
  const dynamicMethodAhead = (parenPos: number): boolean => {
    const close = findMatching(parenPos, "(", ")");
    if (close < 0) return false;
    return code[skipTrivia(close + 1)] === "{";
  };
  const emitImport = (pos: number, end: number): ImportEmitResult => {
    let p = pos;
    let def: string | null = null;
    let ns: string | null = null;
    let named: string | null = null;
    let ok = true;
    if (isIdStart(code[p])) {
      const id = readWord(p);
      if (id) {
        def = id.word;
        p = skipTrivia(id.end);
        if (code[p] === ",") p = skipTrivia(p + 1);
      }
    }
    if (code[p] === "*") {
      p = skipTrivia(p + 1);
      const asWord = readWord(p);
      if (asWord && asWord.word === "as") {
        const id = readWord(skipTrivia(asWord.end));
        if (!id) ok = false;
        else {
          ns = id.word;
          p = skipTrivia(id.end);
        }
      } else ok = false;
    } else if (code[p] === "{") {
      const close = findMatching(p, "{", "}");
      if (close < 0) ok = false;
      else {
        named = code.slice(p + 1, close);
        p = skipTrivia(close + 1);
      }
    } else if (def === null) {
      ok = false;
    }
    let spec: string | null = null;
    let nextPos = end;
    if (ok) {
      const fromWord = readWord(p);
      if (!fromWord || fromWord.word !== "from") ok = false;
      else {
        const litPos = skipTrivia(fromWord.end);
        if (code[litPos] !== '"' && code[litPos] !== "'") ok = false;
        else {
          const lit = readString(litPos);
          spec = lit.value;
          nextPos = lit.end;
        }
      }
    }
    if (!ok || spec === null) {
      emit("import");
      return { nextPos: end, lastSig: "a" };
    }
    const resolved = resolveSpec(spec);
    const req = `__ksReq(${JSON.stringify(resolved)})`;
    pushSpec(spec);
    let text = "";
    if (def) text += `var ${def} = ${req}.default;\n`;
    if (ns) text += `var ${ns} = ${req};\n`;
    if (named !== null) {
      for (const entry of parseSpecifierParts(named)) {
        const local = entry.alias;
        if (!local || entry.aliasLiteral) continue;
        if (!/^[A-Za-z_$][\w$]*$/.test(local)) continue;
        text += `var ${local} = ${req}[${JSON.stringify(entry.imported)}];\n`;
      }
    }
    if (!text) text = `${req};\n`;
    emit(text);
    return { nextPos, lastSig: ";" };
  };
  const handleImportWord = (wordEnd: number): EditCursor | null => {
    const p = skipTrivia(wordEnd);
    if (code[p] === ".") {
      const metaPos = skipTrivia(p + 1);
      if (code.startsWith("meta", metaPos) && !isIdPart(code[metaPos + 4])) {
        emit("__ksMeta");
        return { i: metaPos + 4, lastSig: "a" };
      }
      return null;
    }
    if (code[p] === "(" && !dynamicMethodAhead(p)) {
      emit("__ksDyn");
      return { i: wordEnd, lastSig: "a" };
    }
    if (code[p] === '"' || code[p] === "'") {
      const lit = readString(p);
      const resolved = resolveSpec(lit.value);
      pushSpec(lit.value);
      emit(`__ksReq(${JSON.stringify(resolved)});\n`);
      return { i: lit.end, lastSig: ";" };
    }
    const emitted = emitImport(p, wordEnd);
    return { i: emitted.nextPos, lastSig: emitted.lastSig };
  };
  const handleExportBraces = (p: number): EditCursor | null => {
    const close = findMatching(p, "{", "}");
    if (close < 0) return null;
    const entries = parseSpecifierParts(code.slice(p + 1, close));
    const pos = skipTrivia(close + 1);
    const fromWord = readWord(pos);
    if (fromWord && fromWord.word === "from") {
      const litPos = skipTrivia(fromWord.end);
      if (code[litPos] === '"' || code[litPos] === "'") {
        const lit = readString(litPos);
        const resolved = resolveSpec(lit.value);
        const req = `__ksReq(${JSON.stringify(resolved)})`;
        pushSpec(lit.value);
        let text = "";
        for (const entry of entries) {
          const exported = entry.alias;
          if (!exported) continue;
          text += `__exports[${JSON.stringify(exported)}] = ${req}[${JSON.stringify(entry.imported)}];\n`;
        }
        emit(text);
        return { i: lit.end, lastSig: ";" };
      }
    }
    for (const entry of entries) {
      if (entry.importedLiteral) continue;
      if (!/^[A-Za-z_$][\w$]*$/.test(entry.imported)) continue;
      const exported = entry.alias || entry.imported;
      deferredExports.push([entry.imported, exported]);
    }
    return { i: close + 1, lastSig: ";" };
  };
  const handleExportStar = (p: number): EditCursor | null => {
    let pos = skipTrivia(p + 1);
    let alias = "";
    const asWord = readWord(pos);
    if (asWord && asWord.word === "as") {
      const aliasPos = skipTrivia(asWord.end);
      if (code[aliasPos] === '"' || code[aliasPos] === "'") {
        const lit = readString(aliasPos);
        alias = lit.value;
        pos = skipTrivia(lit.end);
      } else {
        const id = readWord(aliasPos);
        if (!id) return null;
        alias = id.word;
        pos = skipTrivia(id.end);
      }
    }
    const fromWord = readWord(pos);
    if (!fromWord || fromWord.word !== "from") return null;
    const litPos = skipTrivia(fromWord.end);
    if (code[litPos] !== '"' && code[litPos] !== "'") return null;
    const lit = readString(litPos);
    const resolved = resolveSpec(lit.value);
    const req = `__ksReq(${JSON.stringify(resolved)})`;
    pushSpec(lit.value);
    if (alias) {
      emit(`(function(__m){__exports[${JSON.stringify(alias)}] = __m;})(${req});\n`);
    } else {
      emit(
        `(function(__m){for(var __k in __m){if(__k!=="default"&&` +
          `Object.prototype.hasOwnProperty.call(__m,__k))` +
          `__exports[__k]=__m[__k];}})(${req});\n`,
      );
    }
    return { i: lit.end, lastSig: ";" };
  };
  const handleExportDefault = (defaultEnd: number, prevLastSig: string): EditCursor => {
    let prefix = "__exports.default = ";
    const afterDefault = skipTrivia(defaultEnd);
    const head = readWord(afterDefault);
    let declName = "";
    let fnDecl = false;
    if (head && head.word === "function") {
      fnDecl = true;
      let np = skipTrivia(head.end);
      if (code[np] === "*") np = skipTrivia(np + 1);
      const id = readWord(np);
      if (id) declName = id.word;
    } else if (head && head.word === "class") {
      const id = readWord(skipTrivia(head.end));
      if (id) declName = id.word;
    } else if (head && head.word === "async") {
      const fn = readWord(skipTrivia(head.end));
      if (fn && fn.word === "function") {
        fnDecl = true;
        let np = skipTrivia(fn.end);
        if (code[np] === "*") np = skipTrivia(np + 1);
        const id = readWord(np);
        if (id) declName = id.word;
      }
    }
    if (fnDecl && declName) {
      hoistedExports.push(`__exports.default = ${declName};\n`);
      return { i: defaultEnd, lastSig: prevLastSig };
    }
    if (declName) prefix = `var ${declName} = ${prefix}`;
    emit(prefix);
    return { i: defaultEnd, lastSig: "=" };
  };
  const handleExportDeclaration = (
    kw: WordInfo,
    exportEnd: number,
    prevLastSig: string,
  ): EditCursor => {
    if (kw.word === "function") {
      let np = skipTrivia(kw.end);
      if (code[np] === "*") np = skipTrivia(np + 1);
      const id = readWord(np);
      if (id) hoistedExports.push(`__exports[${JSON.stringify(id.word)}] = ${id.word};\n`);
    } else if (kw.word === "class") {
      const id = readWord(skipTrivia(kw.end));
      if (id) deferredExports.push([id.word, id.word]);
    } else {
      collectVarDeclNames(kw.end);
    }
    return { i: exportEnd, lastSig: prevLastSig };
  };
  const handleExportWord = (exportEnd: number, prevLastSig: string): EditCursor | null => {
    const p = skipTrivia(exportEnd);
    const next = code[p];
    if (next === "{") return handleExportBraces(p);
    if (next === "*") return handleExportStar(p);
    if (!isIdStart(next)) return null;
    const kw = readWord(p);
    if (!kw) return null;
    if (kw.word === "default") return handleExportDefault(kw.end, prevLastSig);
    if (kw.word === "async") {
      const fn = readWord(skipTrivia(kw.end));
      if (fn && fn.word === "function") {
        let np = skipTrivia(fn.end);
        if (code[np] === "*") np = skipTrivia(np + 1);
        const id = readWord(np);
        if (id) hoistedExports.push(`__exports[${JSON.stringify(id.word)}] = ${id.word};\n`);
        return { i: exportEnd, lastSig: prevLastSig };
      }
    }
    if (
      kw.word === "function" ||
      kw.word === "class" ||
      kw.word === "const" ||
      kw.word === "let" ||
      kw.word === "var"
    ) {
      return handleExportDeclaration(kw, exportEnd, prevLastSig);
    }
    return null;
  };
  let i = 0;
  let lastSig = "";
  while (i < n) {
    const ch = code[i];
    if (/\s/.test(ch)) {
      emit(ch);
      i += 1;
      continue;
    }
    if (ch === "/" && code[i + 1] === "/") {
      const end = skipLineComment(i);
      emit(code.slice(i, end));
      i = end;
      continue;
    }
    if (ch === "/" && code[i + 1] === "*") {
      const end = skipBlockComment(i);
      emit(code.slice(i, end));
      i = end;
      continue;
    }
    if (ch === "'" || ch === '"') {
      const lit = readString(i);
      emit(code.slice(i, lit.end));
      i = lit.end;
      lastSig = "s";
      continue;
    }
    if (ch === "`") {
      const end = skipTemplate(i);
      emit(code.slice(i, end));
      i = end;
      lastSig = "s";
      continue;
    }
    if (ch === "/" && isRegexStart(lastSig)) {
      const end = skipRegex(i);
      emit(code.slice(i, end));
      i = end;
      lastSig = "r";
      continue;
    }
    if (isIdStart(ch)) {
      const wordInfo = readWord(i);
      if (!wordInfo) {
        emit(ch);
        lastSig = ch;
        i += 1;
        continue;
      }
      const word = wordInfo.word;
      const end = wordInfo.end;
      const propertyAccess = lastSig === "." || lastSig === "#";
      if (word === "import" && !propertyAccess) {
        const result = handleImportWord(end);
        if (result) {
          i = result.i;
          lastSig = result.lastSig;
          continue;
        }
      }
      if (word === "export" && !propertyAccess) {
        const result = handleExportWord(end, lastSig);
        if (result) {
          i = result.i;
          lastSig = result.lastSig;
          continue;
        }
      }
      emit(word);
      i = end;
      lastSig = regexKeywords.has(word) ? "" : "a";
      continue;
    }
    emit(ch);
    lastSig = ch;
    i += 1;
  }
  if (hoistedExports.length > 0) out.unshift(hoistedExports.join(""));
  for (const [local, exported] of deferredExports) {
    out.push(`__exports[${JSON.stringify(exported)}] = ${local};\n`);
  }
  return { code: out.join(""), specs };
}

export function moduleSourceSpecs(source: string, moduleUrl: string): string[] {
  return transformModuleSource(source, moduleUrl).specs;
}

export function extractModuleScripts(html: string): { html: string; entries: ModuleEntry[] } {
  const entries: ModuleEntry[] = [];
  const re = /<script\b([^>]*)>([\s\S]*?)<\/script\s*>/gi;
  let out = "";
  let last = 0;
  let match: RegExpExecArray | null;
  while ((match = re.exec(html)) !== null) {
    const attrs = tagAttrs("<script" + match[1] + ">");
    const type = (attrs["type"] || "").trim().toLowerCase();
    if (type !== "module") continue;
    out += html.slice(last, match.index);
    last = match.index + match[0].length;
    const src = attrs["src"] || "";
    if (src) entries.push({ url: src, source: null, isExternal: true });
    else entries.push({ url: "", source: match[2] || "", isExternal: false });
  }
  if (entries.length === 0) return { html, entries };
  out += html.slice(last);
  return { html: out, entries };
}

export function extractModulePreloads(html: string, baseUrl: string): string[] {
  const urls: string[] = [];
  const seen = new Set<string>();
  for (const match of html.matchAll(/<link\b[^>]*>/gi)) {
    const attrs = tagAttrs(match[0]);
    const rel = (attrs["rel"] || "").toLowerCase().split(/\s+/);
    if (!rel.includes("modulepreload")) continue;
    const href = (attrs["href"] || "").trim();
    if (!href) continue;
    let url: string;
    try {
      url = new URL(href, baseUrl).href;
    } catch {
      continue;
    }
    if (seen.has(url)) continue;
    seen.add(url);
    urls.push(url);
  }
  return urls;
}

export function buildModuleBundle(
  entries: readonly ModuleEntry[],
  defs: ReadonlyMap<string, string>,
): string {
  const lines = [
    "(function(){",
    "var __ksM = {};",
    "var __ksDefs = {};",
    "var __ksLoading = {};",
    `var __ksTransform = ${transformModuleSource.toString()};`,
    "function __ksDynImport(spec, base){" +
      "var url;try{url=new URL(String(spec),base).href;}catch(e){url=String(spec);}" +
      "if(__ksDefs[url])return Promise.resolve().then(function(){return __ksReq(url);});" +
      "if(__ksLoading[url])return __ksLoading[url];" +
      "var promise=new Promise(function(resolve,reject){" +
      "var seen={};var pending=0;var failed=false;" +
      "function loadOne(u){" +
      "if(seen[u]||__ksDefs[u])return;seen[u]=true;pending+=1;" +
      "var fp;try{fp=fetch(u);}catch(e){if(!failed){failed=true;reject(e);}return;}" +
      "Promise.resolve(fp).then(function(resp){" +
      "if(!resp||resp.ok===false)throw new Error('Failed to load module '+u);" +
      "return resp.text();" +
      "}).then(function(src){" +
      "var tr=__ksTransform(String(src||''),u);var body=tr.code;var specs=tr.specs||[];" +
      "if(!__ksDefs[u]){__ksDefs[u]=function(__exports,__ksReq,__ksMeta,__ksDyn){" +
      "var fn=new Function('__exports','__ksReq','__ksMeta','__ksDyn',body);" +
      "fn(__exports,__ksReq,__ksMeta,__ksDyn);};}" +
      "for(var k=0;k<specs.length;k++){var spec=specs[k];" +
      "if(typeof spec!=='string')continue;var dep;" +
      "try{dep=new URL(spec,u).href;}catch(e2){dep=spec;}" +
      "loadOne(dep);}" +
      "pending-=1;if(pending===0&&!failed){var ns=__ksReq(url);resolve(ns);}" +
      "},function(err){if(!failed){failed=true;reject(err);}});" +
      "}" +
      "loadOne(url);" +
      "});" +
      "__ksLoading[url]=promise;" +
      "promise.then(function(){delete __ksLoading[url];},function(){delete __ksLoading[url];});" +
      "return promise;}" +
      "function __ksReq(u){" +
      "if(__ksM[u])return __ksM[u];var e={};__ksM[u]=e;var d=__ksDefs[u];" +
      "if(d){var meta={url:u,resolve:function(s){try{return new URL(s,u).href;}catch(err){return String(s);}}};" +
      "var dyn=function(s){return __ksDynImport(s,u);};" +
      "try{d(e,__ksReq,meta,dyn);}catch(err){setTimeout(function(){throw err;},0);}}" +
      "return e;}",
  ];
  for (const [url, source] of defs) {
    const body = transformModuleSource(source, url).code;
    lines.push(
      `__ksDefs[${JSON.stringify(url)}] = function(__exports, __ksReq, __ksMeta, __ksDyn) {\n${body}\n};`,
    );
  }
  for (const entry of entries) {
    lines.push(`__ksReq(${JSON.stringify(entry.url)});`);
  }
  lines.push("})();");
  return lines.join("\n");
}

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Canonical leading-doctype sniffer and XHTML prolog check for the engine and page isolate.

export interface LeadingDoctype {
  markup: string;
  name: string;
  publicId: string;
  systemId: string;
  end: number;
}

export interface DoctypeIdentifiers {
  name: string;
  publicId: string;
  systemId: string;
}

const DOCTYPE_OPEN = "<!doctype";
const QUOTED_ID_RE = /^\s*("([^"]*)"|'([^']*)')/;
const NORMALIZED_DOCTYPE_RE =
  /^([^\s>]+)(?:\s+(PUBLIC|SYSTEM)\s*(?:"([^"]*)"|'([^']*)')(?:\s*(?:"([^"]*)"|'([^']*)'))?)?$/i;

// JS `\s` code points, which the leading-trivia scan matches.
function isJsWhitespace(code: number): boolean {
  return (
    code === 0x09 ||
    code === 0x0a ||
    code === 0x0b ||
    code === 0x0c ||
    code === 0x0d ||
    code === 0x20 ||
    code === 0xa0 ||
    code === 0x1680 ||
    (code >= 0x2000 && code <= 0x200a) ||
    code === 0x2028 ||
    code === 0x2029 ||
    code === 0x202f ||
    code === 0x205f ||
    code === 0x3000 ||
    code === 0xfeff
  );
}

function isWordChar(char: string | undefined): boolean {
  if (char === undefined) return false;
  return /[0-9A-Za-z_]/.test(char);
}

// A comment ends at its first `-->`, and a declaration at its first `?>`. Lazy matches span
// several tokens and backtrack exponentially on repeated empty comments/declarations, so this
// scans forward once.
function skipLeadingDoctypeTrivia(html: string): number | null {
  let i = 0;
  while (i < html.length) {
    const code = html.charCodeAt(i);
    if (isJsWhitespace(code)) {
      i += 1;
    } else if (html.startsWith("<!--", i)) {
      const end = html.indexOf("-->", i + 4);
      if (end < 0) return null;
      i = end + 3;
    } else if (html.startsWith("<?", i)) {
      const end = html.indexOf("?>", i + 2);
      if (end < 0) return null;
      i = end + 2;
    } else {
      break;
    }
  }
  return i;
}

function takeQuotedDoctypeId(text: string): { value: string; rest: string } | null {
  const match = QUOTED_ID_RE.exec(text);
  if (!match) return null;
  return { value: match[2] ?? match[3] ?? "", rest: text.slice(match[0].length) };
}

function parseDoctypeFields(body: string): DoctypeIdentifiers {
  const nameMatch = /^([^\s>]+)/.exec(body);
  if (!nameMatch) return { name: "", publicId: "", systemId: "" };
  const name = nameMatch[1] ?? "";
  let rest = body.slice(nameMatch[0].length).trimStart();
  if (rest.length === 0) return { name, publicId: "", systemId: "" };
  const keywordMatch = /^(public|system)(?=[\s"']|$)/i.exec(rest);
  if (!keywordMatch) return { name, publicId: "", systemId: "" };
  const isPublic = (keywordMatch[1] ?? "").toLowerCase() === "public";
  rest = rest.slice(keywordMatch[0].length);
  const first = takeQuotedDoctypeId(rest);
  if (!first) return { name, publicId: "", systemId: "" };
  if (!isPublic) return { name, publicId: "", systemId: first.value };
  const second = takeQuotedDoctypeId(first.rest);
  return { name, publicId: first.value, systemId: second?.value ?? "" };
}

function parseDoctypeMarkup(raw: string, end: number): LeadingDoctype {
  const body = raw.slice(DOCTYPE_OPEN.length, -1).trim();
  const fields = parseDoctypeFields(body);
  const parsed = NORMALIZED_DOCTYPE_RE.exec(body);
  if (!parsed) return { markup: raw, ...fields, end };

  const name = parsed[1]?.toLowerCase() ?? "html";
  const keyword = parsed[2]?.toUpperCase();
  const firstId = parsed[3] ?? parsed[4];
  const secondId = parsed[5] ?? parsed[6];
  const quote = (value: string) => (value.includes('"') ? `'${value}'` : `"${value}"`);
  if (keyword === "PUBLIC" && firstId !== undefined) {
    const system = secondId === undefined ? "" : ` ${quote(secondId)}`;
    return { markup: `<!DOCTYPE ${name} PUBLIC ${quote(firstId)}${system}>`, ...fields, end };
  }
  if (keyword === "SYSTEM" && firstId !== undefined) {
    return { markup: `<!DOCTYPE ${name} SYSTEM ${quote(firstId)}>`, ...fields, end };
  }
  return { markup: `<!DOCTYPE ${name}>`, ...fields, end };
}

/** The leading doctype, normalised, its original-case fields, and the UTF-16 offset past it. */
export function parseLeadingDoctype(html: string): LeadingDoctype | null {
  const start = skipLeadingDoctypeTrivia(html);
  if (start === null) return null;
  if (html.slice(start, start + DOCTYPE_OPEN.length).toLowerCase() !== DOCTYPE_OPEN) return null;
  const afterOpen = start + DOCTYPE_OPEN.length;
  if (isWordChar(html[afterOpen])) return null;
  const close = html.indexOf(">", afterOpen);
  if (close < 0) return null;
  return parseDoctypeMarkup(html.slice(start, close + 1), close + 1);
}

/** The leading doctype's identifiers, or null when the document opens with none. */
export function leadingDoctypeOf(html: string): DoctypeIdentifiers | null {
  const doctype = parseLeadingDoctype(html);
  if (!doctype) return null;
  return { name: doctype.name, publicId: doctype.publicId, systemId: doctype.systemId };
}

// blitz-html already routes XHTML PUBLIC/SYSTEM doctypes to its XML parser. A bare
// `<html xmlns=...>` or a plain `<!DOCTYPE html>` before it still needs the prolog. A
// PUBLIC/SYSTEM doctype or internal subset must keep its position: the prolog becomes a
// synthetic empty comment before it, and the HTML doctype scan only matches `^<!doctype`.
export function needsXhtmlXmlProlog(sniffHead: string): boolean {
  // Only an XML declaration counts as a prolog: `<?xml-stylesheet ...?>` and `<?xml-model ...?>`
  // are processing instructions, and XHTML served without a declaration still needs one.
  if (sniffHead.length === 0 || /^<\?xml(?:\s|\?>)/.test(sniffHead)) return false;
  return !/^<!doctype\b[^>]*(?:public|system|\[)/i.test(sniffHead);
}

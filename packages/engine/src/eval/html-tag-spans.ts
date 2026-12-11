// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Finds markup tag spans with monotone cursors, so page-controlled documents cost linear work.
// The result intentionally keeps the byte-level behavior of the regexes it replaces (literal ">"
// inside quotes, removal inside comments, nonnested pairing) rather than HTML tree-building.

type HtmlTagName = "script" | "noscript" | "meta" | "astro-island";

const SPACE = /\s/;

function matchesAsciiLower(text: string, offset: number, lowerName: string): boolean {
  if (offset + lowerName.length > text.length) return false;
  for (let i = 0; i < lowerName.length; i++) {
    const code = text.charCodeAt(offset + i);
    const lower = code >= 0x41 && code <= 0x5a ? code | 0x20 : code;
    if (lower !== lowerName.charCodeAt(i)) return false;
  }
  return true;
}

function isAsciiWordChar(code: number): boolean {
  return (
    (code >= 0x30 && code <= 0x39) ||
    (code >= 0x41 && code <= 0x5a) ||
    (code >= 0x61 && code <= 0x7a) ||
    code === 0x5f
  );
}

/** End offset just past a `</name ...>` close tag at or after `from`, or -1 when there is none. */
function closingTagEnd(text: string, name: HtmlTagName, from: number): number {
  let cursor = from;
  while (cursor < text.length) {
    const close = text.indexOf("<", cursor);
    if (close < 0) return -1;
    const closeNameEnd = close + 2 + name.length;
    if (text.charCodeAt(close + 1) !== 0x2f || !matchesAsciiLower(text, close + 2, name)) {
      cursor = close + 1;
      continue;
    }
    let next = closeNameEnd;
    while (next < text.length && SPACE.test(text[next] ?? "")) next++;
    if (text.charCodeAt(next) === 0x3e) return next + 1;
    cursor = next;
  }
  return -1;
}

/** Tag spans as `[start, end)` offsets into `text`, in document order and non-overlapping. */
export function htmlTagSpans(
  text: string,
  name: HtmlTagName,
  paired: boolean,
): Array<readonly [number, number]> {
  const spans: Array<readonly [number, number]> = [];
  let pos = 0;
  while (pos < text.length) {
    const start = text.indexOf("<", pos);
    if (start < 0) break;
    const endName = start + 1 + name.length;
    // A trailing word character means this is a longer name (`<scripts>`), like a `\b` boundary.
    if (
      !matchesAsciiLower(text, start + 1, name) ||
      (endName < text.length && isAsciiWordChar(text.charCodeAt(endName)))
    ) {
      pos = start + 1;
      continue;
    }
    const gt = text.indexOf(">", endName);
    if (gt < 0) break;
    let end = gt + 1;
    if (paired) {
      const closeEnd = closingTagEnd(text, name, end);
      // An opener with no close tag removes nothing, matching the lazy regex it replaces.
      if (closeEnd < 0) break;
      end = closeEnd;
    }
    spans.push([start, end]);
    pos = end;
  }
  return spans;
}

/** Removes `spans` from `text` with one join instead of repeated growing-prefix concatenation. */
export function removeHtmlTagSpans(
  text: string,
  spans: ReadonlyArray<readonly [number, number]>,
): string {
  if (spans.length === 0) return text;
  const parts: string[] = [];
  let previousEnd = 0;
  for (const [start, end] of spans) {
    parts.push(text.slice(previousEnd, start));
    previousEnd = end;
  }
  parts.push(text.slice(previousEnd));
  return parts.join("");
}

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Minimal WebVTT cue parser for <track> resources. It ignores regions, styling, and
// nested cue markup, and caps the work so a malformed or huge file stays bounded.

export interface ParsedWebVttCue {
  readonly id: string;
  readonly startTime: number;
  readonly endTime: number;
  readonly text: string;
}

const MAX_VTT_BYTES = 2 * 1024 * 1024;
const MAX_VTT_LINES = 100_000;
const MAX_VTT_CUES = 10_000;
const TIMESTAMP = /^(?:(\d+):)?(\d{1,2}):(\d{2})\.(\d{3})$/;

function parseTimestamp(raw: string): number | null {
  const match = TIMESTAMP.exec(raw);
  if (match === null) return null;
  const hours = match[1] === undefined ? 0 : Number(match[1]);
  const minutes = Number(match[2]);
  const seconds = Number(match[3]);
  const millis = Number(match[4]);
  if (!Number.isFinite(hours) || minutes > 59 || seconds > 59) return null;
  // A very long hour field is finite on its own but its seconds value overflows to Infinity.
  const total = hours * 3600 + minutes * 60 + seconds + millis / 1000;
  return Number.isFinite(total) ? total : null;
}

interface CueTiming {
  readonly start: number;
  readonly end: number;
}

function parseTiming(line: string): CueTiming | null {
  const arrow = line.indexOf("-->");
  if (arrow < 0) return null;
  const start = parseTimestamp(line.slice(0, arrow).trim());
  if (start === null) return null;
  const afterArrow = line.slice(arrow + 3).trim();
  const endToken = /^\S+/.exec(afterArrow)?.[0];
  if (endToken === undefined) return null;
  const end = parseTimestamp(endToken);
  if (end === null) return null;
  return { start, end };
}

/** Returns the cues in a WebVTT file, or null when the header is missing. */
export function parseWebVtt(source: string): ParsedWebVttCue[] | null {
  if (source.length > MAX_VTT_BYTES) return null;
  let body = source;
  if (body.charCodeAt(0) === 0xfeff) body = body.slice(1);
  const lines = body.replace(/\r\n?/g, "\n").split("\n");
  if (!/^WEBVTT(?:[ \t]|$)/.test((lines[0] ?? "").trim())) return null;

  const lineAt = (i: number): string => lines[i] ?? "";
  const cues: ParsedWebVttCue[] = [];
  let index = 1;
  let scanned = 0;
  while (index < lines.length && cues.length < MAX_VTT_CUES && scanned < MAX_VTT_LINES) {
    if (lineAt(index).trim() === "") {
      index++;
      scanned++;
      continue;
    }
    let id = "";
    let timingIndex = index;
    if (!lineAt(timingIndex).includes("-->")) {
      id = lineAt(timingIndex).trim();
      timingIndex++;
      if (timingIndex >= lines.length) break;
    }
    const timing = parseTiming(lineAt(timingIndex));
    if (timing === null) {
      index = timingIndex + 1;
      while (index < lines.length && lineAt(index).trim() !== "" && scanned < MAX_VTT_LINES) {
        index++;
        scanned++;
      }
      continue;
    }
    const text: string[] = [];
    let cursor = timingIndex + 1;
    while (cursor < lines.length && scanned < MAX_VTT_LINES) {
      // Only an empty line ends a cue; a whitespace-only line is payload text. A missing
      // blank line between cues ends this cue where the next timing line starts.
      if (lineAt(cursor) === "" || lineAt(cursor).includes("-->")) break;
      text.push(lineAt(cursor));
      cursor++;
      scanned++;
    }
    cues.push({ id, startTime: timing.start, endTime: timing.end, text: text.join("\n") });
    index = cursor;
  }
  return cues;
}

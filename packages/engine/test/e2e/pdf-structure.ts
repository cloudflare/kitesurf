// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { inflateSync } from "node:zlib";

export type PdfPage = {
  widthPt: number;
  heightPt: number;
  text: string;
  fills: string[];
  imageDraws: number;
  /** CSS px from the page's left and top edges to the first text baseline. */
  firstText: { x: number; y: number } | null;
};

type Matrix = [number, number, number, number, number, number];
type MediaBox = [number, number, number, number];

// Row-vector product: `a` is applied first, then `b`.
function multiply(a: Matrix, b: Matrix): Matrix {
  return [
    a[0] * b[0] + a[1] * b[2],
    a[0] * b[1] + a[1] * b[3],
    a[2] * b[0] + a[3] * b[2],
    a[2] * b[1] + a[3] * b[3],
    a[4] * b[0] + a[5] * b[2] + b[4],
    a[4] * b[1] + a[5] * b[3] + b[5],
  ];
}

function parseHex(hex: string | undefined): number {
  return parseInt(hex ?? "0", 16);
}

function decodeHexes(font: Map<number, string>, hexes: string[], width: number): string {
  let run = "";
  for (const h of hexes)
    for (let i = 0; i + width <= h.length; i += width)
      run += font.get(parseHex(h.slice(i, i + width))) ?? "";
  return run;
}

const ESCAPES: Record<string, string> = { n: "\n", r: "\r", t: "\t", b: "\b", f: "\f" };

/** The strings of a `TJ` array as hex: `<…>` as it is, `(…)` with its escapes decoded. */
function shownHexes(array: string): string[] {
  const hexes: string[] = [];
  for (let i = 0; i < array.length; i++) {
    if (array[i] === "<") {
      const end = array.indexOf(">", i);
      hexes.push(array.slice(i + 1, end));
      i = end;
    }
    if (array[i] !== "(") continue;
    let bytes = "";
    for (let depth = 1; ++i < array.length;) {
      let char = array[i] ?? "";
      if (char === "(") depth++;
      else if (char === ")" && --depth === 0) break;
      else if (char === "\\") {
        const octal = array.slice(i + 1).match(/^[0-7]{1,3}/)?.[0];
        const escaped = array[i + 1] ?? "";
        char = octal ? String.fromCharCode(parseInt(octal, 8)) : (ESCAPES[escaped] ?? escaped);
        i += octal?.length ?? 1;
      }
      bytes += char;
    }
    hexes.push(Buffer.from(bytes, "latin1").toString("hex"));
  }
  return hexes;
}

export function pdfPages(bytes: Uint8Array): PdfPage[] {
  const raw = Buffer.from(bytes).toString("latin1");
  const objs = new Map<number, string>();
  for (const m of raw.matchAll(/(\d+)\s+0\s+obj\b/g)) {
    const start = (m.index ?? 0) + m[0].length;
    objs.set(Number(m[1]), raw.slice(start, raw.indexOf("endobj", start)));
  }
  const stream = (body: string): string => {
    const at = body.indexOf("stream");
    if (at < 0) return "";
    const from = body.indexOf("\n", at) + 1;
    const data = Buffer.from(body.slice(from, body.lastIndexOf("endstream")), "latin1");
    return (body.slice(0, at).includes("/FlateDecode") ? inflateSync(data) : data).toString(
      "latin1",
    );
  };
  const refOf = (body: string, key: string): number => {
    const m = body.match(new RegExp(`/${key}\\s+(\\d+)\\s+0\\s+R`));
    return m ? Number(m[1]) : -1;
  };
  const cmapOf = (font: number): Map<number, string> => {
    const cmap = new Map<number, string>();
    const tu = refOf(objs.get(font) ?? "", "ToUnicode");
    const text = tu >= 0 ? stream(objs.get(tu) ?? "") : "";
    for (const blk of text.matchAll(/beginbfchar(.*?)endbfchar/gs))
      for (const m of (blk[1] ?? "").matchAll(/<([0-9a-fA-F]+)>\s*<([0-9a-fA-F]+)>/g))
        cmap.set(parseHex(m[1]), String.fromCodePoint(parseHex(m[2])));
    for (const blk of text.matchAll(/beginbfrange(.*?)endbfrange/gs))
      for (const m of (blk[1] ?? "").matchAll(
        /<([0-9a-fA-F]+)>\s*<([0-9a-fA-F]+)>\s*<([0-9a-fA-F]+)>/g,
      )) {
        const lo = parseHex(m[1]);
        const hi = parseHex(m[2]);
        const dst = parseHex(m[3]);
        for (let i = lo; i <= hi; i++) cmap.set(i, String.fromCodePoint(dst + i - lo));
      }
    return cmap;
  };
  const order: number[] = [];
  const catalog = [...objs.values()].find((b) => /\/Type\s*\/Catalog/.test(b)) ?? "";
  const walk = (num: number): void => {
    const body = objs.get(num) ?? "";
    if (/\/Type\s*\/Pages/.test(body)) {
      for (const k of (body.match(/\/Kids\s*\[(.*?)\]/s)?.[1] ?? "").matchAll(/(\d+)\s+0\s+R/g))
        walk(Number(k[1]));
    } else if (/\/Type\s*\/Page\b/.test(body)) {
      order.push(num);
    }
  };
  walk(refOf(catalog, "Pages"));
  const mediaBox = (num: number): MediaBox => {
    for (let cur = num; cur >= 0;) {
      const body = objs.get(cur) ?? "";
      const m = body.match(/\/MediaBox\s*\[([^\]]*)\]/);
      if (m) {
        const parts = (m[1] ?? "").trim().split(/\s+/).map(Number);
        return [parts[0] ?? 0, parts[1] ?? 0, parts[2] ?? 612, parts[3] ?? 792];
      }
      cur = refOf(body, "Parent");
    }
    return [0, 0, 612, 792];
  };
  const num = "(-?[\\d.]+)";
  const token = new RegExp(
    `/([^\\s/]+)\\s+[\\d.]+\\s+Tf` +
      `|${num}\\s+${num}\\s+${num}\\s+${num}\\s+${num}\\s+${num}\\s+cm` +
      `|${num}\\s+${num}\\s+${num}\\s+${num}\\s+${num}\\s+${num}\\s+Tm` +
      `|${num}\\s+${num}\\s+T[dD]|${num}\\s+TL|${num}\\s+${num}\\s+${num}\\s+rg` +
      `|<([0-9a-fA-F]*)>\\s*Tj|\\[(.*?)\\]\\s*TJ|\\((.*?)\\)\\s*Tj` +
      `|\\b(q|Q|BT|ET|T\\*)\\b`,
    "gs",
  );
  const values = (m: RegExpMatchArray, from: number): Matrix => [
    Number(m[from]),
    Number(m[from + 1]),
    Number(m[from + 2]),
    Number(m[from + 3]),
    Number(m[from + 4]),
    Number(m[from + 5]),
  ];
  return order.map((pageNum) => {
    const body = objs.get(pageNum) ?? "";
    const box = mediaBox(pageNum);
    const resNum = refOf(body, "Resources");
    const res = resNum >= 0 ? (objs.get(resNum) ?? "") : body;
    const fonts = new Map<string, Map<number, string>>();
    for (const f of (res.match(/\/Font\s*<<(.*?)>>/s)?.[1] ?? "").matchAll(
      /\/([^\s/]+)\s+(\d+)\s+0\s+R/g,
    ))
      fonts.set(f[1] ?? "", cmapOf(Number(f[2])));
    const contentNum = refOf(body, "Contents");
    const content = contentNum >= 0 ? stream(objs.get(contentNum) ?? "") : "";
    let ctm: Matrix = [1, 0, 0, 1, 0, 0];
    let tm: Matrix = [1, 0, 0, 1, 0, 0];
    let tlm: Matrix = tm;
    let leading = 0;
    let font: Map<number, string> | undefined;
    const stack: Matrix[] = [];
    let text = "";
    let firstText: { x: number; y: number } | null = null;
    const fills: string[] = [];
    for (const m of content.matchAll(token)) {
      const g = m.slice(1);
      if (g[0]) {
        font = fonts.get(g[0]);
      } else if (g[1] !== undefined) {
        ctm = multiply(values(m, 2), ctm);
      } else if (g[7] !== undefined) {
        tm = values(m, 8);
        tlm = tm;
      } else if (g[13] !== undefined) {
        tlm = multiply([1, 0, 0, 1, Number(g[13]), Number(g[14])], tlm);
        tm = tlm;
      } else if (g[15] !== undefined) {
        leading = Number(g[15]);
      } else if (g[16] !== undefined) {
        fills.push([g[16], g[17], g[18]].map((v) => Math.round(Number(v) * 255)).join(","));
      } else if (g[19] !== undefined || g[20] !== undefined || g[21] !== undefined) {
        let run = g[21] ?? "";
        if (font && (g[19] !== undefined || g[20] !== undefined)) {
          const width = Math.max(...[...font.keys()].map((k) => (k > 255 ? 4 : 2)), 2);
          const hexes = g[19] !== undefined ? [g[19]] : shownHexes(g[20] ?? "");
          run = decodeHexes(font, hexes, width);
        }
        if (run.trim() && !firstText) {
          const full = multiply(tm, ctm);
          firstText = {
            x: (full[4] * 96) / 72,
            y: ((box[3] - full[5]) * 96) / 72,
          };
        }
        text += run;
      } else {
        const op = g[22];
        if (op === "q") stack.push(ctm);
        else if (op === "Q") ctm = stack.pop() ?? [1, 0, 0, 1, 0, 0];
        else if (op === "BT") tm = [1, 0, 0, 1, 0, 0];
        else if (op === "T*") {
          tlm = multiply([1, 0, 0, 1, 0, -leading], tlm);
          tm = tlm;
        }
      }
    }
    const imageDraws = (content.match(/\bDo\b/g) ?? []).length;
    return {
      widthPt: box[2] - box[0],
      heightPt: box[3] - box[1],
      text,
      fills: fills.filter((c) => c !== "255,255,255"),
      imageDraws,
      firstText,
    };
  });
}

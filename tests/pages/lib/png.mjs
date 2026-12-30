// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import zlib from "node:zlib";

/** @typedef {{ w: number, h: number, bpp: number, data: Buffer }} DecodedPng */

/**
 * Decode an 8-bit RGB or RGBA PNG into packed RGB/RGBA bytes.
 * @param {Buffer} buf @returns {DecodedPng}
 */
export function decodePng(buf) {
  let pos = 8,
    w = 0,
    h = 0,
    bd = 0,
    ct = 0;
  const idat = [];
  while (pos + 8 <= buf.length) {
    const len = buf.readUInt32BE(pos);
    const type = buf.toString("ascii", pos + 4, pos + 8);
    const data = buf.subarray(pos + 8, pos + 8 + len);
    if (type === "IHDR") {
      w = data.readUInt32BE(0);
      h = data.readUInt32BE(4);
      bd = data[8];
      ct = data[9];
    } else if (type === "IDAT") idat.push(data);
    pos += 12 + len;
  }
  if (bd !== 8 || (ct !== 2 && ct !== 6)) throw new Error(`unsupported png ${bd} ${ct}`);
  if (w <= 0 || h <= 0) throw new Error("png missing IHDR");
  const bpp = ct === 6 ? 4 : 3;
  const raw = zlib.inflateSync(Buffer.concat(idat));
  const stride = w * bpp;
  if (raw.length < h * (stride + 1)) throw new Error("png data truncated");
  const data = Buffer.alloc(h * stride);
  for (let y = 0; y < h; y++) {
    const start = y * (stride + 1);
    const ft = raw[start];
    const src = raw.subarray(start + 1, start + 1 + stride);
    const dst = data.subarray(y * stride, (y + 1) * stride);
    const prev = y ? data.subarray((y - 1) * stride, y * stride) : null;
    for (let x = 0; x < stride; x++) {
      const a = x >= bpp ? dst[x - bpp] : 0;
      const b = prev ? prev[x] : 0;
      const c = prev && x >= bpp ? prev[x - bpp] : 0;
      let v = src[x];
      if (ft === 1) v += a;
      else if (ft === 2) v += b;
      else if (ft === 3) v += (a + b) >> 1;
      else if (ft === 4) {
        const p = a + b - c,
          pa = Math.abs(p - a),
          pb = Math.abs(p - b),
          pc = Math.abs(p - c);
        v += pa <= pb && pa <= pc ? a : pb <= pc ? b : c;
      }
      dst[x] = v & 255;
    }
  }
  return { w, h, bpp, data };
}

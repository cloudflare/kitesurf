// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Pure TypeScript Mandelbrot kernel compiled via `ts-aot` into BOTH:
//   - `assets/mandelbrot.gale.wasm` (Kitesurf Visit-0 Gale Wasm, `ks.abi = 1`)
//   - `assets/mandelbrot.gc.wasm` (Chrome/Safari/Firefox WasmGC, zero JS imports)
//   - `assets/mandelbrot.js` (universal JavaScript fallback)

export function mandelbrotEscape(cx: number, cy: number, maxIter: number): number {
  const limit: number = maxIter | 0;
  // Fast analytical rejection of main cardioid and period-2 bulb.
  const xm: number = cx - 0.25;
  const y2: number = cy * cy;
  const q: number = xm * xm + y2;
  if (q * (q + xm) <= 0.25 * y2) {
    return -1.0;
  }
  const xp: number = cx + 1.0;
  if (xp * xp + y2 <= 0.0625) {
    return -1.0;
  }
  let zr: number = 0.0;
  let zi: number = 0.0;
  let zr2: number = 0.0;
  let zi2: number = 0.0;
  let iter: number = 0;
  while (iter < limit && zr2 + zi2 <= 256.0) {
    zi = 2.0 * zr * zi + cy;
    zr = zr2 - zi2 + cx;
    zr2 = zr * zr;
    zi2 = zi * zi;
    iter = iter + 1;
  }
  if (iter >= limit) {
    return -1.0;
  }
  // Continuous band interpolation across bailout R=16..256 using only IEEE-754 sqrt.
  const m1: number = Math.sqrt(zr2 + zi2);
  const m2: number = Math.sqrt(m1);
  const m3: number = Math.sqrt(m2);
  const nu: number = 1.0 - (m3 - 2.0) * 0.5;
  return iter + nu;
}

export function mandelbrotGridChecksum(
  centerX: number,
  centerY: number,
  scale: number,
  width: number,
  height: number,
  maxIter: number,
): number {
  const w: number = width | 0;
  const h: number = height | 0;
  const halfW: number = w * 0.5;
  const halfH: number = h * 0.5;
  let hash: number = 216613626;
  for (let py: number = 0; py < h; py++) {
    const cy: number = centerY + (py - halfH) * scale;
    for (let px: number = 0; px < w; px++) {
      const cx: number = centerX + (px - halfW) * scale;
      const esc: number = mandelbrotEscape(cx, cy, maxIter);
      const q: number = Math.floor(esc * 256.0) | 0;
      hash = (Math.imul(hash, 31) + q) | 0;
    }
  }
  return hash;
}

export function runMandelbrotDemo(): string {
  const full: number = mandelbrotGridChecksum(-0.5, 0.0, 0.02, 120, 90, 128);
  const seahorse: number = mandelbrotGridChecksum(-0.743643887, 0.131825904, 0.00004, 80, 60, 256);
  return `${full}:${seahorse}`;
}

runMandelbrotDemo();

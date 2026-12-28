// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Web Worker running the Typed TS AOT WasmGC + SIMD128 artifact (`assets/mandelbrot.gc.wasm`).
// Calls `mandelbrotRenderFrameSimd` once per frame (4-pixel dual-issue `f64x2` SIMD into linear
// memory) and maps the resulting `Float64Array` through the 2048-entry Ultra Fractal LUT.

let wasmExports = null;
let wasmBytesLen = 0;
let initMs = 0;

const LUT_SIZE = 2048;

function buildGradientLut(stops) {
  const lut = new Uint8Array(LUT_SIZE * 3);
  for (let i = 0; i < LUT_SIZE; i++) {
    const t = i / LUT_SIZE;
    let s = 0;
    while (s + 1 < stops.length - 1 && t > stops[s + 1][0]) s++;
    const [t0, r0, g0, b0] = stops[s];
    const [t1, r1, g1, b1] = stops[s + 1];
    const u = t1 > t0 ? (t - t0) / (t1 - t0) : 0;
    const f = 0.5 - 0.5 * Math.cos(u * Math.PI);
    lut[i * 3] = Math.round(r0 + (r1 - r0) * f);
    lut[i * 3 + 1] = Math.round(g0 + (g1 - g0) * f);
    lut[i * 3 + 2] = Math.round(b0 + (b1 - b0) * f);
  }
  return lut;
}

const PALETTES = {
  // Classic Ultra Fractal blue -> icy white glow -> golden amber -> midnight navy.
  ultra: buildGradientLut([
    [0.0, 0, 18, 122],
    [0.18, 32, 107, 203],
    [0.44, 240, 252, 255],
    [0.65, 255, 170, 0],
    [0.86, 8, 16, 48],
    [1.0, 0, 18, 122],
  ]),
  inferno: buildGradientLut([
    [0.0, 10, 6, 26],
    [0.25, 120, 28, 109],
    [0.52, 237, 105, 37],
    [0.78, 252, 244, 164],
    [1.0, 10, 6, 26],
  ]),
  electric: buildGradientLut([
    [0.0, 4, 12, 36],
    [0.3, 0, 180, 255],
    [0.58, 240, 250, 255],
    [0.8, 168, 85, 247],
    [1.0, 4, 12, 36],
  ]),
  ocean: buildGradientLut([
    [0.0, 2, 16, 38],
    [0.32, 14, 116, 144],
    [0.62, 103, 232, 249],
    [0.82, 236, 254, 255],
    [1.0, 2, 16, 38],
  ]),
};

const readyPromise = (async () => {
  const t0 = performance.now();
  const resp = await fetch("./assets/mandelbrot.gc.wasm");
  const bytes = await resp.arrayBuffer();
  wasmBytesLen = bytes.byteLength;
  const mod = await WebAssembly.compile(bytes, { builtins: ["js-string"] });
  const inst = await WebAssembly.instantiate(mod);
  wasmExports = inst.exports;
  initMs = performance.now() - t0;
  self.postMessage({ type: "ready", engine: "wasmgc", initMs, wasmBytes: wasmBytesLen });
})();

self.onmessage = async (event) => {
  const msg = event.data;
  if (msg.type !== "render") return;
  await readyPromise;
  const { frameId, centerX, centerY, scale, width, height, maxIter, palette } = msg;
  const total = width * height;
  const pixels = new Uint8ClampedArray(total * 4);
  const lut = PALETTES[palette] ?? PALETTES.ultra;

  const t0 = performance.now();
  const checksum = wasmExports.mandelbrotRenderFrameSimd(
    centerX,
    centerY,
    scale,
    width,
    height,
    maxIter,
  );
  const escBuf = new Float64Array(wasmExports.memory.buffer, 0, total);
  let off = 0;
  for (let i = 0; i < total; i++) {
    const esc = escBuf[i];
    if (esc < 0) {
      pixels[off] = 0;
      pixels[off + 1] = 0;
      pixels[off + 2] = 0;
      pixels[off + 3] = 255;
    } else {
      const idx = ((Math.sqrt(esc) * 175 + 140) | 0) & (LUT_SIZE - 1);
      const c = idx * 3;
      pixels[off] = lut[c];
      pixels[off + 1] = lut[c + 1];
      pixels[off + 2] = lut[c + 2];
      pixels[off + 3] = 255;
    }
    off += 4;
  }
  const renderMs = performance.now() - t0;

  self.postMessage(
    {
      type: "frame",
      engine: "wasmgc",
      frameId,
      width,
      height,
      renderMs,
      initMs,
      wasmBytes: wasmBytesLen,
      checksum,
      buffer: pixels.buffer,
    },
    [pixels.buffer],
  );
};

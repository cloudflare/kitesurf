// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// KITESURF_DROP_V8=1: direct Rust WebGL 1/2 contexts, resizes and KSC0 canvas painting.
import { env } from "cloudflare:test";
import type { CDPSession } from "@cloudflare/puppeteer";

import { expect, test } from "./harness";
import { decodePng } from "./png";
import { setContent } from "./set-content";

const CANVAS_PAGE = `<!doctype html>
<html><head><title>drop-v8-webgl</title>
<style>html,body{margin:0;padding:0;background:#fff}canvas{display:block}</style>
</head><body><canvas id="c" width="64" height="64"></canvas></body></html>`;

const WEBGL_PAINT_PAGE = `<!doctype html>
<html><head><title>drop-v8-webgl-paint</title>
<style>html,body{margin:0;padding:0;background:#fff}canvas{display:block}</style>
</head><body><canvas id="c" width="64" height="64"></canvas><script>
var canvas = document.getElementById('c');
var gl = canvas.getContext('webgl', { antialias: false, preserveDrawingBuffer: true });
canvas.width = canvas.width;
canvas.height = canvas.height;
var vs = gl.createShader(gl.VERTEX_SHADER);
gl.shaderSource(vs, 'attribute vec2 aPos; void main() { gl_Position = vec4(aPos, 0.0, 1.0); }');
gl.compileShader(vs);
var fs = gl.createShader(gl.FRAGMENT_SHADER);
gl.shaderSource(fs, 'precision mediump float; void main() { gl_FragColor = vec4(1.0, 0.0, 0.0, 1.0); }');
gl.compileShader(fs);
var prog = gl.createProgram();
gl.attachShader(prog, vs);
gl.attachShader(prog, fs);
gl.linkProgram(prog);
gl.useProgram(prog);
var buf = gl.createBuffer();
gl.bindBuffer(gl.ARRAY_BUFFER, buf);
gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([-1, -1, 1, -1, 0, 1]), gl.STATIC_DRAW);
var loc = gl.getAttribLocation(prog, 'aPos');
gl.enableVertexAttribArray(loc);
gl.vertexAttribPointer(loc, 2, gl.FLOAT, false, 0, 0);
gl.viewport(0, 0, 64, 64);
gl.clearColor(0, 0, 0, 0);
gl.clear(gl.COLOR_BUFFER_BIT);
gl.drawArrays(gl.TRIANGLES, 0, 3);
</script></body></html>`;

const WEBGL1_SCRIPT = `
(function() {
  var canvas = document.getElementById('c');
  var gl = canvas.getContext('webgl', { antialias: false, preserveDrawingBuffer: true });
  if (!gl) return { hasContext: false };
  var sameAlias = canvas.getContext('experimental-webgl') === gl;
  var twoDAfterWebGL = canvas.getContext('2d') === null;
  var vs = gl.createShader(gl.VERTEX_SHADER);
  gl.shaderSource(vs, 'attribute vec2 aPos; void main() { gl_Position = vec4(aPos, 0.0, 1.0); }');
  gl.compileShader(vs);
  var fs = gl.createShader(gl.FRAGMENT_SHADER);
  gl.shaderSource(fs, 'precision mediump float; void main() { gl_FragColor = vec4(1.0, 0.0, 0.0, 1.0); }');
  gl.compileShader(fs);
  var prog = gl.createProgram();
  gl.attachShader(prog, vs);
  gl.attachShader(prog, fs);
  gl.linkProgram(prog);
  gl.useProgram(prog);
  var buf = gl.createBuffer();
  gl.bindBuffer(gl.ARRAY_BUFFER, buf);
  gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([-1, -1, 1, -1, 0, 1]), gl.STATIC_DRAW);
  var loc = gl.getAttribLocation(prog, 'aPos');
  gl.enableVertexAttribArray(loc);
  gl.vertexAttribPointer(loc, 2, gl.FLOAT, false, 0, 0);
  gl.viewport(0, 0, 64, 64);
  gl.clearColor(0, 0, 0, 0);
  gl.clear(gl.COLOR_BUFFER_BIT);
  gl.drawArrays(gl.TRIANGLES, 0, 3);
  var pixel = new Uint8Array(4);
  gl.readPixels(32, 19, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, pixel);
  canvas.width = canvas.width;
  var preserved = new Uint8Array(4);
  gl.readPixels(32, 19, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, preserved);
  canvas.width = 48;
  var cleared = new Uint8Array(4);
  gl.readPixels(24, 24, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, cleared);
  var ext = gl.getExtension('OES_vertex_array_object');
  return {
    hasContext: true,
    sameAlias: sameAlias,
    twoDAfterWebGL: twoDAfterWebGL,
    vertexShaderType: gl.getShaderParameter(vs, gl.SHADER_TYPE),
    fragmentShaderType: gl.getShaderParameter(fs, gl.SHADER_TYPE),
    expectedVertexType: gl.VERTEX_SHADER,
    expectedFragmentType: gl.FRAGMENT_SHADER,
    attachedShaders: gl.getProgramParameter(prog, gl.ATTACHED_SHADERS),
    linkOk: gl.getProgramParameter(prog, gl.LINK_STATUS) === true,
    createVertexArrayType: typeof gl.createVertexArray,
    hasOesVao: !!ext,
    hasOesCreate: !!(ext && typeof ext.createVertexArrayOES === 'function'),
    pixel: [pixel[0], pixel[1], pixel[2], pixel[3]],
    preserved: [preserved[0], preserved[1], preserved[2], preserved[3]],
    resizedWidth: canvas.width,
    cleared: [cleared[0], cleared[1], cleared[2], cleared[3]]
  };
})()
`;

const WEBGL2_SCRIPT = `
(function() {
  var canvas = document.getElementById('c');
  var gl = canvas.getContext('webgl2', { antialias: false, preserveDrawingBuffer: true });
  if (!gl) return { hasContext: false };
  var extFloat = gl.getExtension('EXT_color_buffer_float');
  var vs = gl.createShader(gl.VERTEX_SHADER);
  gl.shaderSource(vs, '#version 300 es\\nin vec2 aPos;\\nlayout(std140) uniform ScaleBlock { vec2 uScale; };\\nvoid main() { gl_Position = vec4(aPos * uScale, 0.0, 1.0); }');
  gl.compileShader(vs);
  var vsOk = gl.getShaderParameter(vs, gl.COMPILE_STATUS) === true;
  var fs = gl.createShader(gl.FRAGMENT_SHADER);
  gl.shaderSource(fs, '#version 300 es\\nprecision highp float;\\nout vec4 outColor;\\nvoid main() { outColor = vec4(1.5, 0.25, 0.75, 1.0); }');
  gl.compileShader(fs);
  var fsOk = gl.getShaderParameter(fs, gl.COMPILE_STATUS) === true;
  var prog = gl.createProgram();
  gl.attachShader(prog, vs);
  gl.attachShader(prog, fs);
  gl.linkProgram(prog);
  var linkOk = gl.getProgramParameter(prog, gl.LINK_STATUS) === true;
  gl.useProgram(prog);
  var vao = gl.createVertexArray();
  gl.bindVertexArray(vao);
  var vbo = gl.createBuffer();
  gl.bindBuffer(gl.ARRAY_BUFFER, vbo);
  gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([-1, -1, 1, -1, 0, 1]), gl.STATIC_DRAW);
  var loc = gl.getAttribLocation(prog, 'aPos');
  gl.enableVertexAttribArray(loc);
  gl.vertexAttribPointer(loc, 2, gl.FLOAT, false, 0, 0);
  var ubo = gl.createBuffer();
  gl.bindBuffer(gl.UNIFORM_BUFFER, ubo);
  gl.bufferData(gl.UNIFORM_BUFFER, new Float32Array([1, 1, 0, 0]), gl.STATIC_DRAW);
  var blockIndex = gl.getUniformBlockIndex(prog, 'ScaleBlock');
  gl.uniformBlockBinding(prog, blockIndex, 0);
  gl.bindBufferRange(gl.UNIFORM_BUFFER, 0, ubo, 0, 16);
  var tex = gl.createTexture();
  gl.bindTexture(gl.TEXTURE_2D, tex);
  gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA16F, 64, 64, 0, gl.RGBA, gl.HALF_FLOAT, null);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.NEAREST);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.NEAREST);
  var fbo = gl.createFramebuffer();
  gl.bindFramebuffer(gl.FRAMEBUFFER, fbo);
  gl.framebufferTexture2D(gl.FRAMEBUFFER, gl.COLOR_ATTACHMENT0, gl.TEXTURE_2D, tex, 0);
  var fboStatus = gl.checkFramebufferStatus(gl.FRAMEBUFFER);
  gl.viewport(0, 0, 64, 64);
  gl.drawArrays(gl.TRIANGLES, 0, 3);
  var floatPixels = new Float32Array(4);
  gl.readPixels(32, 19, 1, 1, gl.RGBA, gl.FLOAT, floatPixels);
  gl.bindFramebuffer(gl.FRAMEBUFFER, null);
  var depthTex = gl.createTexture();
  gl.bindTexture(gl.TEXTURE_2D, depthTex);
  gl.texImage2D(gl.TEXTURE_2D, 0, gl.DEPTH_COMPONENT24, 16, 16, 0, gl.DEPTH_COMPONENT, gl.UNSIGNED_INT, null);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.NEAREST);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.NEAREST);
  var shadowFbo = gl.createFramebuffer();
  gl.bindFramebuffer(gl.FRAMEBUFFER, shadowFbo);
  gl.framebufferTexture2D(gl.FRAMEBUFFER, gl.DEPTH_ATTACHMENT, gl.TEXTURE_2D, depthTex, 0);
  gl.drawBuffers([gl.NONE]);
  gl.readBuffer(gl.NONE);
  var shadowStatus = gl.checkFramebufferStatus(gl.FRAMEBUFFER);
  gl.bindFramebuffer(gl.FRAMEBUFFER, null);
  gl.bindVertexArray(vao);
  gl.viewport(0, 0, 64, 64);
  gl.clearColor(0, 0, 0, 0);
  gl.clear(gl.COLOR_BUFFER_BIT);
  gl.drawArrays(gl.TRIANGLES, 0, 3);
  var pixel = new Uint8Array(4);
  gl.readPixels(32, 19, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, pixel);
  return {
    hasContext: true,
    vsOk: vsOk,
    fsOk: fsOk,
    linkOk: linkOk,
    extFloat: extFloat !== null,
    blockIndex: blockIndex,
    fboComplete: fboStatus === gl.FRAMEBUFFER_COMPLETE,
    shadowComplete: shadowStatus === gl.FRAMEBUFFER_COMPLETE,
    floatPixels: [floatPixels[0], floatPixels[1], floatPixels[2], floatPixels[3]],
    pixel: [pixel[0], pixel[1], pixel[2], pixel[3]],
    createVertexArrayType: typeof gl.createVertexArray,
    bindVertexArrayType: typeof gl.bindVertexArray
  };
})()
`;

async function evaluate(cdp: CDPSession, expression: string): Promise<unknown> {
  const reply = await cdp.send("Runtime.evaluate", {
    expression,
    returnByValue: true,
  });
  expect(reply.exceptionDetails).toBeFalsy();
  return reply.result.value;
}

async function capturePng(cdp: CDPSession, params: Record<string, unknown> = {}) {
  const shot = await cdp.send("Page.captureScreenshot", { format: "png", ...params });
  expect(typeof shot.data).toBe("string");
  const bytes = Uint8Array.from(atob(shot.data), (c) => c.charCodeAt(0));
  return decodePng(bytes);
}

test("KITESURF_DROP_V8 runs WebGL 1 triangle, spec queries and canvas resize", async ({
  browserFactory,
}) => {
  const browser = await browserFactory({ engine: env.ENGINE_DROP_V8 });
  const page = await browser.newPage();
  const cdp = await page.createCDPSession();
  try {
    await setContent(page, CANVAS_PAGE);
    const r = (await evaluate(cdp, WEBGL1_SCRIPT)) as {
      hasContext: boolean;
      sameAlias: boolean;
      twoDAfterWebGL: boolean;
      vertexShaderType: number;
      fragmentShaderType: number;
      expectedVertexType: number;
      expectedFragmentType: number;
      attachedShaders: number;
      linkOk: boolean;
      createVertexArrayType: string;
      hasOesVao: boolean;
      hasOesCreate: boolean;
      pixel: number[];
      preserved: number[];
      resizedWidth: number;
      cleared: number[];
    };
    expect(r.hasContext).toBe(true);
    expect(r.sameAlias).toBe(true);
    expect(r.twoDAfterWebGL).toBe(true);
    expect(r.vertexShaderType).toBe(r.expectedVertexType);
    expect(r.fragmentShaderType).toBe(r.expectedFragmentType);
    expect(r.attachedShaders).toBe(2);
    expect(r.linkOk).toBe(true);
    expect(r.createVertexArrayType).toBe("undefined");
    expect(r.hasOesVao).toBe(true);
    expect(r.hasOesCreate).toBe(true);
    expect(r.pixel).toEqual([255, 0, 0, 255]);
    expect(r.preserved).toEqual([255, 0, 0, 255]);
    expect(r.resizedWidth).toBe(48);
    expect(r.cleared).toEqual([0, 0, 0, 0]);
  } finally {
    await cdp.detach().catch(() => {});
    await page.close();
  }
}, 120_000);

test("KITESURF_DROP_V8 runs WebGL 2 VAO, UBO range, RGBA16F and shadow targets", async ({
  browserFactory,
}) => {
  const browser = await browserFactory({ engine: env.ENGINE_DROP_V8 });
  const page = await browser.newPage();
  const cdp = await page.createCDPSession();
  try {
    await setContent(page, CANVAS_PAGE);
    const r = (await evaluate(cdp, WEBGL2_SCRIPT)) as {
      hasContext: boolean;
      vsOk: boolean;
      fsOk: boolean;
      linkOk: boolean;
      extFloat: boolean;
      blockIndex: number;
      fboComplete: boolean;
      shadowComplete: boolean;
      floatPixels: number[];
      pixel: number[];
      createVertexArrayType: string;
      bindVertexArrayType: string;
    };
    expect(r.hasContext).toBe(true);
    expect(r.vsOk).toBe(true);
    expect(r.fsOk).toBe(true);
    expect(r.linkOk).toBe(true);
    expect(r.extFloat).toBe(true);
    expect(r.blockIndex).toBeGreaterThanOrEqual(0);
    expect(r.blockIndex).not.toBe(4294967295);
    expect(r.fboComplete).toBe(true);
    expect(r.shadowComplete).toBe(true);
    expect(r.floatPixels[0]).toBeCloseTo(1.5, 1);
    expect(r.floatPixels[1]).toBeCloseTo(0.25, 2);
    expect(r.floatPixels[2]).toBeCloseTo(0.75, 2);
    expect(r.floatPixels[3]).toBeCloseTo(1, 2);
    expect(r.pixel[0]).toBeGreaterThan(240);
    expect(r.pixel[1]).toBeGreaterThan(40);
    expect(r.pixel[1]).toBeLessThan(90);
    expect(r.pixel[2]).toBeGreaterThan(170);
    expect(r.pixel[2]).toBeLessThan(215);
    expect(r.pixel[3]).toBe(255);
    expect(r.createVertexArrayType).toBe("function");
    expect(r.bindVertexArrayType).toBe("function");
  } finally {
    await cdp.detach().catch(() => {});
    await page.close();
  }
}, 120_000);

test("KITESURF_DROP_V8 paints WebGL canvas pixels into PNG screenshots", async ({
  browserFactory,
}) => {
  const browser = await browserFactory({ engine: env.ENGINE_DROP_V8 });
  const page = await browser.newPage();
  const cdp = await page.createCDPSession();
  try {
    await page.setViewport({ width: 160, height: 120 });
    await setContent(page, WEBGL_PAINT_PAGE);
    const png = await capturePng(cdp);
    expect(png.width).toBe(160);
    expect(png.height).toBe(120);
    const red = (40 * png.width + 32) * 4;
    expect(png.data[red]).toBeGreaterThan(180);
    expect(png.data[red + 1]).toBeLessThan(60);
    expect(png.data[red + 2]).toBeLessThan(60);
    expect(png.data[red + 3]).toBe(255);
    const corner = (4 * png.width + 4) * 4;
    expect(png.data[corner]).toBeGreaterThan(200);
    expect(png.data[corner + 1]).toBeGreaterThan(200);
    expect(png.data[corner + 2]).toBeGreaterThan(200);
  } finally {
    await cdp.detach().catch(() => {});
    await page.close();
  }
}, 120_000);

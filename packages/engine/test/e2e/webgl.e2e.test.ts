// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import type { Page } from "@cloudflare/puppeteer";

import { expect, test } from "./harness";
import { decodePng } from "./png";
import { setContent } from "./set-content";

const CANVAS_HTML = `<!doctype html><body><canvas id="gl" width="64" height="64"></canvas></body>`;

test("WebGL 1 renders a red triangle, answers spec queries, and resets on resize", async ({
  page,
}) => {
  await setContent(page, CANVAS_HTML);
  const out = await page.evaluate(() => {
    const canvas = document.getElementById("gl");
    if (!(canvas instanceof HTMLCanvasElement)) throw new Error("canvas is missing");
    const gl = canvas.getContext("webgl");
    if (!gl) throw new Error("WebGL 1 context is unavailable");

    const compile = (type: number, source: string): WebGLShader => {
      const shader = gl.createShader(type);
      if (!shader) throw new Error("createShader failed");
      gl.shaderSource(shader, source);
      gl.compileShader(shader);
      if (!gl.getShaderParameter(shader, gl.COMPILE_STATUS)) {
        throw new Error(`shader compile failed: ${gl.getShaderInfoLog(shader)}`);
      }
      return shader;
    };

    const vs = compile(
      gl.VERTEX_SHADER,
      `attribute vec2 a_pos;
void main() { gl_Position = vec4(a_pos, 0.0, 1.0); }`,
    );
    const fs = compile(
      gl.FRAGMENT_SHADER,
      `precision mediump float;
void main() { gl_FragColor = vec4(1.0, 0.0, 0.0, 1.0); }`,
    );
    const shaderType = Number(gl.getShaderParameter(vs, gl.SHADER_TYPE));
    const program = gl.createProgram();
    if (!program) throw new Error("createProgram failed");
    gl.attachShader(program, vs);
    gl.attachShader(program, fs);
    const attachedShaders = Number(gl.getProgramParameter(program, gl.ATTACHED_SHADERS));
    gl.linkProgram(program);
    if (!gl.getProgramParameter(program, gl.LINK_STATUS)) {
      throw new Error(`program link failed: ${gl.getProgramInfoLog(program)}`);
    }

    const buffer = gl.createBuffer();
    if (!buffer) throw new Error("createBuffer failed");
    gl.bindBuffer(gl.ARRAY_BUFFER, buffer);
    gl.bufferData(
      gl.ARRAY_BUFFER,
      new Float32Array([-0.8, -0.8, 0.8, -0.8, 0.0, 0.8]),
      gl.STATIC_DRAW,
    );
    const position = gl.getAttribLocation(program, "a_pos");
    if (position < 0) throw new Error("missing a_pos attribute");
    gl.enableVertexAttribArray(position);
    gl.vertexAttribPointer(position, 2, gl.FLOAT, false, 0, 0);
    gl.useProgram(program);
    gl.drawArrays(gl.TRIANGLES, 0, 3);

    const pixel = new Uint8Array(4);
    gl.readPixels(32, 32, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, pixel);
    const error = gl.getError();

    canvas.width = canvas.width;
    const sameSizePixel = new Uint8Array(4);
    gl.readPixels(32, 32, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, sameSizePixel);

    canvas.width = 48;
    const resetPixel = new Uint8Array(4);
    gl.readPixels(24, 32, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, resetPixel);
    const resetError = gl.getError();

    return {
      vertexShader: gl.VERTEX_SHADER,
      shaderType,
      attachedShaders,
      omitsCreateVertexArray: typeof Reflect.get(gl, "createVertexArray") === "undefined",
      pixel: Array.from(pixel),
      error,
      sameSizePixel: Array.from(sameSizePixel),
      resetPixel: Array.from(resetPixel),
      resetError,
    };
  });

  expect(out.shaderType).toBe(out.vertexShader);
  expect(out.attachedShaders).toBe(2);
  expect(out.omitsCreateVertexArray).toBe(true);
  expect(out.pixel).toEqual([255, 0, 0, 255]);
  expect(out.error).toBe(0);
  expect(out.sameSizePixel).toEqual([255, 0, 0, 255]);
  expect(out.resetPixel).toEqual([0, 0, 0, 0]);
  expect(out.resetError).toBe(0);
}, 120_000);

test("WebGL 2 samples RGBA16F, compares a shadow map, and slices a UBO range", async ({ page }) => {
  await setContent(page, CANVAS_HTML);
  const out = await page.evaluate(() => {
    const canvas = document.getElementById("gl");
    if (!(canvas instanceof HTMLCanvasElement)) throw new Error("canvas is missing");
    const gl = canvas.getContext("webgl2");
    if (!gl) throw new Error("WebGL 2 context is unavailable");

    const compile = (type: number, source: string): WebGLShader => {
      const shader = gl.createShader(type);
      if (!shader) throw new Error("createShader failed");
      gl.shaderSource(shader, source);
      gl.compileShader(shader);
      if (!gl.getShaderParameter(shader, gl.COMPILE_STATUS)) {
        throw new Error(`shader compile failed: ${gl.getShaderInfoLog(shader)}`);
      }
      return shader;
    };

    const vs = compile(
      gl.VERTEX_SHADER,
      `#version 300 es
precision highp float;
layout(location = 0) in vec2 a_pos;
out vec2 v_uv;
void main() {
  v_uv = a_pos * 0.5 + 0.5;
  gl_Position = vec4(a_pos, 0.0, 1.0);
}`,
    );
    const fs = compile(
      gl.FRAGMENT_SHADER,
      `#version 300 es
precision highp float;
uniform sampler2D u_half;
uniform highp sampler2DShadow u_shadow;
uniform Scene { vec4 u_gain; };
in vec2 v_uv;
out vec4 fragColor;
void main() {
  vec4 base = texture(u_half, v_uv);
  vec4 gain = u_gain;
  float ref = v_uv.x < 0.5 ? 0.25 : 0.75;
  float lit = texture(u_shadow, vec3(v_uv, ref));
  fragColor = vec4(base.rgb * gain.rgb * lit, 1.0);
}`,
    );
    const program = gl.createProgram();
    if (!program) throw new Error("createProgram failed");
    gl.attachShader(program, vs);
    gl.attachShader(program, fs);
    gl.linkProgram(program);
    if (!gl.getProgramParameter(program, gl.LINK_STATUS)) {
      throw new Error(`program link failed: ${gl.getProgramInfoLog(program)}`);
    }
    gl.useProgram(program);

    // Half-float RGBA16F texels: [0.5, 0.25, 0.75, 1.0] repeated over a 2x2 level.
    const halfTex = gl.createTexture();
    if (!halfTex) throw new Error("createTexture failed");
    gl.activeTexture(gl.TEXTURE0);
    gl.bindTexture(gl.TEXTURE_2D, halfTex);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.NEAREST);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.NEAREST);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
    const halfBits = new Uint16Array(16);
    for (let i = 0; i < 4; i++) {
      halfBits[i * 4] = 0x3800;
      halfBits[i * 4 + 1] = 0x3400;
      halfBits[i * 4 + 2] = 0x3a00;
      halfBits[i * 4 + 3] = 0x3c00;
    }
    gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA16F, 2, 2, 0, gl.RGBA, gl.HALF_FLOAT, halfBits);

    // Depth 0.5 everywhere; LEQUAL lights ref <= 0.5 and shadows ref > 0.5.
    const shadowTex = gl.createTexture();
    if (!shadowTex) throw new Error("createTexture failed");
    gl.activeTexture(gl.TEXTURE1);
    gl.bindTexture(gl.TEXTURE_2D, shadowTex);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.NEAREST);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.NEAREST);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_COMPARE_MODE, gl.COMPARE_REF_TO_TEXTURE);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_COMPARE_FUNC, gl.LEQUAL);
    gl.texImage2D(
      gl.TEXTURE_2D,
      0,
      gl.DEPTH_COMPONENT24,
      2,
      2,
      0,
      gl.DEPTH_COMPONENT,
      gl.UNSIGNED_INT,
      new Uint32Array([0x80000000, 0x80000000, 0x80000000, 0x80000000]),
    );

    const halfLoc = gl.getUniformLocation(program, "u_half");
    const shadowLoc = gl.getUniformLocation(program, "u_shadow");
    if (!halfLoc || !shadowLoc) throw new Error("missing sampler uniform");
    gl.uniform1i(halfLoc, 0);
    gl.uniform1i(shadowLoc, 1);

    // A zeroed prefix followed by gain 1.0 at the required UBO alignment; the block reads the slice.
    const uboAlign = Number(gl.getParameter(gl.UNIFORM_BUFFER_OFFSET_ALIGNMENT));
    const uboData = new Float32Array((uboAlign + 16) / 4);
    uboData.set([1, 1, 1, 1], uboAlign / 4);
    const ubo = gl.createBuffer();
    if (!ubo) throw new Error("createBuffer failed");
    gl.bindBuffer(gl.UNIFORM_BUFFER, ubo);
    gl.bufferData(gl.UNIFORM_BUFFER, uboData, gl.STATIC_DRAW);
    const blockIndex = gl.getUniformBlockIndex(program, "Scene");
    if (blockIndex < 0) throw new Error("missing Scene uniform block");
    gl.uniformBlockBinding(program, blockIndex, 0);
    gl.bindBufferRange(gl.UNIFORM_BUFFER, 0, ubo, uboAlign, 16);

    const buffer = gl.createBuffer();
    if (!buffer) throw new Error("createBuffer failed");
    gl.bindBuffer(gl.ARRAY_BUFFER, buffer);
    gl.bufferData(
      gl.ARRAY_BUFFER,
      new Float32Array([-1, -1, 1, -1, -1, 1, -1, 1, 1, -1, 1, 1]),
      gl.STATIC_DRAW,
    );
    const position = gl.getAttribLocation(program, "a_pos");
    if (position < 0) throw new Error("missing a_pos attribute");
    gl.enableVertexAttribArray(position);
    gl.vertexAttribPointer(position, 2, gl.FLOAT, false, 0, 0);
    gl.clearColor(0, 0, 0, 0);
    gl.clear(gl.COLOR_BUFFER_BIT);
    gl.drawArrays(gl.TRIANGLES, 0, 6);

    const lit = new Uint8Array(4);
    gl.readPixels(16, 32, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, lit);
    const shadowed = new Uint8Array(4);
    gl.readPixels(48, 32, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, shadowed);
    return {
      blockIndex,
      litPixel: Array.from(lit),
      shadowedPixel: Array.from(shadowed),
      error: gl.getError(),
    };
  });

  expect(out.blockIndex).toBe(0);
  expect(out.litPixel).toEqual([128, 64, 191, 255]);
  expect(out.shadowedPixel).toEqual([0, 0, 0, 255]);
  expect(out.error).toBe(0);
}, 120_000);

test("a detached 2D canvas uploads as a WebGL texture", async ({ page }) => {
  await setContent(page, CANVAS_HTML);
  const out = await page.evaluate(() => {
    const canvas = document.getElementById("gl");
    if (!(canvas instanceof HTMLCanvasElement)) throw new Error("canvas is missing");
    const gl = canvas.getContext("webgl");
    if (!gl) throw new Error("WebGL 1 context is unavailable");

    const source = document.createElement("canvas");
    source.width = 16;
    source.height = 16;
    const sourceContext = source.getContext("2d");
    if (!sourceContext) throw new Error("source 2D context is unavailable");
    sourceContext.fillStyle = "#00ff00";
    sourceContext.fillRect(0, 0, 16, 16);

    const compile = (type: number, sourceText: string): WebGLShader => {
      const shader = gl.createShader(type);
      if (!shader) throw new Error("createShader failed");
      gl.shaderSource(shader, sourceText);
      gl.compileShader(shader);
      if (!gl.getShaderParameter(shader, gl.COMPILE_STATUS)) {
        throw new Error(`shader compile failed: ${gl.getShaderInfoLog(shader)}`);
      }
      return shader;
    };

    const vs = compile(
      gl.VERTEX_SHADER,
      `attribute vec2 a_pos;
attribute vec2 a_uv;
varying vec2 v_uv;
void main() { v_uv = a_uv; gl_Position = vec4(a_pos, 0.0, 1.0); }`,
    );
    const fs = compile(
      gl.FRAGMENT_SHADER,
      `precision mediump float;
uniform sampler2D u_tex;
varying vec2 v_uv;
void main() { gl_FragColor = texture2D(u_tex, v_uv); }`,
    );
    const program = gl.createProgram();
    if (!program) throw new Error("createProgram failed");
    gl.attachShader(program, vs);
    gl.attachShader(program, fs);
    gl.linkProgram(program);
    if (!gl.getProgramParameter(program, gl.LINK_STATUS)) {
      throw new Error(`program link failed: ${gl.getProgramInfoLog(program)}`);
    }

    const texture = gl.createTexture();
    if (!texture) throw new Error("createTexture failed");
    gl.bindTexture(gl.TEXTURE_2D, texture);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.NEAREST);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.NEAREST);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
    gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, gl.RGBA, gl.UNSIGNED_BYTE, source);

    const buffer = gl.createBuffer();
    if (!buffer) throw new Error("createBuffer failed");
    gl.bindBuffer(gl.ARRAY_BUFFER, buffer);
    gl.bufferData(
      gl.ARRAY_BUFFER,
      new Float32Array([
        -1, -1, 0, 0, 1, -1, 1, 0, -1, 1, 0, 1, -1, 1, 0, 1, 1, -1, 1, 0, 1, 1, 1, 1,
      ]),
      gl.STATIC_DRAW,
    );
    const position = gl.getAttribLocation(program, "a_pos");
    const uv = gl.getAttribLocation(program, "a_uv");
    if (position < 0 || uv < 0) throw new Error("missing quad attribute");
    gl.enableVertexAttribArray(position);
    gl.vertexAttribPointer(position, 2, gl.FLOAT, false, 16, 0);
    gl.enableVertexAttribArray(uv);
    gl.vertexAttribPointer(uv, 2, gl.FLOAT, false, 16, 8);
    const texLoc = gl.getUniformLocation(program, "u_tex");
    if (!texLoc) throw new Error("missing u_tex uniform");
    gl.useProgram(program);
    gl.uniform1i(texLoc, 0);
    gl.drawArrays(gl.TRIANGLES, 0, 6);

    const pixel = new Uint8Array(4);
    gl.readPixels(32, 32, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, pixel);
    return { pixel: Array.from(pixel), error: gl.getError() };
  });

  expect(out.pixel).toEqual([0, 255, 0, 255]);
  expect(out.error).toBe(0);
}, 120_000);

test("Page.captureScreenshot captures a WebGL canvas as a PNG", async ({ page, cdpSession }) => {
  await page.setViewport({ width: 64, height: 64 });
  await setContent(
    page,
    `<!doctype html><style>html,body{margin:0}canvas{display:block}</style>
     <canvas id="gl" width="64" height="64"></canvas>`,
  );
  await page.evaluate(() => {
    const canvas = document.getElementById("gl");
    if (!(canvas instanceof HTMLCanvasElement)) throw new Error("canvas is missing");
    const gl = canvas.getContext("webgl");
    if (!gl) throw new Error("WebGL 1 context is unavailable");

    const compile = (type: number, source: string): WebGLShader => {
      const shader = gl.createShader(type);
      if (!shader) throw new Error("createShader failed");
      gl.shaderSource(shader, source);
      gl.compileShader(shader);
      if (!gl.getShaderParameter(shader, gl.COMPILE_STATUS)) {
        throw new Error(`shader compile failed: ${gl.getShaderInfoLog(shader)}`);
      }
      return shader;
    };

    const vs = compile(
      gl.VERTEX_SHADER,
      `attribute vec2 a_pos;
void main() { gl_Position = vec4(a_pos, 0.0, 1.0); }`,
    );
    const fs = compile(
      gl.FRAGMENT_SHADER,
      `precision mediump float;
void main() { gl_FragColor = vec4(1.0, 0.0, 0.0, 1.0); }`,
    );
    const program = gl.createProgram();
    if (!program) throw new Error("createProgram failed");
    gl.attachShader(program, vs);
    gl.attachShader(program, fs);
    gl.linkProgram(program);
    if (!gl.getProgramParameter(program, gl.LINK_STATUS)) {
      throw new Error(`program link failed: ${gl.getProgramInfoLog(program)}`);
    }

    const buffer = gl.createBuffer();
    if (!buffer) throw new Error("createBuffer failed");
    gl.bindBuffer(gl.ARRAY_BUFFER, buffer);
    gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([-1, -1, 3, -1, -1, 3]), gl.STATIC_DRAW);
    const position = gl.getAttribLocation(program, "a_pos");
    if (position < 0) throw new Error("missing a_pos attribute");
    gl.enableVertexAttribArray(position);
    gl.vertexAttribPointer(position, 2, gl.FLOAT, false, 0, 0);
    gl.useProgram(program);
    gl.drawArrays(gl.TRIANGLES, 0, 3);
  });

  const screenshot = await cdpSession.send("Page.captureScreenshot", { format: "png" });
  const bytes = Buffer.from(screenshot.data, "base64");
  expect(bytes.length).toBeGreaterThan(8);
  expect([...bytes.subarray(0, 8)]).toEqual([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);
  const png = await decodePng(new Uint8Array(bytes));
  expect([png.width, png.height]).toEqual([64, 64]);
  const center = (32 * png.width + 32) * 4;
  expect([...png.data.slice(center, center + 4)]).toEqual([255, 0, 0, 255]);
}, 120_000);

test("Boa WebGL fastpath accepts bridged V8 typed arrays and falls back on proxied views", async ({
  page,
}) => {
  await setContent(
    page,
    `<!doctype html><body><canvas id="gl" width="32" height="32"></canvas><script>
      globalThis.__v8Verts = new Float32Array([99, 99, -1, -1, 3, -1, -1, 3, 99]);
      globalThis.__v8Mat = new Float32Array([
        1, 0, 0, 0,
        0, 1, 0, 0,
        0, 0, 1, 0,
        0, 0, 0, 1,
      ]);
      globalThis.__v8Color = new Float32Array([0, 0.25, 0.5, 0.75, 1.0, 0]);
      globalThis.__v8Mode = new Int32Array([99, 1]);
      globalThis.__v8Mask = new Uint32Array([99, 1]);
      globalThis.__proxyReads = 0;
      const proxyTarget = new Float32Array([0.0, 1.0, 0.0, 1.0]);
      globalThis.__v8ProxyColor = new Proxy(proxyTarget, {
        get(target, prop, receiver) {
          globalThis.__proxyReads += 1;
          const v = Reflect.get(target, prop, target);
          return typeof v === "function" ? v.bind(target) : v;
        },
      });
    </script></body>`,
  );

  const out = await page.evaluate(() => {
    const g = globalThis as typeof globalThis & {
      __v8Verts: Float32Array;
      __v8Mat: Float32Array;
      __v8Color: Float32Array;
      __v8Mode: Int32Array;
      __v8Mask: Uint32Array;
      __v8ProxyColor: Float32Array;
      __proxyReads: number;
    };
    const canvas = document.getElementById("gl");
    if (!(canvas instanceof HTMLCanvasElement)) throw new Error("canvas is missing");
    const gl = canvas.getContext("webgl2");
    if (!gl) throw new Error("WebGL 2 context is unavailable");

    const compile = (type: number, source: string): WebGLShader => {
      const shader = gl.createShader(type);
      if (!shader) throw new Error("createShader failed");
      gl.shaderSource(shader, source);
      gl.compileShader(shader);
      if (!gl.getShaderParameter(shader, gl.COMPILE_STATUS)) {
        throw new Error(`shader compile failed: ${gl.getShaderInfoLog(shader)}`);
      }
      return shader;
    };

    const vs = compile(
      gl.VERTEX_SHADER,
      `#version 300 es
in vec2 a_pos;
uniform mat4 u_mat;
void main() { gl_Position = u_mat * vec4(a_pos, 0.0, 1.0); }`,
    );
    const fs = compile(
      gl.FRAGMENT_SHADER,
      `#version 300 es
precision mediump float;
uniform vec4 u_color;
uniform int u_mode;
uniform uint u_mask;
out vec4 fragColor;
void main() {
  fragColor = (u_mode == 1 && u_mask == 1u) ? u_color : vec4(1.0, 0.0, 0.0, 1.0);
}`,
    );
    const program = gl.createProgram();
    if (!program) throw new Error("createProgram failed");
    gl.attachShader(program, vs);
    gl.attachShader(program, fs);
    gl.linkProgram(program);
    if (!gl.getProgramParameter(program, gl.LINK_STATUS)) {
      throw new Error(`program link failed: ${gl.getProgramInfoLog(program)}`);
    }

    const buffer = gl.createBuffer();
    if (!buffer) throw new Error("createBuffer failed");
    gl.bindBuffer(gl.ARRAY_BUFFER, buffer);
    gl.bufferData(gl.ARRAY_BUFFER, 24, gl.DYNAMIC_DRAW);
    gl.bufferSubData(gl.ARRAY_BUFFER, 0, g.__v8Verts, 2, 6);

    const pos = gl.getAttribLocation(program, "a_pos");
    gl.enableVertexAttribArray(pos);
    gl.vertexAttribPointer(pos, 2, gl.FLOAT, false, 0, 0);
    gl.useProgram(program);
    gl.uniformMatrix4fv(gl.getUniformLocation(program, "u_mat"), false, g.__v8Mat);
    gl.uniform4fv(gl.getUniformLocation(program, "u_color"), g.__v8Color, 1, 4);
    gl.uniform1iv(gl.getUniformLocation(program, "u_mode"), g.__v8Mode, 1, 1);
    gl.uniform1uiv(gl.getUniformLocation(program, "u_mask"), g.__v8Mask, 1, 1);
    gl.drawArrays(gl.TRIANGLES, 0, 3);

    const p1 = new Uint8Array(4);
    gl.readPixels(16, 16, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, p1);

    gl.uniform4fv(gl.getUniformLocation(program, "u_color"), g.__v8ProxyColor);
    gl.drawArrays(gl.TRIANGLES, 0, 3);
    const p2 = new Uint8Array(4);
    gl.readPixels(16, 16, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, p2);

    return {
      p1: Array.from(p1),
      p2: Array.from(p2),
      proxyReads: g.__proxyReads,
      error: gl.getError(),
    };
  });

  expect(out.error).toBe(0);
  expect(out.p1).toEqual([64, 128, 191, 255]);
  expect(out.p2).toEqual([0, 255, 0, 255]);
  expect(out.proxyReads).toBeGreaterThan(0);
}, 120_000);

type UploadPath = "image" | "bitmap" | "canvas";

// Reads the texel an <img> uploads, directly or through a copy, or null when it is refused.
async function uploadedTexel(page: Page, src: string, path: UploadPath): Promise<number[] | null> {
  const readTexel = async (url: string, path: UploadPath): Promise<number[] | null> => {
    const image = document.createElement("img");
    document.body.append(image);
    await new Promise((resolve, reject) => {
      image.onload = resolve;
      image.onerror = () => reject(new Error("the image did not load"));
      image.src = url;
    });
    const gl = document.createElement("canvas").getContext("webgl");
    if (!gl) throw new Error("WebGL 1 context is unavailable");
    gl.bindTexture(gl.TEXTURE_2D, gl.createTexture());
    try {
      let source: TexImageSource = image;
      if (path === "bitmap") source = await createImageBitmap(image);
      if (path === "canvas") {
        source = document.createElement("canvas");
        source.getContext("2d")?.drawImage(image, 0, 0);
      }
      gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, gl.RGBA, gl.UNSIGNED_BYTE, source);
    } catch {
      return null;
    }
    gl.bindFramebuffer(gl.FRAMEBUFFER, gl.createFramebuffer());
    gl.framebufferTexture2D(
      gl.FRAMEBUFFER,
      gl.COLOR_ATTACHMENT0,
      gl.TEXTURE_2D,
      gl.getParameter(gl.TEXTURE_BINDING_2D),
      0,
    );
    if (gl.checkFramebufferStatus(gl.FRAMEBUFFER) !== gl.FRAMEBUFFER_COMPLETE) return null;
    const texel = new Uint8Array(4);
    gl.readPixels(10, 10, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, texel);
    return Array.from(texel);
  };
  return await page.evaluate(readTexel, src, path);
}

test.for(["image", "bitmap", "canvas"] as const)(
  "a redirect to another origin's SVG stays unreadable through %s",
  async (path, { page }) => {
    await page.goto("https://ks.invalid/__fixtures/image-paint.html", { waitUntil: "load" });
    const svg = "/__fixtures/svg-document.svg?case=sized";
    const redirect = (origin: string): string =>
      `/__fixtures/loud-redirect?to=${encodeURIComponent(origin + svg)}`;

    const sameOrigin = await uploadedTexel(page, redirect("https://ks.invalid"), path);
    // A 2D canvas accepts an SVG image but paints nothing for it yet.
    expect(sameOrigin).toEqual(path === "image" ? [0, 81, 195, 255] : [0, 0, 0, 0]);
    expect(await uploadedTexel(page, redirect("https://ks-other.invalid"), path)).toBeNull();
  },
);

test("a page that creates too many contexts loses the oldest one", async ({ page }) => {
  await setContent(page, CANVAS_HTML);
  const lost = await page.evaluate(() => {
    const create = (): WebGLRenderingContext => {
      const canvas = document.createElement("canvas");
      canvas.width = 1;
      canvas.height = 1;
      const gl = canvas.getContext("webgl");
      if (!gl) throw new Error("WebGL 1 context is unavailable");
      return gl;
    };
    const contexts = Array.from({ length: 16 }, create);
    const before = contexts.map((gl) => gl.isContextLost());
    contexts.push(create());
    return { before, after: contexts.map((gl) => gl.isContextLost()) };
  });
  expect(lost.before).toEqual(Array(16).fill(false));
  expect(lost.after).toEqual([true, ...Array(16).fill(false)]);
});

test("readPixels writes only the rows it reads into a larger view", async ({ page }) => {
  await setContent(page, CANVAS_HTML);
  const read = await page.evaluate(() => {
    const gl = document.createElement("canvas").getContext("webgl");
    if (!gl) throw new Error("WebGL 1 context is unavailable");
    gl.clearColor(1, 0, 0, 1);
    gl.clear(gl.COLOR_BUFFER_BIT);
    const view = new Uint8Array(64).fill(7);
    gl.pixelStorei(gl.PACK_ALIGNMENT, 8);
    gl.readPixels(0, 0, 1, 2, gl.RGBA, gl.UNSIGNED_BYTE, view);
    return { error: gl.getError(), head: Array.from(view.subarray(0, 13)), tail: view[63] };
  });
  // The row stride is 8, so bytes 4 to 7 are padding and keep their values.
  expect(read).toEqual({
    error: 0,
    head: [255, 0, 0, 255, 7, 7, 7, 7, 255, 0, 0, 255, 7],
    tail: 7,
  });
});

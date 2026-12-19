// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import {
  GL,
  OBJ,
  attribLocation,
  check,
  cmdBuf,
  execChecked,
  floatBytes,
  glBuffer,
  glCreateObj,
  glDocument,
  glProgram,
  multiplyMat4,
  normalMat3,
  perspective,
  planeGridGeometry,
  rotationX,
  rotationY,
  sphereGeometry,
  torusGeometry,
  translation,
  u16Bytes,
  uniformLocation,
} from "./webgl-helpers.mjs";

// Extra GL constants not in the shared helper table.
const RGBA32F = 0x8814;
const RG32F = 0x8230;
const R32F = 0x822e;
const RGBA32I = 0x8d82;
const RGBA8UI = 0x8d7c;
const RED = 0x1903;
const RG = 0x8227;
const RGBA_INTEGER = 0x8d99;
const INT = 0x1404;
const LINE_STRIP = 0x0003;
const TRIANGLE_FAN = 0x0006;
const FRONT = 0x0404;
const BACK = 0x0405;
const NOTEQUAL = 0x0205;
const INCR_WRAP = 0x8507;
const DECR_WRAP = 0x8508;
const FUNC_SUBTRACT = 0x800a;
const FUNC_REVERSE_SUBTRACT = 0x800b;
const MIN = 0x8007;
const MAX = 0x8008;
const SRC_COLOR = 0x0300;
const ONE_MINUS_SRC_COLOR = 0x0301;
const CONSTANT_COLOR = 0x8001;
const CONSTANT_ALPHA = 0x8003;
const ONE_MINUS_CONSTANT_ALPHA = 0x8004;
const TEXTURE3 = 0x84c3;

// Command opcodes not exposed by cmdBuf.
const EXT_CMD = {
  BLEND_FUNC_SEPARATE: 14,
  BLEND_EQUATION_SEPARATE: 16,
  BLEND_COLOR: 17,
  STENCIL_OP_SEPARATE: 21,
};

function extBlendFuncSeparate(cmds, srcRgb, dstRgb, srcAlpha, dstAlpha) {
  return cmds
    .u8(EXT_CMD.BLEND_FUNC_SEPARATE)
    .u32(srcRgb)
    .u32(dstRgb)
    .u32(srcAlpha)
    .u32(dstAlpha);
}

function extBlendEquationSeparate(cmds, rgb, alpha) {
  return cmds.u8(EXT_CMD.BLEND_EQUATION_SEPARATE).u32(rgb).u32(alpha);
}

function extBlendColor(cmds, red, green, blue, alpha) {
  return cmds.u8(EXT_CMD.BLEND_COLOR).f32(red).f32(green).f32(blue).f32(alpha);
}

function extStencilOpSeparate(cmds, face, fail, zfail, zpass) {
  return cmds
    .u8(EXT_CMD.STENCIL_OP_SEPARATE)
    .u32(face)
    .u32(fail)
    .u32(zfail)
    .u32(zpass);
}

function pixel(doc, node, x, y) {
  return doc.webglReadPixels(node, x, y, 1, 1, GL.RGBA, GL.UNSIGNED_BYTE);
}

function samePixel(a, b) {
  return a[0] === b[0] && a[1] === b[1] && a[2] === b[2] && a[3] === b[3];
}

function sumRgb(p) {
  return p[0] + p[1] + p[2];
}

function glState(name, doc, node, cmds, verify) {
  const state = {
    doc,
    node,
    cmds,
    rc: -1,
    verify() {
      check(state.rc === 0, `${name} webglExec failed (${state.rc})`);
      const err = state.doc.webglGetError(state.node);
      check(err === 0, `${name} gl error 0x${err.toString(16)}`);
      verify(doc, node);
    },
  };
  return state;
}

function hash01(i, salt) {
  let h = (i * 374761393 + salt * 668265263) >>> 0;
  h = ((h ^ (h >>> 13)) * 1274126177) >>> 0;
  return ((h ^ (h >>> 16)) >>> 0) / 4294967296;
}

function scaling(sx, sy, sz) {
  return new Float32Array([sx, 0, 0, 0, 0, sy, 0, 0, 0, 0, sz, 0, 0, 0, 0, 1]);
}

function checkVisible(doc, node, width, height, name) {
  const bg = pixel(doc, node, 2, 2);
  let different = 0;
  for (let iy = 1; iy <= 4; iy++) {
    for (let ix = 1; ix <= 4; ix++) {
      const p = pixel(
        doc,
        node,
        Math.floor((width * ix) / 5),
        Math.floor((height * iy) / 5),
      );
      if (p.length === 4 && !samePixel(p, bg)) different++;
    }
  }
  check(different >= 2, `${name} only ${different} non-background samples`);
}

// -- webgl.msdf-text-ui -----------------------------------------------------------------

const MSDF_UI_VS = `#version 300 es
precision highp float;
layout(location = 0) in vec2 aPos;
layout(location = 1) in vec2 aLocal;
layout(location = 2) in vec2 aHalf;
layout(location = 3) in float aRadius;
layout(location = 4) in vec4 aColor;
out vec2 vLocal;
out vec2 vHalf;
out float vRadius;
out vec4 vColor;
void main() {
  vLocal = aLocal;
  vHalf = aHalf;
  vRadius = aRadius;
  vColor = aColor;
  gl_Position = vec4(aPos, 0.0, 1.0);
}`;

const MSDF_UI_FS = `#version 300 es
precision highp float;
in vec2 vLocal;
in vec2 vHalf;
in float vRadius;
in vec4 vColor;
out vec4 fragColor;
void main() {
  vec2 scale = vec2(800.0 / 600.0, 1.0);
  vec2 p = vLocal * vHalf * scale;
  vec2 ext = vHalf * scale;
  float r = min(vRadius, min(ext.x, ext.y));
  vec2 q = abs(p) - (ext - vec2(r));
  float d = length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - r;
  float aa = max(fwidth(d), 0.0005);
  float alpha = 1.0 - smoothstep(-aa, aa, d);
  float border = smoothstep(-aa * 3.0, -aa, d) * (1.0 - smoothstep(-aa, 0.0, d));
  vec3 col = vColor.rgb + vec3(0.22, 0.28, 0.38) * border;
  float a = alpha * vColor.a;
  fragColor = vec4(col * a, a);
}`;

const MSDF_TEXT_VS = `#version 300 es
precision highp float;
layout(location = 0) in vec2 aPos;
layout(location = 1) in vec2 aUv;
layout(location = 2) in vec4 aColor;
out vec2 vUv;
out vec4 vColor;
void main() {
  vUv = aUv;
  vColor = aColor;
  gl_Position = vec4(aPos, 0.0, 1.0);
}`;

const MSDF_TEXT_FS = `#version 300 es
precision highp float;
in vec2 vUv;
in vec4 vColor;
uniform sampler2D uAtlas;
out vec4 fragColor;
float median3(vec3 c) {
  return c.r + c.g + c.b - min(c.r, min(c.g, c.b)) - max(c.r, max(c.g, c.b));
}
void main() {
  vec3 m = texture(uAtlas, vUv).rgb;
  float sd = median3(m);
  float w = max(fwidth(sd), 0.0005);
  float alpha = smoothstep(0.5 - w, 0.5 + w, sd);
  float a = alpha * vColor.a;
  fragColor = vec4(vColor.rgb * a, a);
}`;

function msdfAtlasTexels() {
  const size = 256;
  const cell = 64;
  const texels = new Uint8Array(size * size * 4);
  for (let cy = 0; cy < 4; cy++) {
    for (let cx = 0; cx < 4; cx++) {
      const c = cy * 4 + cx;
      const shape = c % 4;
      for (let y = 0; y < cell; y++) {
        const ly = ((y + 0.5) / cell) * 2 - 1;
        for (let x = 0; x < cell; x++) {
          const lx = ((x + 0.5) / cell) * 2 - 1;
          let d0;
          let d1;
          let d2;
          if (shape === 0) {
            const r = Math.hypot(lx, ly);
            d0 = 0.52 - r;
            d1 = 0.42 - Math.max(Math.abs(lx), Math.abs(ly));
            d2 = 0.34 - Math.abs(lx + 0.22 * Math.sin(ly * 4.0 + c));
          } else if (shape === 1) {
            d0 = 0.5 - Math.max(Math.abs(lx) - 0.16, Math.abs(ly) - 0.56);
            d1 = 0.46 - Math.abs(lx * 0.8 + ly * 0.4);
            d2 = 0.42 - Math.abs(lx * 0.4 - ly * 0.8);
          } else if (shape === 2) {
            const ring = Math.abs(Math.hypot(lx, ly) - 0.42);
            d0 = 0.24 - ring;
            d1 = 0.52 - Math.hypot(lx - 0.18, ly + 0.1);
            d2 = 0.52 - Math.hypot(lx + 0.18, ly - 0.1);
          } else {
            const w = Math.sin(lx * 3.0 + c) * 0.12 + Math.cos(ly * 2.5 - c * 0.7) * 0.1;
            d0 = 0.4 - Math.hypot(lx, ly) + w * 0.5;
            d1 = 0.36 - Math.max(Math.abs(lx), Math.abs(ly)) + w;
            d2 = 0.3 - Math.abs(lx * 0.7 + ly * 0.7) + Math.cos(lx * 4.0 + ly * 3.0) * 0.08;
          }
          const o = ((cy * cell + y) * size + cx * cell + x) * 4;
          texels[o] = Math.max(0, Math.min(255, Math.round((0.5 + d0 * 1.6) * 255)));
          texels[o + 1] = Math.max(0, Math.min(255, Math.round((0.5 + d1 * 1.6) * 255)));
          texels[o + 2] = Math.max(0, Math.min(255, Math.round((0.5 + d2 * 1.6) * 255)));
          texels[o + 3] = 255;
        }
      }
    }
  }
  return texels;
}

function msdfTextUiState() {
  const { doc, node } = glDocument(800, 600, { webgl2: true });
  const uiProgram = glProgram(doc, node, MSDF_UI_VS, MSDF_UI_FS);
  const textProgram = glProgram(doc, node, MSDF_TEXT_VS, MSDF_TEXT_FS);
  const atlasTex = glCreateObj(doc, node, OBJ.TEXTURE, 0);
  const panelVbo = glBuffer(doc, node);
  const glyphVbo = glBuffer(doc, node);

  const uAtlas = uniformLocation(doc, node, textProgram, "uAtlas");
  const uiPos = attribLocation(doc, node, uiProgram, "aPos");
  const uiLocal = attribLocation(doc, node, uiProgram, "aLocal");
  const uiHalf = attribLocation(doc, node, uiProgram, "aHalf");
  const uiRadius = attribLocation(doc, node, uiProgram, "aRadius");
  const uiColor = attribLocation(doc, node, uiProgram, "aColor");
  const txPos = attribLocation(doc, node, textProgram, "aPos");
  const txUv = attribLocation(doc, node, textProgram, "aUv");
  const txColor = attribLocation(doc, node, textProgram, "aColor");

  const panelData = new Float32Array(12 * 6 * 11);
  let pv = 0;
  const panelColors = [
    [0.13, 0.17, 0.27, 0.92],
    [0.12, 0.23, 0.22, 0.92],
    [0.22, 0.15, 0.28, 0.92],
    [0.24, 0.2, 0.14, 0.92],
  ];
  let panelIndex = 0;
  for (let row = 0; row < 4; row++) {
    for (let col = 0; col < 3; col++) {
      const cx = -0.66 + col * 0.66;
      const cy = -0.72 + row * 0.48;
      const hw = 0.26;
      const hh = 0.17;
      const radius = 0.05;
      const color = panelColors[panelIndex % panelColors.length];
      panelIndex++;
      const corners = [
        [-1, -1],
        [1, -1],
        [1, 1],
        [-1, -1],
        [1, 1],
        [-1, 1],
      ];
      for (const [lx, ly] of corners) {
        panelData[pv++] = cx + lx * hw;
        panelData[pv++] = cy + ly * hh;
        panelData[pv++] = lx;
        panelData[pv++] = ly;
        panelData[pv++] = hw;
        panelData[pv++] = hh;
        panelData[pv++] = radius;
        panelData[pv++] = color[0];
        panelData[pv++] = color[1];
        panelData[pv++] = color[2];
        panelData[pv++] = color[3];
      }
    }
  }

  const glyphData = new Float32Array(120 * 6 * 8);
  let gv = 0;
  const lineColors = [
    [1.0, 1.0, 1.0, 1.0],
    [1.0, 0.86, 0.55, 1.0],
    [0.6, 0.9, 1.0, 1.0],
    [0.85, 1.0, 0.75, 1.0],
    [1.0, 0.72, 0.78, 1.0],
    [0.82, 0.8, 1.0, 1.0],
  ];
  const glyphCorners = [
    [-1, -1],
    [1, -1],
    [1, 1],
    [-1, -1],
    [1, 1],
    [-1, 1],
  ];
  for (let line = 0; line < 6; line++) {
    const cy = 0.8 - line * 0.32;
    for (let col = 0; col < 20; col++) {
      const idx = line * 20 + col;
      const cx = -0.88 + col * 0.092 + (hash01(idx, 1) - 0.5) * 0.01;
      const hw = 0.034 + hash01(idx, 2) * 0.008;
      const hh = 0.05 + hash01(idx, 3) * 0.01;
      const cellX = (idx + line * 3) % 4;
      const cellY = (idx * 3 + line) % 4;
      const color = lineColors[line];
      for (const [lx, ly] of glyphCorners) {
        const u = lx * 0.5 + 0.5;
        const v = ly * 0.5 + 0.5;
        glyphData[gv++] = cx + lx * hw;
        glyphData[gv++] = cy + ly * hh;
        glyphData[gv++] = (cellX + 0.04 + u * 0.92) * 0.25;
        glyphData[gv++] = (cellY + 0.04 + v * 0.92) * 0.25;
        glyphData[gv++] = color[0];
        glyphData[gv++] = color[1];
        glyphData[gv++] = color[2];
        glyphData[gv++] = color[3];
      }
    }
  }

  execChecked(
    doc,
    node,
    cmdBuf()
      .viewport(0, 0, 800, 600)
      .disable(GL.DEPTH_TEST)
      .disable(GL.CULL_FACE)
      .disable(GL.STENCIL_TEST)
      .disable(GL.SCISSOR_TEST)
      .depthMask(false)
      .colorMask(true, true, true, true)
      .activeTexture(GL.TEXTURE0)
      .bindTexture(GL.TEXTURE_2D, atlasTex)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MIN_FILTER, GL.LINEAR)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MAG_FILTER, GL.LINEAR)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_S, GL.CLAMP_TO_EDGE)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_T, GL.CLAMP_TO_EDGE)
      .texImage2D(GL.TEXTURE_2D, 0, GL.RGBA8, 256, 256, msdfAtlasTexels(), {
        format: GL.RGBA,
        type: GL.UNSIGNED_BYTE,
      })
      .bindBuffer(GL.ARRAY_BUFFER, panelVbo)
      .bufferData(GL.ARRAY_BUFFER, floatBytes(panelData))
      .bindBuffer(GL.ARRAY_BUFFER, glyphVbo)
      .bufferData(GL.ARRAY_BUFFER, floatBytes(glyphData))
      .enableVertexAttribArray(uiPos)
      .enableVertexAttribArray(uiLocal)
      .enableVertexAttribArray(uiHalf)
      .enableVertexAttribArray(uiRadius)
      .enableVertexAttribArray(uiColor)
      .enableVertexAttribArray(txPos)
      .enableVertexAttribArray(txUv)
      .enableVertexAttribArray(txColor)
      .useProgram(textProgram)
      .uniform1iv(uAtlas, [0])
      .finish(),
  );

  const cmds = cmdBuf()
    .bindFramebuffer(GL.FRAMEBUFFER, 0)
    .viewport(0, 0, 800, 600)
    .disable(GL.DEPTH_TEST)
    .disable(GL.CULL_FACE)
    .disable(GL.STENCIL_TEST)
    .disable(GL.SCISSOR_TEST)
    .depthMask(false)
    .colorMask(true, true, true, true)
    .clearColor(0.06, 0.07, 0.1, 1)
    .clear(GL.COLOR_BUFFER_BIT)
    .enable(GL.BLEND)
    .blendFunc(GL.ONE, GL.ONE_MINUS_SRC_ALPHA)
    .blendEquation(GL.FUNC_ADD)
    .useProgram(uiProgram)
    .bindBuffer(GL.ARRAY_BUFFER, panelVbo)
    .vertexAttribPointer(uiPos, 2, GL.FLOAT, false, 44, 0)
    .vertexAttribPointer(uiLocal, 2, GL.FLOAT, false, 44, 8)
    .vertexAttribPointer(uiHalf, 2, GL.FLOAT, false, 44, 16)
    .vertexAttribPointer(uiRadius, 1, GL.FLOAT, false, 44, 24)
    .vertexAttribPointer(uiColor, 4, GL.FLOAT, false, 44, 28)
    .drawArrays(GL.TRIANGLES, 0, 72)
    .useProgram(textProgram)
    .bindBuffer(GL.ARRAY_BUFFER, glyphVbo)
    .vertexAttribPointer(txPos, 2, GL.FLOAT, false, 32, 0)
    .vertexAttribPointer(txUv, 2, GL.FLOAT, false, 32, 8)
    .vertexAttribPointer(txColor, 4, GL.FLOAT, false, 32, 16)
    .activeTexture(GL.TEXTURE0)
    .bindTexture(GL.TEXTURE_2D, atlasTex)
    .drawArrays(GL.TRIANGLES, 0, 720)
    .disable(GL.BLEND)
    .finish();

  return glState("msdf-text-ui", doc, node, cmds, (d, n) => {
    checkVisible(d, n, 800, 600, "msdf-text-ui");
    const panel = pixel(d, n, 400, 372);
    const bg = pixel(d, n, 2, 2);
    check(panel.length === 4 && panel[3] === 255, "msdf-text-ui alpha");
    check(!samePixel(panel, bg), "msdf-text-ui matches background");
  });
}

// -- webgl.video-texupload --------------------------------------------------------------

const VIDEO_VS = `#version 300 es
precision highp float;
layout(location = 0) in vec2 aPos;
out vec2 vUv;
void main() {
  vUv = aPos * 0.5 + 0.5;
  gl_Position = vec4(aPos, 0.0, 1.0);
}`;

const VIDEO_FS = `#version 300 es
precision highp float;
in vec2 vUv;
uniform sampler2D uVideo;
uniform mat3 uColorMatrix;
uniform float uSaturation;
out vec4 fragColor;
void main() {
  vec3 c = texture(uVideo, vUv).rgb;
  vec3 m = uColorMatrix * c;
  float luma = dot(m, vec3(0.2126, 0.7152, 0.0722));
  vec3 sat = mix(vec3(luma), m, uSaturation);
  vec2 q = vUv - 0.5;
  float vig = clamp(1.0 - dot(q, q) * 1.25, 0.0, 1.0);
  vec3 col = clamp(sat * vig, 0.0, 1.0);
  col = col * (1.1 - 0.1 * col);
  fragColor = vec4(col, 1.0);
}`;

function videoFrameBytes(shift) {
  const w = 1280;
  const h = 720;
  const data = new Uint8Array(w * h * 4);
  const palette = [
    [225, 65, 45],
    [240, 165, 45],
    [225, 220, 65],
    [65, 195, 105],
    [45, 165, 225],
    [120, 85, 220],
  ];
  for (let y = 0; y < h; y++) {
    const gy = y / (h - 1);
    for (let x = 0; x < w; x++) {
      const bx = Math.floor((x + shift) / 160) % palette.length;
      const base = palette[bx];
      const wave = 0.72 + 0.28 * Math.sin((x + y + shift * 2) * 0.012);
      const bar = (x + shift * 3) % 320 < 26 ? 0.55 : 1.0;
      const o = (y * w + x) * 4;
      data[o] = Math.max(0, Math.min(255, Math.round(base[0] * wave * bar)));
      data[o + 1] = Math.max(0, Math.min(255, Math.round(base[1] * wave * bar)));
      data[o + 2] = Math.max(
        0,
        Math.min(255, Math.round((base[2] * wave + 60 * gy) * bar)),
      );
      data[o + 3] = 255;
    }
  }
  return data;
}

function videoTexuploadState() {
  const { doc, node } = glDocument(1280, 720, { webgl2: true });
  const program = glProgram(doc, node, VIDEO_VS, VIDEO_FS);
  const videoTex = glCreateObj(doc, node, OBJ.TEXTURE, 0);
  const quadVbo = glBuffer(doc, node);
  const aPos = attribLocation(doc, node, program, "aPos");
  const uVideo = uniformLocation(doc, node, program, "uVideo");
  const uMatrix = uniformLocation(doc, node, program, "uColorMatrix");
  const uSaturation = uniformLocation(doc, node, program, "uSaturation");

  const frame0 = videoFrameBytes(0);
  const frame1 = videoFrameBytes(70);

  execChecked(
    doc,
    node,
    cmdBuf()
      .viewport(0, 0, 1280, 720)
      .disable(GL.DEPTH_TEST)
      .disable(GL.BLEND)
      .disable(GL.CULL_FACE)
      .disable(GL.STENCIL_TEST)
      .disable(GL.SCISSOR_TEST)
      .depthMask(false)
      .colorMask(true, true, true, true)
      .activeTexture(GL.TEXTURE0)
      .bindTexture(GL.TEXTURE_2D, videoTex)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MIN_FILTER, GL.LINEAR)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MAG_FILTER, GL.LINEAR)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_S, GL.CLAMP_TO_EDGE)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_T, GL.CLAMP_TO_EDGE)
      .texImage2D(GL.TEXTURE_2D, 0, GL.RGBA8, 1280, 720, null, {
        format: GL.RGBA,
        type: GL.UNSIGNED_BYTE,
      })
      .bindBuffer(GL.ARRAY_BUFFER, quadVbo)
      .bufferData(
        GL.ARRAY_BUFFER,
        floatBytes([-1, -1, 1, -1, -1, 1, 1, -1, 1, 1, -1, 1]),
      )
      .enableVertexAttribArray(aPos)
      .useProgram(program)
      .uniform1iv(uVideo, [0])
      .uniformMatrix3fv(uMatrix, false, [1.05, 0.02, 0.0, -0.02, 1.02, 0.03, 0.01, -0.01, 0.98])
      .uniform1fv(uSaturation, [1.12])
      .finish(),
  );

  const build = (frameBytes) =>
    cmdBuf()
      .bindFramebuffer(GL.FRAMEBUFFER, 0)
      .viewport(0, 0, 1280, 720)
      .disable(GL.DEPTH_TEST)
      .disable(GL.BLEND)
      .disable(GL.CULL_FACE)
      .disable(GL.STENCIL_TEST)
      .disable(GL.SCISSOR_TEST)
      .depthMask(false)
      .colorMask(true, true, true, true)
      .clearColor(0.02, 0.02, 0.03, 1)
      .clear(GL.COLOR_BUFFER_BIT)
      .useProgram(program)
      .bindBuffer(GL.ARRAY_BUFFER, quadVbo)
      .vertexAttribPointer(aPos, 2, GL.FLOAT, false, 8, 0)
      .activeTexture(GL.TEXTURE0)
      .bindTexture(GL.TEXTURE_2D, videoTex)
      .texSubImage2D(GL.TEXTURE_2D, 0, [0, 0, 1280, 720], frameBytes, {
        format: GL.RGBA,
        type: GL.UNSIGNED_BYTE,
      })
      .drawArrays(GL.TRIANGLES, 0, 6)
      .finish();

  const cmds = [build(frame0), build(frame1)];
  const state = {
    doc,
    node,
    cmds: cmds[0],
    frames: cmds,
    phase: 0,
    rc: -1,
    verify() {
      check(state.rc === 0, `video-texupload webglExec failed (${state.rc})`);
      const err = state.doc.webglGetError(state.node);
      check(err === 0, `video-texupload gl error 0x${err.toString(16)}`);
      checkVisible(doc, node, 1280, 720, "video-texupload");
    },
  };
  return state;
}

// -- webgl.picking-id-int ---------------------------------------------------------------

const PICK_VS = `#version 300 es
precision highp float;
precision highp int;
layout(location = 0) in vec3 aPos;
layout(location = 1) in mat4 instanceMatrix;
layout(location = 5) in float aId;
uniform mat4 uMvp;
flat out int vId;
void main() {
  vId = int(aId + 0.5);
  gl_Position = uMvp * instanceMatrix * vec4(aPos, 1.0);
}`;

const PICK_FS = `#version 300 es
precision highp float;
precision highp int;
flat in int vId;
out vec4 fragColor;
void main() {
  int id = vId;
  fragColor = vec4(
    float(id & 255) / 255.0,
    float((id >> 8) & 255) / 255.0,
    float((id >> 16) & 255) / 255.0,
    1.0);
}`;

function pickingIdIntState() {
  const { doc, node } = glDocument(640, 480, { webgl2: true });
  const program = glProgram(doc, node, PICK_VS, PICK_FS);
  const mesh = sphereGeometry(4, 4);
  const vbo = glBuffer(doc, node);
  const ibo = glBuffer(doc, node);
  const instanceVbo = glBuffer(doc, node);
  const idVbo = glBuffer(doc, node);
  const idTex = glCreateObj(doc, node, OBJ.TEXTURE, 0);
  const idFbo = glCreateObj(doc, node, OBJ.FRAMEBUFFER, 0);

  const aPos = attribLocation(doc, node, program, "aPos");
  const instanceMatrix = attribLocation(doc, node, program, "instanceMatrix");
  const aId = attribLocation(doc, node, program, "aId");
  const uMvp = uniformLocation(doc, node, program, "uMvp");

  const drawCount = 80;
  const matrices = new Float32Array(drawCount * 16);
  const ids = new Float32Array(drawCount);
  for (let i = 0; i < drawCount; i++) {
    const angle = i * 2.399963;
    const radius = 0.07 + 0.22 * Math.sqrt(hash01(i, 11));
    const x = Math.cos(angle) * radius;
    const y = Math.sin(angle) * radius * 0.8;
    const z = -0.45 + 0.9 * hash01(i, 12);
    const s = 0.13 + 0.1 * hash01(i, 13);
    const model = multiplyMat4(
      translation(x, y, z),
      multiplyMat4(rotationY(hash01(i, 14) * 6.2831), scaling(s, s, s)),
    );
    matrices.set(model, i * 16);
    ids[i] = i + 1;
  }
  const baseMvp = multiplyMat4(
    perspective(Math.PI / 4, 640 / 480, 0.1, 100),
    translation(0, 0, -3.2),
  );

  const setup = cmdBuf()
    .viewport(0, 0, 640, 480)
    .disable(GL.DEPTH_TEST)
    .disable(GL.BLEND)
    .disable(GL.CULL_FACE)
    .disable(GL.STENCIL_TEST)
    .disable(GL.SCISSOR_TEST)
    .depthMask(false)
    .colorMask(true, true, true, true)
    .activeTexture(GL.TEXTURE0)
    .bindTexture(GL.TEXTURE_2D, idTex)
    .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MIN_FILTER, GL.NEAREST)
    .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MAG_FILTER, GL.NEAREST)
    .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_S, GL.CLAMP_TO_EDGE)
    .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_T, GL.CLAMP_TO_EDGE)
    .texImage2D(GL.TEXTURE_2D, 0, GL.RGBA8, 640, 480, null, {
      format: GL.RGBA,
      type: GL.UNSIGNED_BYTE,
    })
    .bindFramebuffer(GL.FRAMEBUFFER, idFbo)
    .framebufferTexture2D(GL.FRAMEBUFFER, GL.COLOR_ATTACHMENT0, GL.TEXTURE_2D, idTex, 0)
    .bindBuffer(GL.ARRAY_BUFFER, vbo)
    .bufferData(GL.ARRAY_BUFFER, mesh.vertexBytes)
    .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, ibo)
    .bufferData(GL.ELEMENT_ARRAY_BUFFER, mesh.indexBytes)
    .bindBuffer(GL.ARRAY_BUFFER, instanceVbo)
    .bufferData(GL.ARRAY_BUFFER, floatBytes(matrices))
    .bindBuffer(GL.ARRAY_BUFFER, idVbo)
    .bufferData(GL.ARRAY_BUFFER, floatBytes(ids))
    .enableVertexAttribArray(aPos)
    .enableVertexAttribArray(aId)
    .useProgram(program)
    .uniformMatrix4fv(uMvp, false, baseMvp)
    .bindBuffer(GL.ARRAY_BUFFER, instanceVbo);
  for (let col = 0; col < 4; col++) {
    setup
      .enableVertexAttribArray(instanceMatrix + col)
      .vertexAttribPointer(instanceMatrix + col, 4, GL.FLOAT, false, 64, col * 16)
      .vertexAttribDivisor(instanceMatrix + col, 1);
  }
  setup
    .bindBuffer(GL.ARRAY_BUFFER, idVbo)
    .vertexAttribPointer(aId, 1, GL.FLOAT, false, 4, 0)
    .vertexAttribDivisor(aId, 1);
  execChecked(doc, node, setup.finish());
  check(
    doc.webglCheckFramebufferStatus(node, GL.FRAMEBUFFER) === GL.FRAMEBUFFER_COMPLETE,
    "picking-id-int fbo incomplete",
  );
  execChecked(doc, node, cmdBuf().bindFramebuffer(GL.FRAMEBUFFER, 0).finish());

  const cmdsRender = cmdBuf()
    .bindFramebuffer(GL.FRAMEBUFFER, idFbo)
    .viewport(0, 0, 640, 480)
    .disable(GL.DEPTH_TEST)
    .disable(GL.BLEND)
    .disable(GL.CULL_FACE)
    .disable(GL.STENCIL_TEST)
    .disable(GL.SCISSOR_TEST)
    .depthMask(false)
    .colorMask(true, true, true, true)
    .clearColor(0, 0, 0, 0)
    .clear(GL.COLOR_BUFFER_BIT)
    .useProgram(program)
    .bindBuffer(GL.ARRAY_BUFFER, vbo)
    .vertexAttribPointer(aPos, 3, GL.FLOAT, false, 24, 0)
    .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, ibo)
    .drawElementsInstanced(
      GL.TRIANGLES,
      mesh.indexCount,
      GL.UNSIGNED_SHORT,
      0,
      drawCount,
    )
    .finish();
  const cmdsBlit = cmdBuf()
    .bindFramebuffer(GL.READ_FRAMEBUFFER, idFbo)
    .bindFramebuffer(GL.DRAW_FRAMEBUFFER, 0)
    .blitFramebuffer([0, 0, 640, 480], [0, 0, 640, 480], GL.COLOR_BUFFER_BIT, GL.NEAREST)
    .bindFramebuffer(GL.FRAMEBUFFER, 0)
    .finish();

  const hitPoints = [
    [8, 8],
    [320, 240],
    [280, 230],
    [360, 250],
  ];
  const state = {
    doc,
    node,
    cmds: cmdsRender,
    cmdsBlit,
    hitPoints,
    hits: [],
    rc: -1,
    blitRc: -1,
    verify() {
      check(state.rc === 0, `picking-id-int webglExec failed (${state.rc})`);
      check(state.blitRc === 0, `picking-id-int blit failed (${state.blitRc})`);
      const err = state.doc.webglGetError(state.node);
      check(err === 0, `picking-id-int gl error 0x${err.toString(16)}`);
      check(state.hits.length === hitPoints.length, "picking-id-int missing hit reads");
      check(state.hits[0] === 0, `picking-id-int background hit ${state.hits[0]}`);
      for (let i = 1; i < state.hits.length; i++) {
        const id = state.hits[i];
        check(id >= 1 && id <= drawCount, `picking-id-int hit id ${id}`);
      }
      checkVisible(doc, node, 640, 480, "picking-id-int");
    },
  };
  return state;
}

// -- webgl.multi-viewport-cad -----------------------------------------------------------

const CAD_VS = `#version 300 es
precision highp float;
layout(location = 0) in vec3 aPos;
layout(location = 1) in vec3 aNormal;
uniform mat4 uMvp;
uniform mat4 uModel;
uniform mat3 uNormalMat;
out vec3 vNormal;
out vec3 vWorld;
void main() {
  vec4 world = uModel * vec4(aPos, 1.0);
  vWorld = world.xyz;
  vNormal = uNormalMat * aNormal;
  gl_Position = uMvp * vec4(aPos, 1.0);
}`;

const CAD_FS = `#version 300 es
precision highp float;
in vec3 vNormal;
in vec3 vWorld;
uniform vec3 uLightPos;
uniform vec3 uEye;
uniform vec3 uBaseColor;
out vec4 fragColor;
void main() {
  vec3 N = normalize(vNormal);
  vec3 L = normalize(uLightPos - vWorld);
  vec3 V = normalize(uEye - vWorld);
  vec3 H = normalize(L + V);
  float diff = max(dot(N, L), 0.0);
  float sp = max(dot(N, H), 0.0);
  sp = sp * sp;
  sp = sp * sp;
  sp = sp * sp;
  vec3 col = uBaseColor * (0.16 + 0.84 * diff) + vec3(0.9, 0.94, 1.0) * sp * 0.45;
  fragColor = vec4(col, 1.0);
}`;

const CAD_LINE_VS = `#version 300 es
precision highp float;
layout(location = 0) in vec3 aPos;
uniform mat4 uMvp;
void main() {
  gl_Position = uMvp * vec4(aPos, 1.0);
}`;

const CAD_LINE_FS = `#version 300 es
precision highp float;
uniform vec3 uColor;
out vec4 fragColor;
void main() {
  fragColor = vec4(uColor, 1.0);
}`;

function torusWireIndices(majorSegments, minorSegments) {
  const cols = minorSegments + 1;
  const indices = [];
  for (let i = 0; i < majorSegments; i++) {
    for (let j = 0; j <= minorSegments; j++) {
      indices.push(i * cols + j, (i + 1) * cols + j);
    }
  }
  for (let i = 0; i <= majorSegments; i++) {
    for (let j = 0; j < minorSegments; j++) {
      indices.push(i * cols + j, i * cols + j + 1);
    }
  }
  return new Uint16Array(indices);
}

function multiViewportCadState() {
  const { doc, node } = glDocument(800, 600, { webgl2: true });
  const cadProgram = glProgram(doc, node, CAD_VS, CAD_FS);
  const lineProgram = glProgram(doc, node, CAD_LINE_VS, CAD_LINE_FS);
  const torus = torusGeometry(20, 6, 0.65, 0.28);
  const wire = torusWireIndices(20, 6);
  const meshVbo = glBuffer(doc, node);
  const meshIbo = glBuffer(doc, node);
  const wireIbo = glBuffer(doc, node);
  const axisVbo = glBuffer(doc, node);

  const cadPos = attribLocation(doc, node, cadProgram, "aPos");
  const cadNormal = attribLocation(doc, node, cadProgram, "aNormal");
  const cadMvp = uniformLocation(doc, node, cadProgram, "uMvp");
  const cadModel = uniformLocation(doc, node, cadProgram, "uModel");
  const cadNormalMat = uniformLocation(doc, node, cadProgram, "uNormalMat");
  const cadLight = uniformLocation(doc, node, cadProgram, "uLightPos");
  const cadEye = uniformLocation(doc, node, cadProgram, "uEye");
  const cadBase = uniformLocation(doc, node, cadProgram, "uBaseColor");
  const linePos = attribLocation(doc, node, lineProgram, "aPos");
  const lineMvp = uniformLocation(doc, node, lineProgram, "uMvp");
  const lineColor = uniformLocation(doc, node, lineProgram, "uColor");

  const axisVerts = new Float32Array([
    0, 0, 0, 0.55, 0, 0, 1.1, 0, 0,
    0, 0, 0, 0, 0.55, 0, 0, 1.1, 0,
    0, 0, 0, 0, 0, 0.55, 0, 0, 1.1,
  ]);

  execChecked(
    doc,
    node,
    cmdBuf()
      .viewport(0, 0, 800, 600)
      .disable(GL.DEPTH_TEST)
      .disable(GL.BLEND)
      .disable(GL.CULL_FACE)
      .disable(GL.STENCIL_TEST)
      .disable(GL.SCISSOR_TEST)
      .depthMask(false)
      .colorMask(true, true, true, true)
      .bindBuffer(GL.ARRAY_BUFFER, meshVbo)
      .bufferData(GL.ARRAY_BUFFER, torus.vertexBytes)
      .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, meshIbo)
      .bufferData(GL.ELEMENT_ARRAY_BUFFER, torus.indexBytes)
      .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, wireIbo)
      .bufferData(GL.ELEMENT_ARRAY_BUFFER, u16Bytes(wire))
      .bindBuffer(GL.ARRAY_BUFFER, axisVbo)
      .bufferData(GL.ARRAY_BUFFER, floatBytes(axisVerts))
      .enableVertexAttribArray(cadPos)
      .enableVertexAttribArray(cadNormal)
      .enableVertexAttribArray(linePos)
      .finish(),
  );

  const viewProj = multiplyMat4(
    perspective(Math.PI / 4, 400 / 300, 0.1, 100),
    translation(0, 0, -3.6),
  );
  const quadrants = [
    { x: 0, y: 0, w: 400, h: 300, bg: [0.03, 0.04, 0.07, 1], angle: 0.45, tilt: 0.5, base: [0.62, 0.66, 0.78] },
    { x: 400, y: 0, w: 400, h: 300, bg: [0.04, 0.03, 0.07, 1], angle: 1.35, tilt: 0.65, base: [0.75, 0.62, 0.52] },
    { x: 0, y: 300, w: 400, h: 300, bg: [0.03, 0.05, 0.06, 1], angle: 2.3, tilt: 0.4, base: [0.55, 0.72, 0.68] },
    { x: 400, y: 300, w: 400, h: 300, bg: [0.05, 0.04, 0.06, 1], angle: 3.1, tilt: 0.7, base: [0.68, 0.58, 0.78] },
  ];
  for (const q of quadrants) {
    const model = multiplyMat4(rotationY(q.angle), rotationX(q.tilt));
    q.model = model;
    q.mvp = multiplyMat4(viewProj, model);
    q.normalMat = normalMat3(model);
  }

  const cmds = cmdBuf()
    .bindFramebuffer(GL.FRAMEBUFFER, 0)
    .viewport(0, 0, 800, 600)
    .disable(GL.DEPTH_TEST)
    .disable(GL.BLEND)
    .disable(GL.CULL_FACE)
    .disable(GL.STENCIL_TEST)
    .disable(GL.SCISSOR_TEST)
    .depthMask(true)
    .colorMask(true, true, true, true)
    .enable(GL.POLYGON_OFFSET_FILL)
    .polygonOffset(1.0, 1.0)
    .clearColor(0.03, 0.04, 0.06, 1)
    .clearDepth(1)
    .clear(GL.COLOR_BUFFER_BIT | GL.DEPTH_BUFFER_BIT)
    .enable(GL.SCISSOR_TEST);
  for (const q of quadrants) {
    cmds
      .scissor(q.x, q.y, q.w, q.h)
      .viewport(q.x, q.y, q.w, q.h)
      .enable(GL.DEPTH_TEST)
      .depthFunc(GL.LESS)
      .depthMask(true)
      .clearColor(q.bg[0], q.bg[1], q.bg[2], q.bg[3])
      .clearDepth(1)
      .clear(GL.COLOR_BUFFER_BIT | GL.DEPTH_BUFFER_BIT)
      .useProgram(cadProgram)
      .bindBuffer(GL.ARRAY_BUFFER, meshVbo)
      .vertexAttribPointer(cadPos, 3, GL.FLOAT, false, 44, 0)
      .vertexAttribPointer(cadNormal, 3, GL.FLOAT, false, 44, 12)
      .uniformMatrix4fv(cadMvp, false, q.mvp)
      .uniformMatrix4fv(cadModel, false, q.model)
      .uniformMatrix3fv(cadNormalMat, false, q.normalMat)
      .uniform3fv(cadLight, [2.0, 3.0, 3.2])
      .uniform3fv(cadEye, [0, 0, 3.6])
      .uniform3fv(cadBase, q.base)
      .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, meshIbo)
      .drawElements(GL.TRIANGLES, torus.indexCount, GL.UNSIGNED_SHORT, 0)
      .useProgram(lineProgram)
      .bindBuffer(GL.ARRAY_BUFFER, meshVbo)
      .vertexAttribPointer(linePos, 3, GL.FLOAT, false, 44, 0)
      .uniformMatrix4fv(lineMvp, false, q.mvp)
      .uniform3fv(lineColor, [0.92, 0.96, 1.0])
      .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, wireIbo)
      .drawElements(GL.LINES, wire.length, GL.UNSIGNED_SHORT, 0)
      .bindBuffer(GL.ARRAY_BUFFER, axisVbo)
      .vertexAttribPointer(linePos, 3, GL.FLOAT, false, 12, 0)
      .uniform3fv(lineColor, [1.0, 0.25, 0.2])
      .drawArrays(LINE_STRIP, 0, 3)
      .uniform3fv(lineColor, [0.25, 1.0, 0.3])
      .drawArrays(LINE_STRIP, 3, 3)
      .uniform3fv(lineColor, [0.25, 0.45, 1.0])
      .drawArrays(LINE_STRIP, 6, 3);
  }
  const finished = cmds.disable(GL.SCISSOR_TEST).finish();

  return glState("multi-viewport-cad", doc, node, finished, (d, n) => {
    for (const q of quadrants) {
      const cx = q.x + q.w / 2;
      const cy = q.y + q.h / 2;
      const samples = [
        pixel(d, n, cx + 85, cy),
        pixel(d, n, cx - 85, cy),
        pixel(d, n, cx, cy + 65),
      ];
      const bg = pixel(d, n, q.x + 4, q.y + 4);
      const drawn = samples.filter((p) => p.length === 4 && !samePixel(p, bg)).length;
      check(drawn >= 1, `multi-viewport-cad quadrant ${q.x},${q.y} empty`);
    }
    checkVisible(d, n, 800, 600, "multi-viewport-cad");
  });
}

// -- webgl.gpu-particles-tf -------------------------------------------------------------

const PARTICLE_QUAD_VS = `#version 300 es
precision highp float;
layout(location = 0) in vec2 aPos;
out vec2 vUv;
void main() {
  vUv = aPos * 0.5 + 0.5;
  gl_Position = vec4(aPos, 0.0, 1.0);
}`;

const PARTICLE_SIM_FS = `#version 300 es
precision highp float;
precision highp int;
uniform sampler2D uState;
uniform float uDt;
in vec2 vUv;
out vec4 fragColor;
void main() {
  ivec2 size = textureSize(uState, 0);
  ivec2 coord = ivec2(gl_FragCoord.xy);
  vec4 s = texelFetch(uState, coord, 0);
  vec2 p = s.xy;
  vec2 v = s.zw;
  float r = length(p);
  vec2 tangent = vec2(-p.y, p.x);
  vec2 force = tangent * (0.75 / (r + 0.22)) + vec2(0.0, -0.18);
  v += force * uDt;
  v *= 0.994;
  p += v * uDt;
  if (p.x < -0.92) { p.x = -0.92; v.x = abs(v.x) * 0.6; }
  if (p.x > 0.92) { p.x = 0.92; v.x = -abs(v.x) * 0.6; }
  if (p.y < -0.92) { p.y = -0.92; v.y = abs(v.y) * 0.6; }
  if (p.y > 0.92) { p.y = 0.92; v.y = -abs(v.y) * 0.6; }
  fragColor = vec4(p, v);
}`;

const PARTICLE_RENDER_VS = `#version 300 es
precision highp float;
precision highp int;
layout(location = 0) in float aIndex;
uniform sampler2D uState;
out vec3 vColor;
out float vSeed;
void main() {
  ivec2 size = textureSize(uState, 0);
  int idx = int(aIndex + 0.5);
  ivec2 coord = ivec2(idx % size.x, idx / size.x);
  vec4 s = texelFetch(uState, coord, 0);
  gl_Position = vec4(s.xy, 0.0, 1.0);
  float speed = length(s.zw);
  gl_PointSize = 6.5 + 12.0 * clamp(speed * 1.1, 0.0, 1.0);
  float h = fract(float(idx) * 0.6180339);
  vColor = mix(vec3(0.2, 0.55, 1.0), vec3(1.0, 0.42, 0.18), h);
  vSeed = fract(float(idx) * 0.37);
}`;

const PARTICLE_RENDER_FS = `#version 300 es
precision highp float;
in vec3 vColor;
in float vSeed;
out vec4 fragColor;
void main() {
  vec2 p = gl_PointCoord - vec2(0.5);
  float r = length(p) * 2.0;
  if (r > 1.0) discard;
  float t = 1.0 - r;
  float falloff = t * t * (0.5 + 0.5 * vSeed);
  fragColor = vec4(vColor * falloff, falloff);
}`;

function makeFloatTarget(doc, node, width, height, internalFormat, uploadBytes) {
  const tex = glCreateObj(doc, node, OBJ.TEXTURE, 0);
  const fbo = glCreateObj(doc, node, OBJ.FRAMEBUFFER, 0);
  const setup = cmdBuf()
    .activeTexture(GL.TEXTURE0)
    .bindTexture(GL.TEXTURE_2D, tex)
    .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MIN_FILTER, GL.LINEAR)
    .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MAG_FILTER, GL.LINEAR)
    .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_S, GL.CLAMP_TO_EDGE)
    .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_T, GL.CLAMP_TO_EDGE);
  if (uploadBytes) {
    setup.texImage2D(GL.TEXTURE_2D, 0, internalFormat, width, height, uploadBytes, {
      format: GL.RGBA,
      type: GL.FLOAT,
    });
  } else {
    setup.texImage2D(GL.TEXTURE_2D, 0, internalFormat, width, height, null, {
      format: GL.RGBA,
      type: internalFormat === GL.RGBA16F ? GL.HALF_FLOAT : GL.FLOAT,
    });
  }
  setup
    .bindFramebuffer(GL.FRAMEBUFFER, fbo)
    .framebufferTexture2D(GL.FRAMEBUFFER, GL.COLOR_ATTACHMENT0, GL.TEXTURE_2D, tex, 0)
    .finish();
  execChecked(doc, node, setup.finish());
  check(
    doc.webglCheckFramebufferStatus(node, GL.FRAMEBUFFER) === GL.FRAMEBUFFER_COMPLETE,
    `float target ${width}x${height} incomplete`,
  );
  execChecked(doc, node, cmdBuf().bindFramebuffer(GL.FRAMEBUFFER, 0).finish());
  return { tex, fbo, width, height };
}

function gpuParticlesState() {
  const { doc, node } = glDocument(640, 480, { webgl2: true });
  const simProgram = glProgram(doc, node, PARTICLE_QUAD_VS, PARTICLE_SIM_FS);
  const renderProgram = glProgram(doc, node, PARTICLE_RENDER_VS, PARTICLE_RENDER_FS);
  const quadVbo = glBuffer(doc, node);
  const pointsVbo = glBuffer(doc, node);

  const grid = 32;
  const count = 1000;
  const initial = new Float32Array(grid * grid * 4);
  for (let i = 0; i < count; i++) {
    const angle = hash01(i, 1) * Math.PI * 2;
    const radius = Math.sqrt(hash01(i, 2)) * 0.78;
    const px = Math.cos(angle) * radius;
    const py = Math.sin(angle) * radius * 0.9;
    const speed = 0.15 + 0.35 * hash01(i, 3);
    const dir = angle + Math.PI * 0.5 + (hash01(i, 4) - 0.5) * 0.8;
    initial[i * 4] = px;
    initial[i * 4 + 1] = py;
    initial[i * 4 + 2] = Math.cos(dir) * speed;
    initial[i * 4 + 3] = Math.sin(dir) * speed;
  }
  const initialBytes = floatBytes(initial);
  const texA = makeFloatTarget(doc, node, grid, grid, RGBA32F, initialBytes);
  const texB = makeFloatTarget(doc, node, grid, grid, RGBA32F, initialBytes);
  for (const t of [texA, texB]) {
    execChecked(
      doc,
      node,
      cmdBuf()
        .activeTexture(GL.TEXTURE0)
        .bindTexture(GL.TEXTURE_2D, t.tex)
        .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MIN_FILTER, GL.NEAREST)
        .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MAG_FILTER, GL.NEAREST)
        .finish(),
    );
  }

  const indices = new Float32Array(count);
  for (let i = 0; i < count; i++) indices[i] = i;

  const qPos = attribLocation(doc, node, simProgram, "aPos");
  const simState = uniformLocation(doc, node, simProgram, "uState");
  const simDt = uniformLocation(doc, node, simProgram, "uDt");
  const rIndex = attribLocation(doc, node, renderProgram, "aIndex");
  const rState = uniformLocation(doc, node, renderProgram, "uState");

  execChecked(
    doc,
    node,
    cmdBuf()
      .viewport(0, 0, 640, 480)
      .disable(GL.DEPTH_TEST)
      .disable(GL.BLEND)
      .disable(GL.CULL_FACE)
      .disable(GL.STENCIL_TEST)
      .disable(GL.SCISSOR_TEST)
      .depthMask(false)
      .colorMask(true, true, true, true)
      .bindBuffer(GL.ARRAY_BUFFER, quadVbo)
      .bufferData(
        GL.ARRAY_BUFFER,
        floatBytes([-1, -1, 1, -1, -1, 1, 1, -1, 1, 1, -1, 1]),
      )
      .bindBuffer(GL.ARRAY_BUFFER, pointsVbo)
      .bufferData(GL.ARRAY_BUFFER, floatBytes(indices))
      .enableVertexAttribArray(qPos)
      .enableVertexAttribArray(rIndex)
      .useProgram(simProgram)
      .uniform1iv(simState, [0])
      .uniform1fv(simDt, [0.06])
      .useProgram(renderProgram)
      .uniform1iv(rState, [0])
      .finish(),
  );

  const build = (readTex, writeTarget, renderTex) =>
    cmdBuf()
      .bindFramebuffer(GL.FRAMEBUFFER, writeTarget.fbo)
      .viewport(0, 0, grid, grid)
      .disable(GL.DEPTH_TEST)
      .disable(GL.BLEND)
      .disable(GL.CULL_FACE)
      .disable(GL.STENCIL_TEST)
      .disable(GL.SCISSOR_TEST)
      .depthMask(false)
      .colorMask(true, true, true, true)
      .useProgram(simProgram)
      .bindBuffer(GL.ARRAY_BUFFER, quadVbo)
      .vertexAttribPointer(qPos, 2, GL.FLOAT, false, 8, 0)
      .activeTexture(GL.TEXTURE0)
      .bindTexture(GL.TEXTURE_2D, readTex.tex)
      .drawArrays(GL.TRIANGLES, 0, 6)
      .bindFramebuffer(GL.FRAMEBUFFER, 0)
      .viewport(0, 0, 640, 480)
      .clearColor(0.02, 0.02, 0.05, 1)
      .clear(GL.COLOR_BUFFER_BIT)
      .enable(GL.BLEND)
      .blendFunc(GL.ONE, GL.ONE)
      .blendEquation(GL.FUNC_ADD)
      .useProgram(renderProgram)
      .bindBuffer(GL.ARRAY_BUFFER, pointsVbo)
      .vertexAttribPointer(rIndex, 1, GL.FLOAT, false, 4, 0)
      .activeTexture(GL.TEXTURE0)
      .bindTexture(GL.TEXTURE_2D, renderTex.tex)
      .drawArrays(GL.POINTS, 0, count)
      .disable(GL.BLEND)
      .finish();

  const cmds = [build(texA, texB, texB), build(texB, texA, texA)];
  const state = {
    doc,
    node,
    cmds: cmds[0],
    frames: cmds,
    phase: 0,
    rc: -1,
    verify() {
      check(state.rc === 0, `gpu-particles-tf webglExec failed (${state.rc})`);
      const err = state.doc.webglGetError(state.node);
      check(err === 0, `gpu-particles-tf gl error 0x${err.toString(16)}`);
      checkVisible(doc, node, 640, 480, "gpu-particles-tf");
      const bg = pixel(doc, node, 2, 2);
      let bright = 0;
      for (let iy = 1; iy <= 6; iy++) {
        for (let ix = 1; ix <= 6; ix++) {
          const p = pixel(
            doc,
            node,
            Math.floor((640 * ix) / 7),
            Math.floor((480 * iy) / 7),
          );
          if (p.length === 4 && sumRgb(p) > sumRgb(bg) + 20) bright++;
        }
      }
      check(bright >= 2, `gpu-particles-tf only ${bright} bright samples`);
    },
  };
  return state;
}

// -- webgl.fluid-advect-pingpong --------------------------------------------------------

const FLUID_QUAD_VS = `#version 300 es
precision highp float;
layout(location = 0) in vec2 aPos;
out vec2 vUv;
void main() {
  vUv = aPos * 0.5 + 0.5;
  gl_Position = vec4(aPos, 0.0, 1.0);
}`;

const FLUID_ADVECT_FS = `#version 300 es
precision highp float;
uniform sampler2D uVelocity;
uniform sampler2D uSource;
uniform float uDt;
in vec2 vUv;
out vec4 fragColor;
void main() {
  vec2 vel = texture(uVelocity, vUv).xy;
  vec2 coord = clamp(vUv - uDt * vel, vec2(0.001), vec2(0.999));
  fragColor = texture(uSource, coord);
}`;

const FLUID_DIV_FS = `#version 300 es
precision highp float;
uniform sampler2D uVelocity;
uniform vec2 uTexel;
in vec2 vUv;
out vec4 fragColor;
void main() {
  float L = texture(uVelocity, vUv - vec2(uTexel.x, 0.0)).x;
  float R = texture(uVelocity, vUv + vec2(uTexel.x, 0.0)).x;
  float B = texture(uVelocity, vUv - vec2(0.0, uTexel.y)).y;
  float T = texture(uVelocity, vUv + vec2(0.0, uTexel.y)).y;
  fragColor = vec4(0.5 * ((R - L) + (T - B)), 0.0, 0.0, 1.0);
}`;

const FLUID_JACOBI_FS = `#version 300 es
precision highp float;
uniform sampler2D uPressure;
uniform sampler2D uDivergence;
uniform vec2 uTexel;
in vec2 vUv;
out vec4 fragColor;
void main() {
  float L = texture(uPressure, vUv - vec2(uTexel.x, 0.0)).x;
  float R = texture(uPressure, vUv + vec2(uTexel.x, 0.0)).x;
  float B = texture(uPressure, vUv - vec2(0.0, uTexel.y)).x;
  float T = texture(uPressure, vUv + vec2(0.0, uTexel.y)).x;
  float div = texture(uDivergence, vUv).x;
  fragColor = vec4((L + R + B + T - div) * 0.25, 0.0, 0.0, 1.0);
}`;

const FLUID_GRAD_FS = `#version 300 es
precision highp float;
uniform sampler2D uVelocity;
uniform sampler2D uPressure;
uniform vec2 uTexel;
uniform float uDamping;
in vec2 vUv;
out vec4 fragColor;
void main() {
  float L = texture(uPressure, vUv - vec2(uTexel.x, 0.0)).x;
  float R = texture(uPressure, vUv + vec2(uTexel.x, 0.0)).x;
  float B = texture(uPressure, vUv - vec2(0.0, uTexel.y)).x;
  float T = texture(uPressure, vUv + vec2(0.0, uTexel.y)).x;
  vec2 grad = 0.5 * vec2(R - L, T - B);
  vec2 vel = texture(uVelocity, vUv).xy - grad;
  vel *= uDamping;
  fragColor = vec4(clamp(vel, vec2(-2.0), vec2(2.0)), 0.0, 1.0);
}`;

const FLUID_DISPLAY_FS = `#version 300 es
precision highp float;
uniform sampler2D uDye;
in vec2 vUv;
out vec4 fragColor;
void main() {
  vec3 c = clamp(texture(uDye, vUv).rgb, 0.0, 1.0);
  c = c * (1.1 - 0.1 * c);
  vec2 q = vUv - 0.5;
  float vig = 1.0 - dot(q, q) * 0.8;
  fragColor = vec4(c * vig, 1.0);
}`;

function fluidAdvectPingpongState() {
  const { doc, node } = glDocument(640, 480, { webgl2: true });
  const advectProgram = glProgram(doc, node, FLUID_QUAD_VS, FLUID_ADVECT_FS);
  const divProgram = glProgram(doc, node, FLUID_QUAD_VS, FLUID_DIV_FS);
  const jacobiProgram = glProgram(doc, node, FLUID_QUAD_VS, FLUID_JACOBI_FS);
  const gradProgram = glProgram(doc, node, FLUID_QUAD_VS, FLUID_GRAD_FS);
  const displayProgram = glProgram(doc, node, FLUID_QUAD_VS, FLUID_DISPLAY_FS);
  const quadVbo = glBuffer(doc, node);

  const w = 160;
  const h = 120;
  const velData = new Float32Array(w * h * 4);
  const dyeData = new Float32Array(w * h * 4);
  for (let y = 0; y < h; y++) {
    const v = (y + 0.5) / h - 0.5;
    for (let x = 0; x < w; x++) {
      const u = (x + 0.5) / w - 0.5;
      const r2 = u * u + v * v;
      const swirl = Math.exp(-r2 * 14.0);
      const o = (y * w + x) * 4;
      velData[o] = -v * swirl * 1.7 + 0.08 * Math.sin(y * 0.2);
      velData[o + 1] = u * swirl * 1.7 + 0.08 * Math.cos(x * 0.17);
      velData[o + 2] = 0;
      velData[o + 3] = 1;

      const g1 = Math.exp(-((u * u + (v - 0.05) * (v - 0.05)) * 38.0));
      const g2 = Math.exp(-(((u + 0.18) * (u + 0.18) + (v + 0.12) * (v + 0.12)) * 65.0));
      const g3 = Math.exp(-(((u - 0.2) * (u - 0.2) + (v - 0.12) * (v - 0.12)) * 85.0));
      dyeData[o] = 0.02 + g1 * 0.1 + g2 * 0.95 + g3 * 0.9;
      dyeData[o + 1] = 0.025 + g1 * 0.68 + g2 * 0.24 + g3 * 0.78;
      dyeData[o + 2] = 0.05 + g1 * 0.9 + g2 * 0.48 + g3 * 0.2;
      dyeData[o + 3] = 1;
    }
  }
  const velA = makeFloatTarget(doc, node, w, h, GL.RGBA16F, floatBytes(velData));
  const velB = makeFloatTarget(doc, node, w, h, GL.RGBA16F, null);
  const divT = makeFloatTarget(doc, node, w, h, GL.RGBA16F, null);
  const pressA = makeFloatTarget(doc, node, w, h, GL.RGBA16F, null);
  const pressB = makeFloatTarget(doc, node, w, h, GL.RGBA16F, null);
  const dyeA = makeFloatTarget(doc, node, w, h, GL.RGBA16F, floatBytes(dyeData));
  const dyeB = makeFloatTarget(doc, node, w, h, GL.RGBA16F, null);

  const qPos = attribLocation(doc, node, advectProgram, "aPos");
  const aVel = uniformLocation(doc, node, advectProgram, "uVelocity");
  const aSrc = uniformLocation(doc, node, advectProgram, "uSource");
  const aDt = uniformLocation(doc, node, advectProgram, "uDt");
  const dVel = uniformLocation(doc, node, divProgram, "uVelocity");
  const dTexel = uniformLocation(doc, node, divProgram, "uTexel");
  const jPress = uniformLocation(doc, node, jacobiProgram, "uPressure");
  const jDiv = uniformLocation(doc, node, jacobiProgram, "uDivergence");
  const jTexel = uniformLocation(doc, node, jacobiProgram, "uTexel");
  const gVel = uniformLocation(doc, node, gradProgram, "uVelocity");
  const gPress = uniformLocation(doc, node, gradProgram, "uPressure");
  const gTexel = uniformLocation(doc, node, gradProgram, "uTexel");
  const gDamp = uniformLocation(doc, node, gradProgram, "uDamping");
  const dispDye = uniformLocation(doc, node, displayProgram, "uDye");

  execChecked(
    doc,
    node,
    cmdBuf()
      .viewport(0, 0, 640, 480)
      .disable(GL.DEPTH_TEST)
      .disable(GL.BLEND)
      .disable(GL.CULL_FACE)
      .disable(GL.STENCIL_TEST)
      .disable(GL.SCISSOR_TEST)
      .depthMask(false)
      .colorMask(true, true, true, true)
      .bindBuffer(GL.ARRAY_BUFFER, quadVbo)
      .bufferData(
        GL.ARRAY_BUFFER,
        floatBytes([-1, -1, 1, -1, -1, 1, 1, -1, 1, 1, -1, 1]),
      )
      .enableVertexAttribArray(qPos)
      .useProgram(advectProgram)
      .uniform1iv(aVel, [0])
      .uniform1iv(aSrc, [1])
      .uniform1fv(aDt, [0.06])
      .useProgram(divProgram)
      .uniform1iv(dVel, [0])
      .uniform2fv(dTexel, [1 / w, 1 / h])
      .useProgram(jacobiProgram)
      .uniform1iv(jPress, [0])
      .uniform1iv(jDiv, [1])
      .uniform2fv(jTexel, [1 / w, 1 / h])
      .useProgram(gradProgram)
      .uniform1iv(gVel, [0])
      .uniform1iv(gPress, [1])
      .uniform2fv(gTexel, [1 / w, 1 / h])
      .uniform1fv(gDamp, [0.998])
      .useProgram(displayProgram)
      .uniform1iv(dispDye, [0])
      .finish(),
  );

  const build = (dyeSrc, dyeDst) =>
    cmdBuf()
      .disable(GL.DEPTH_TEST)
      .disable(GL.BLEND)
      .disable(GL.CULL_FACE)
      .disable(GL.STENCIL_TEST)
      .disable(GL.SCISSOR_TEST)
      .depthMask(false)
      .colorMask(true, true, true, true)
      .bindFramebuffer(GL.FRAMEBUFFER, velB.fbo)
      .viewport(0, 0, w, h)
      .useProgram(advectProgram)
      .bindBuffer(GL.ARRAY_BUFFER, quadVbo)
      .vertexAttribPointer(qPos, 2, GL.FLOAT, false, 8, 0)
      .activeTexture(GL.TEXTURE0)
      .bindTexture(GL.TEXTURE_2D, velA.tex)
      .activeTexture(GL.TEXTURE1)
      .bindTexture(GL.TEXTURE_2D, velA.tex)
      .drawArrays(GL.TRIANGLES, 0, 6)
      .bindFramebuffer(GL.FRAMEBUFFER, divT.fbo)
      .useProgram(divProgram)
      .activeTexture(GL.TEXTURE0)
      .bindTexture(GL.TEXTURE_2D, velB.tex)
      .drawArrays(GL.TRIANGLES, 0, 6)
      .bindFramebuffer(GL.FRAMEBUFFER, pressB.fbo)
      .useProgram(jacobiProgram)
      .activeTexture(GL.TEXTURE0)
      .bindTexture(GL.TEXTURE_2D, pressA.tex)
      .activeTexture(GL.TEXTURE1)
      .bindTexture(GL.TEXTURE_2D, divT.tex)
      .drawArrays(GL.TRIANGLES, 0, 6)
      .bindFramebuffer(GL.FRAMEBUFFER, pressA.fbo)
      .activeTexture(GL.TEXTURE0)
      .bindTexture(GL.TEXTURE_2D, pressB.tex)
      .drawArrays(GL.TRIANGLES, 0, 6)
      .bindFramebuffer(GL.FRAMEBUFFER, pressB.fbo)
      .activeTexture(GL.TEXTURE0)
      .bindTexture(GL.TEXTURE_2D, pressA.tex)
      .drawArrays(GL.TRIANGLES, 0, 6)
      .bindFramebuffer(GL.FRAMEBUFFER, pressA.fbo)
      .activeTexture(GL.TEXTURE0)
      .bindTexture(GL.TEXTURE_2D, pressB.tex)
      .drawArrays(GL.TRIANGLES, 0, 6)
      .bindFramebuffer(GL.FRAMEBUFFER, velA.fbo)
      .useProgram(gradProgram)
      .activeTexture(GL.TEXTURE0)
      .bindTexture(GL.TEXTURE_2D, velB.tex)
      .activeTexture(GL.TEXTURE1)
      .bindTexture(GL.TEXTURE_2D, pressA.tex)
      .drawArrays(GL.TRIANGLES, 0, 6)
      .bindFramebuffer(GL.FRAMEBUFFER, dyeDst.fbo)
      .useProgram(advectProgram)
      .activeTexture(GL.TEXTURE0)
      .bindTexture(GL.TEXTURE_2D, velA.tex)
      .activeTexture(GL.TEXTURE1)
      .bindTexture(GL.TEXTURE_2D, dyeSrc.tex)
      .drawArrays(GL.TRIANGLES, 0, 6)
      .bindFramebuffer(GL.FRAMEBUFFER, 0)
      .viewport(0, 0, 640, 480)
      .clearColor(0.01, 0.015, 0.03, 1)
      .clear(GL.COLOR_BUFFER_BIT)
      .useProgram(displayProgram)
      .activeTexture(GL.TEXTURE0)
      .bindTexture(GL.TEXTURE_2D, dyeDst.tex)
      .drawArrays(GL.TRIANGLES, 0, 6)
      .finish();

  const cmds = [build(dyeA, dyeB), build(dyeB, dyeA)];
  const state = {
    doc,
    node,
    cmds: cmds[0],
    frames: cmds,
    phase: 0,
    rc: -1,
    verify() {
      check(state.rc === 0, `fluid-advect-pingpong webglExec failed (${state.rc})`);
      const err = state.doc.webglGetError(state.node);
      check(err === 0, `fluid-advect-pingpong gl error 0x${err.toString(16)}`);
      checkVisible(doc, node, 640, 480, "fluid-advect-pingpong");
      const bg = pixel(doc, node, 2, 2);
      let bright = 0;
      for (let iy = 2; iy <= 4; iy++) {
        for (let ix = 2; ix <= 4; ix++) {
          const p = pixel(
            doc,
            node,
            Math.floor((640 * ix) / 6),
            Math.floor((480 * iy) / 6),
          );
          if (p.length === 4 && sumRgb(p) > sumRgb(bg) + 30) bright++;
        }
      }
      check(bright >= 2, `fluid-advect-pingpong only ${bright} bright samples`);
    },
  };
  return state;
}

// -- webgl.heatmap-additive -------------------------------------------------------------

const HEAT_SPLAT_VS = `#version 300 es
precision highp float;
layout(location = 0) in vec2 aPos;
layout(location = 1) in vec2 aLocal;
layout(location = 2) in float aWeight;
out vec2 vLocal;
out float vWeight;
void main() {
  vLocal = aLocal;
  vWeight = aWeight;
  gl_Position = vec4(aPos, 0.0, 1.0);
}`;

const HEAT_SPLAT_FS = `#version 300 es
precision highp float;
in vec2 vLocal;
in float vWeight;
out vec4 fragColor;
void main() {
  float r2 = dot(vLocal, vLocal);
  float g = exp(-r2 * 3.0);
  fragColor = vec4(g * vWeight, 0.0, 0.0, 0.0);
}`;

const HEAT_DISPLAY_VS = `#version 300 es
precision highp float;
layout(location = 0) in vec2 aPos;
out vec2 vUv;
void main() {
  vUv = aPos * 0.5 + 0.5;
  gl_Position = vec4(aPos, 0.0, 1.0);
}`;

const HEAT_DISPLAY_FS = `#version 300 es
precision highp float;
in vec2 vUv;
uniform sampler2D uHeat;
uniform sampler2D uLut;
uniform float uScale;
out vec4 fragColor;
void main() {
  float t = clamp(texture(uHeat, vUv).r * uScale, 0.0, 1.0);
  vec3 col = texture(uLut, vec2(t, 0.5)).rgb;
  fragColor = vec4(col, 1.0);
}`;

function heatmapLutTexels() {
  const stops = [
    [0.0, [0.02, 0.03, 0.16]],
    [0.25, [0.0, 0.5, 0.82]],
    [0.5, [0.16, 0.86, 0.62]],
    [0.75, [0.98, 0.85, 0.24]],
    [1.0, [1.0, 0.32, 0.12]],
  ];
  const data = new Uint8Array(256 * 4);
  for (let i = 0; i < 256; i++) {
    const t = i / 255;
    let a = stops[0];
    let b = stops[stops.length - 1];
    for (let s = 0; s < stops.length - 1; s++) {
      if (t >= stops[s][0] && t <= stops[s + 1][0]) {
        a = stops[s];
        b = stops[s + 1];
        break;
      }
    }
    const f = (t - a[0]) / Math.max(1e-6, b[0] - a[0]);
    for (let c = 0; c < 3; c++) {
      data[i * 4 + c] = Math.round((a[1][c] + (b[1][c] - a[1][c]) * f) * 255);
    }
    data[i * 4 + 3] = 255;
  }
  return data;
}

function heatmapAdditiveState() {
  const { doc, node } = glDocument(800, 600, { webgl2: true });
  const splatProgram = glProgram(doc, node, HEAT_SPLAT_VS, HEAT_SPLAT_FS);
  const displayProgram = glProgram(doc, node, HEAT_DISPLAY_VS, HEAT_DISPLAY_FS);
  const heat = makeFloatTarget(doc, node, 400, 300, GL.RGBA16F, null);
  const lutTex = glCreateObj(doc, node, OBJ.TEXTURE, 0);
  const splatVbo = glBuffer(doc, node);
  const quadVbo = glBuffer(doc, node);

  const splatCount = 800;
  const splatData = new Float32Array(splatCount * 6 * 5);
  const corners = [
    [-1, -1],
    [1, -1],
    [1, 1],
    [-1, -1],
    [1, 1],
    [-1, 1],
  ];
  let sv = 0;
  for (let i = 0; i < splatCount; i++) {
    const cx = (hash01(i, 1) * 2 - 1) * 0.92;
    const cy = (hash01(i, 2) * 2 - 1) * 0.9;
    const rPx = 6 + hash01(i, 3) * 9;
    const halfX = rPx / 200;
    const halfY = rPx / 150;
    const weight = 0.25 + hash01(i, 4) * 0.75;
    for (const [lx, ly] of corners) {
      splatData[sv++] = cx + lx * halfX;
      splatData[sv++] = cy + ly * halfY;
      splatData[sv++] = lx;
      splatData[sv++] = ly;
      splatData[sv++] = weight;
    }
  }

  const sPos = attribLocation(doc, node, splatProgram, "aPos");
  const sLocal = attribLocation(doc, node, splatProgram, "aLocal");
  const sWeight = attribLocation(doc, node, splatProgram, "aWeight");
  const dPos = attribLocation(doc, node, displayProgram, "aPos");
  const dHeat = uniformLocation(doc, node, displayProgram, "uHeat");
  const dLut = uniformLocation(doc, node, displayProgram, "uLut");
  const dScale = uniformLocation(doc, node, displayProgram, "uScale");

  execChecked(
    doc,
    node,
    cmdBuf()
      .viewport(0, 0, 800, 600)
      .disable(GL.DEPTH_TEST)
      .disable(GL.BLEND)
      .disable(GL.CULL_FACE)
      .disable(GL.STENCIL_TEST)
      .disable(GL.SCISSOR_TEST)
      .depthMask(false)
      .colorMask(true, true, true, true)
      .activeTexture(GL.TEXTURE1)
      .bindTexture(GL.TEXTURE_2D, lutTex)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MIN_FILTER, GL.LINEAR)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MAG_FILTER, GL.LINEAR)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_S, GL.CLAMP_TO_EDGE)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_T, GL.CLAMP_TO_EDGE)
      .texImage2D(GL.TEXTURE_2D, 0, GL.RGBA8, 256, 1, heatmapLutTexels(), {
        format: GL.RGBA,
        type: GL.UNSIGNED_BYTE,
      })
      .bindBuffer(GL.ARRAY_BUFFER, splatVbo)
      .bufferData(GL.ARRAY_BUFFER, floatBytes(splatData))
      .bindBuffer(GL.ARRAY_BUFFER, quadVbo)
      .bufferData(
        GL.ARRAY_BUFFER,
        floatBytes([-1, -1, 1, -1, -1, 1, 1, -1, 1, 1, -1, 1]),
      )
      .enableVertexAttribArray(sPos)
      .enableVertexAttribArray(sLocal)
      .enableVertexAttribArray(sWeight)
      .enableVertexAttribArray(dPos)
      .useProgram(displayProgram)
      .uniform1iv(dHeat, [0])
      .uniform1iv(dLut, [1])
      .uniform1fv(dScale, [0.35])
      .finish(),
  );

  const cmds = cmdBuf()
    .bindFramebuffer(GL.FRAMEBUFFER, heat.fbo)
    .viewport(0, 0, 400, 300)
    .disable(GL.DEPTH_TEST)
    .disable(GL.CULL_FACE)
    .disable(GL.STENCIL_TEST)
    .disable(GL.SCISSOR_TEST)
    .depthMask(false)
    .colorMask(true, true, true, true)
    .clearColor(0, 0, 0, 0)
    .clear(GL.COLOR_BUFFER_BIT)
    .enable(GL.BLEND)
    .blendFunc(GL.ONE, GL.ONE)
    .blendEquation(GL.FUNC_ADD)
    .useProgram(splatProgram)
    .bindBuffer(GL.ARRAY_BUFFER, splatVbo)
    .vertexAttribPointer(sPos, 2, GL.FLOAT, false, 20, 0)
    .vertexAttribPointer(sLocal, 2, GL.FLOAT, false, 20, 8)
    .vertexAttribPointer(sWeight, 1, GL.FLOAT, false, 20, 16)
    .drawArrays(GL.TRIANGLES, 0, splatCount * 6)
    .disable(GL.BLEND)
    .bindFramebuffer(GL.FRAMEBUFFER, 0)
    .viewport(0, 0, 800, 600)
    .clearColor(0.01, 0.012, 0.025, 1)
    .clear(GL.COLOR_BUFFER_BIT)
    .useProgram(displayProgram)
    .bindBuffer(GL.ARRAY_BUFFER, quadVbo)
    .vertexAttribPointer(dPos, 2, GL.FLOAT, false, 8, 0)
    .activeTexture(GL.TEXTURE0)
    .bindTexture(GL.TEXTURE_2D, heat.tex)
    .activeTexture(GL.TEXTURE1)
    .bindTexture(GL.TEXTURE_2D, lutTex)
    .drawArrays(GL.TRIANGLES, 0, 6)
    .finish();

  return glState("heatmap-additive", doc, node, cmds, (d, n) => {
    checkVisible(d, n, 800, 600, "heatmap-additive");
    const center = pixel(d, n, 400, 300);
    const bg = pixel(d, n, 2, 2);
    check(center.length === 4 && center[3] === 255, "heatmap-additive alpha");
    check(!samePixel(center, bg), "heatmap-additive matches background");
  });
}

// -- webgl.vector-stencil-cover ---------------------------------------------------------

const STENCIL_VS = `#version 300 es
precision highp float;
layout(location = 0) in vec2 aPos;
void main() {
  gl_Position = vec4(aPos, 0.0, 1.0);
}`;

const STENCIL_FS = `#version 300 es
precision highp float;
out vec4 fragColor;
void main() {
  fragColor = vec4(0.0, 0.0, 0.0, 0.0);
}`;

const STENCIL_FILL_VS = `#version 300 es
precision highp float;
layout(location = 0) in vec2 aPos;
layout(location = 1) in vec2 aLocal;
out vec2 vLocal;
void main() {
  vLocal = aLocal;
  gl_Position = vec4(aPos, 0.0, 1.0);
}`;

const STENCIL_FILL_FS = `#version 300 es
precision highp float;
in vec2 vLocal;
uniform vec3 uColorA;
uniform vec3 uColorB;
out vec4 fragColor;
void main() {
  vec3 col = mix(uColorA, uColorB, vLocal.y);
  col += vec3(0.06) * sin(vLocal.x * 18.0);
  fragColor = vec4(clamp(col, 0.0, 1.0), 1.0);
}`;

function vectorStencilCoverState() {
  const { doc, node } = glDocument(800, 600, { webgl2: true, stencil: true });
  const stencilProgram = glProgram(doc, node, STENCIL_VS, STENCIL_FS);
  const fillProgram = glProgram(doc, node, STENCIL_FILL_VS, STENCIL_FILL_FS);
  const fanVbo = glBuffer(doc, node);
  const coverVbo = glBuffer(doc, node);

  const pathCount = 8;
  const pointsPerStar = 16;
  const fanVerts = [];
  const coverVerts = [];
  const paths = [];
  const palette = [
    [[0.9, 0.25, 0.3], [1.0, 0.7, 0.3]],
    [[0.2, 0.7, 0.85], [0.2, 0.95, 0.65]],
    [[0.65, 0.35, 0.95], [0.95, 0.4, 0.8]],
    [[0.95, 0.75, 0.25], [0.95, 0.45, 0.2]],
    [[0.3, 0.55, 0.98], [0.4, 0.9, 0.95]],
    [[0.85, 0.3, 0.55], [1.0, 0.65, 0.75]],
    [[0.35, 0.85, 0.4], [0.8, 0.95, 0.35]],
    [[0.6, 0.6, 0.95], [0.95, 0.85, 0.95]],
  ];
  for (let p = 0; p < pathCount; p++) {
    const col = p % 4;
    const row = Math.floor(p / 4);
    const cx = -0.66 + col * 0.44;
    const cy = row === 0 ? 0.34 : -0.34;
    const rx = 0.165;
    const ry = 0.22;
    const reverse = p % 2 === 1;
    const star = [];
    for (let k = 0; k < pointsPerStar; k++) {
      const angle = (k * Math.PI * 2) / pointsPerStar + p * 0.19;
      const r = k % 2 === 0 ? 1.0 : 0.45;
      star.push([cx + Math.cos(angle) * rx * r, cy + Math.sin(angle) * ry * r]);
    }
    if (reverse) star.reverse();
    const fanStart = fanVerts.length / 2;
    fanVerts.push(cx, cy);
    for (const [x, y] of star) fanVerts.push(x, y);
    fanVerts.push(star[0][0], star[0][1]);
    const fanCount = pointsPerStar + 2;

    const bx = rx * 1.04;
    const by = ry * 1.04;
    const coverStart = coverVerts.length / 4;
    const corners = [
      [-1, -1],
      [1, -1],
      [1, 1],
      [-1, -1],
      [1, 1],
      [-1, 1],
    ];
    for (const [lx, ly] of corners) {
      coverVerts.push(cx + lx * bx, cy + ly * by, lx * 0.5 + 0.5, ly * 0.5 + 0.5);
    }
    paths.push({
      fanStart,
      fanCount,
      coverStart,
      colorA: palette[p][0],
      colorB: palette[p][1],
      center: [cx, cy],
      notch: [
        cx + Math.cos(Math.PI / pointsPerStar + p * 0.19) * rx * 0.85,
        cy + Math.sin(Math.PI / pointsPerStar + p * 0.19) * ry * 0.85,
      ],
    });
  }

  const sPos = attribLocation(doc, node, stencilProgram, "aPos");
  const fPos = attribLocation(doc, node, fillProgram, "aPos");
  const fLocal = attribLocation(doc, node, fillProgram, "aLocal");
  const fColorA = uniformLocation(doc, node, fillProgram, "uColorA");
  const fColorB = uniformLocation(doc, node, fillProgram, "uColorB");

  execChecked(
    doc,
    node,
    cmdBuf()
      .viewport(0, 0, 800, 600)
      .disable(GL.DEPTH_TEST)
      .disable(GL.BLEND)
      .disable(GL.CULL_FACE)
      .disable(GL.SCISSOR_TEST)
      .depthMask(false)
      .colorMask(true, true, true, true)
      .bindBuffer(GL.ARRAY_BUFFER, fanVbo)
      .bufferData(GL.ARRAY_BUFFER, floatBytes(fanVerts))
      .bindBuffer(GL.ARRAY_BUFFER, coverVbo)
      .bufferData(GL.ARRAY_BUFFER, floatBytes(coverVerts))
      .enableVertexAttribArray(sPos)
      .enableVertexAttribArray(fPos)
      .enableVertexAttribArray(fLocal)
      .vertexAttribPointer(fLocal, 2, GL.FLOAT, false, 16, 8)
      .finish(),
  );

  const cmds = cmdBuf()
    .bindFramebuffer(GL.FRAMEBUFFER, 0)
    .viewport(0, 0, 800, 600)
    .disable(GL.DEPTH_TEST)
    .disable(GL.BLEND)
    .disable(GL.CULL_FACE)
    .disable(GL.SCISSOR_TEST)
    .depthMask(false)
    .colorMask(true, true, true, true)
    .clearColor(0.04, 0.05, 0.08, 1)
    .clearStencil(0)
    .clear(GL.COLOR_BUFFER_BIT | GL.STENCIL_BUFFER_BIT)
    .enable(GL.STENCIL_TEST);
  for (const path of paths) {
    cmds
      .colorMask(false, false, false, false)
      .stencilMask(0xff)
      .clearStencil(0)
      .clear(GL.STENCIL_BUFFER_BIT)
      .stencilFunc(GL.ALWAYS, 0, 0xff)
      .stencilMask(0xff);
    extStencilOpSeparate(cmds, FRONT, GL.KEEP, GL.KEEP, INCR_WRAP);
    extStencilOpSeparate(cmds, BACK, GL.KEEP, GL.KEEP, DECR_WRAP);
    cmds
      .useProgram(stencilProgram)
      .bindBuffer(GL.ARRAY_BUFFER, fanVbo)
      .vertexAttribPointer(sPos, 2, GL.FLOAT, false, 8, 0)
      .drawArrays(TRIANGLE_FAN, path.fanStart, path.fanCount)
      .colorMask(true, true, true, true)
      .stencilFunc(NOTEQUAL, 0, 0xff)
      .stencilOp(GL.KEEP, GL.KEEP, GL.KEEP)
      .stencilMask(0x00)
      .useProgram(fillProgram)
      .bindBuffer(GL.ARRAY_BUFFER, coverVbo)
      .vertexAttribPointer(fPos, 2, GL.FLOAT, false, 16, 0)
      .vertexAttribPointer(fLocal, 2, GL.FLOAT, false, 16, 8)
      .uniform3fv(fColorA, path.colorA)
      .uniform3fv(fColorB, path.colorB)
      .drawArrays(GL.TRIANGLES, path.coverStart, 6);
  }
  const finished = cmds
    .disable(GL.STENCIL_TEST)
    .stencilMask(0xff)
    .colorMask(true, true, true, true)
    .finish();

  return glState("vector-stencil-cover", doc, node, finished, (d, n) => {
    const bg = pixel(d, n, 2, 2);
    let filled = 0;
    for (const path of paths) {
      const [cx, cy] = path.center;
      const cpx = Math.round((cx * 0.5 + 0.5) * 800);
      const cpy = Math.round((cy * 0.5 + 0.5) * 600);
      const center = pixel(d, n, cpx, cpy);
      check(center.length === 4 && center[3] === 255, "vector-stencil-cover alpha");
      if (!samePixel(center, bg)) filled++;
      const [nx, ny] = path.notch;
      const npx = Math.round((nx * 0.5 + 0.5) * 800);
      const npy = Math.round((ny * 0.5 + 0.5) * 600);
      const notch = pixel(d, n, npx, npy);
      check(samePixel(notch, bg), `vector-stencil-cover notch not bg at ${npx},${npy}`);
    }
    check(filled === paths.length, `vector-stencil-cover filled ${filled}/${paths.length}`);
    checkVisible(d, n, 800, 600, "vector-stencil-cover");
  });
}

// -- webgl.canvas2d-blend-modes ---------------------------------------------------------

const BLEND_VS = `#version 300 es
precision highp float;
layout(location = 0) in vec2 aPos;
layout(location = 1) in vec2 aUv;
layout(location = 2) in vec4 aColor;
out vec2 vUv;
out vec4 vColor;
void main() {
  vUv = aUv;
  vColor = aColor;
  gl_Position = vec4(aPos, 0.0, 1.0);
}`;

const BLEND_FS = `#version 300 es
precision highp float;
in vec2 vUv;
in vec4 vColor;
uniform sampler2D uTex;
out vec4 fragColor;
void main() {
  vec4 t = texture(uTex, vUv);
  fragColor = vec4(t.rgb * vColor.rgb, t.a * vColor.a);
}`;

function blendPatternTexels() {
  const size = 64;
  const data = new Uint8Array(size * size * 4);
  for (let y = 0; y < size; y++) {
    for (let x = 0; x < size; x++) {
      const u = (x + 0.5) / size;
      const v = (y + 0.5) / size;
      const o = (y * size + x) * 4;
      const stripe = (x + y) % 16 < 8 ? 1.0 : 0.72;
      data[o] = Math.round(255 * (0.35 + 0.65 * (0.5 + 0.5 * Math.sin(u * 12.0 + v * 4.0))) * stripe);
      data[o + 1] = Math.round(255 * (0.3 + 0.7 * (0.5 + 0.5 * Math.cos(v * 10.0 - u * 3.0))) * stripe);
      data[o + 2] = Math.round(255 * (0.35 + 0.65 * (0.5 + 0.5 * Math.sin((u + v) * 16.0))) * stripe);
      data[o + 3] = Math.round(255 * (0.65 + 0.35 * (0.5 + 0.5 * Math.sin(u * 9.0 + v * 11.0))));
    }
  }
  return data;
}

function setBlendMode(cmds, mode) {
  if (mode === 0) {
    extBlendEquationSeparate(cmds, GL.FUNC_ADD, GL.FUNC_ADD);
    extBlendFuncSeparate(cmds, GL.SRC_ALPHA, GL.ONE_MINUS_SRC_ALPHA, GL.ONE, GL.ONE_MINUS_SRC_ALPHA);
  } else if (mode === 1) {
    extBlendEquationSeparate(cmds, FUNC_SUBTRACT, GL.FUNC_ADD);
    extBlendFuncSeparate(cmds, GL.ONE, GL.ONE, GL.ONE, GL.ONE);
  } else if (mode === 2) {
    extBlendEquationSeparate(cmds, FUNC_REVERSE_SUBTRACT, GL.FUNC_ADD);
    extBlendFuncSeparate(cmds, GL.ONE, GL.ONE, GL.ONE, GL.ONE);
  } else if (mode === 3) {
    extBlendEquationSeparate(cmds, MIN, MIN);
    extBlendFuncSeparate(cmds, GL.ONE, GL.ONE, GL.ONE, GL.ONE);
  } else if (mode === 4) {
    extBlendEquationSeparate(cmds, MAX, MAX);
    extBlendFuncSeparate(cmds, GL.ONE, GL.ONE, GL.ONE, GL.ONE);
  } else if (mode === 5) {
    extBlendColor(cmds, 0.65, 0.35, 0.85, 0.55);
    extBlendEquationSeparate(cmds, GL.FUNC_ADD, GL.FUNC_ADD);
    extBlendFuncSeparate(
      cmds,
      CONSTANT_ALPHA,
      ONE_MINUS_CONSTANT_ALPHA,
      CONSTANT_ALPHA,
      ONE_MINUS_CONSTANT_ALPHA,
    );
  } else if (mode === 6) {
    extBlendEquationSeparate(cmds, GL.FUNC_ADD, FUNC_SUBTRACT);
    extBlendFuncSeparate(
      cmds,
      SRC_COLOR,
      ONE_MINUS_SRC_COLOR,
      GL.ONE,
      GL.ONE_MINUS_SRC_ALPHA,
    );
  } else {
    extBlendColor(cmds, 0.3, 0.7, 0.5, 0.4);
    extBlendEquationSeparate(cmds, GL.FUNC_ADD, FUNC_REVERSE_SUBTRACT);
    extBlendFuncSeparate(
      cmds,
      CONSTANT_COLOR,
      GL.ONE,
      GL.ONE,
      ONE_MINUS_CONSTANT_ALPHA,
    );
  }
}

function canvas2dBlendModesState() {
  const { doc, node } = glDocument(640, 480, { webgl2: true });
  const program = glProgram(doc, node, BLEND_VS, BLEND_FS);
  const tex = glCreateObj(doc, node, OBJ.TEXTURE, 0);
  const vbo = glBuffer(doc, node);

  const quadCount = 30;
  const verts = new Float32Array(quadCount * 6 * 8);
  const corners = [
    [-1, -1],
    [1, -1],
    [1, 1],
    [-1, -1],
    [1, 1],
    [-1, 1],
  ];
  let v = 0;
  for (let i = 0; i < quadCount; i++) {
    const angle = i * 0.9;
    const cx = Math.cos(angle) * 0.13 + (hash01(i, 1) - 0.5) * 0.09;
    const cy = Math.sin(angle * 1.3) * 0.1 + (hash01(i, 2) - 0.5) * 0.07;
    const halfW = 0.13 + hash01(i, 3) * 0.05;
    const halfH = 0.095 + hash01(i, 4) * 0.045;
    const hue = hash01(i, 5);
    const r = 0.25 + 0.75 * Math.abs(Math.sin(hue * 6.2831));
    const g = 0.25 + 0.75 * Math.abs(Math.sin(hue * 6.2831 + 2.094));
    const b = 0.25 + 0.75 * Math.abs(Math.sin(hue * 6.2831 + 4.188));
    const a = 0.65 + 0.35 * hash01(i, 6);
    for (const [lx, ly] of corners) {
      verts[v++] = cx + lx * halfW;
      verts[v++] = cy + ly * halfH;
      verts[v++] = lx * 0.5 + 0.5;
      verts[v++] = ly * 0.5 + 0.5;
      verts[v++] = r;
      verts[v++] = g;
      verts[v++] = b;
      verts[v++] = a;
    }
  }

  const aPos = attribLocation(doc, node, program, "aPos");
  const aUv = attribLocation(doc, node, program, "aUv");
  const aColor = attribLocation(doc, node, program, "aColor");
  const uTex = uniformLocation(doc, node, program, "uTex");

  execChecked(
    doc,
    node,
    cmdBuf()
      .viewport(0, 0, 640, 480)
      .disable(GL.DEPTH_TEST)
      .disable(GL.BLEND)
      .disable(GL.CULL_FACE)
      .disable(GL.STENCIL_TEST)
      .disable(GL.SCISSOR_TEST)
      .depthMask(false)
      .colorMask(true, true, true, true)
      .activeTexture(GL.TEXTURE0)
      .bindTexture(GL.TEXTURE_2D, tex)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MIN_FILTER, GL.LINEAR)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MAG_FILTER, GL.LINEAR)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_S, GL.CLAMP_TO_EDGE)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_T, GL.CLAMP_TO_EDGE)
      .texImage2D(GL.TEXTURE_2D, 0, GL.RGBA8, 64, 64, blendPatternTexels(), {
        format: GL.RGBA,
        type: GL.UNSIGNED_BYTE,
      })
      .bindBuffer(GL.ARRAY_BUFFER, vbo)
      .bufferData(GL.ARRAY_BUFFER, floatBytes(verts))
      .enableVertexAttribArray(aPos)
      .enableVertexAttribArray(aUv)
      .enableVertexAttribArray(aColor)
      .useProgram(program)
      .uniform1iv(uTex, [0])
      .finish(),
  );

  const cmds = cmdBuf()
    .bindFramebuffer(GL.FRAMEBUFFER, 0)
    .viewport(0, 0, 640, 480)
    .disable(GL.DEPTH_TEST)
    .disable(GL.CULL_FACE)
    .disable(GL.STENCIL_TEST)
    .disable(GL.SCISSOR_TEST)
    .depthMask(false)
    .colorMask(true, true, true, true)
    .clearColor(0.08, 0.08, 0.12, 1)
    .clear(GL.COLOR_BUFFER_BIT)
    .enable(GL.BLEND)
    .blendEquation(GL.FUNC_ADD)
    .blendFunc(GL.ONE, GL.ZERO)
    .useProgram(program)
    .bindBuffer(GL.ARRAY_BUFFER, vbo)
    .vertexAttribPointer(aPos, 2, GL.FLOAT, false, 32, 0)
    .vertexAttribPointer(aUv, 2, GL.FLOAT, false, 32, 8)
    .vertexAttribPointer(aColor, 4, GL.FLOAT, false, 32, 16)
    .activeTexture(GL.TEXTURE0)
    .bindTexture(GL.TEXTURE_2D, tex);
  for (let i = 0; i < quadCount; i++) {
    setBlendMode(cmds, i % 8);
    cmds.drawArrays(GL.TRIANGLES, i * 6, 6);
  }
  const finished = cmds.disable(GL.BLEND).finish();

  return glState("canvas2d-blend-modes", doc, node, finished, (d, n) => {
    checkVisible(d, n, 640, 480, "canvas2d-blend-modes");
    const center = pixel(d, n, 320, 240);
    const bg = pixel(d, n, 2, 2);
    check(center.length === 4, "canvas2d-blend-modes readPixels");
    check(!samePixel(center, bg), "canvas2d-blend-modes matches background");
  });
}

// -- webgl.tile-atlas-repeat ------------------------------------------------------------

const ATLAS_VS = `#version 300 es
precision highp float;
layout(location = 0) in vec2 aPos;
out vec2 vUv;
void main() {
  vUv = aPos * 0.5 + 0.5;
  gl_Position = vec4(aPos, 0.0, 1.0);
}`;

const ATLAS_FS = `#version 300 es
precision highp float;
in vec2 vUv;
uniform sampler2D uAtlas;
uniform vec2 uTiles;
out vec4 fragColor;
void main() {
  vec2 scaled = vUv * uTiles;
  vec2 cell = floor(scaled);
  vec2 f = fract(scaled);
  vec2 tile = mod(cell, vec2(4.0));
  vec2 local = clamp(f, 0.02, 0.98);
  vec2 atlasUv = (tile + local) * 0.25;
  vec2 gx = dFdx(scaled) * 0.25;
  vec2 gy = dFdy(scaled) * 0.25;
  vec3 c = textureGrad(uAtlas, atlasUv, gx, gy).rgb;
  float edge = smoothstep(0.0, 0.045, f.x)
             * smoothstep(0.0, 0.045, f.y)
             * smoothstep(0.0, 0.045, 1.0 - f.x)
             * smoothstep(0.0, 0.045, 1.0 - f.y);
  vec3 tint = mix(vec3(0.82, 0.86, 0.9), vec3(1.05, 1.0, 0.92), mod(cell.x + cell.y, 2.0));
  fragColor = vec4(c * tint * (0.72 + 0.28 * edge), 1.0);
}`;

function tileAtlasTexels() {
  const size = 256;
  const cell = 64;
  const data = new Uint8Array(size * size * 4);
  const palette = [
    [0.95, 0.3, 0.25],
    [0.95, 0.65, 0.2],
    [0.9, 0.88, 0.25],
    [0.35, 0.85, 0.35],
    [0.2, 0.75, 0.8],
    [0.25, 0.45, 0.95],
    [0.65, 0.3, 0.95],
    [0.9, 0.3, 0.75],
  ];
  for (let ty = 0; ty < 4; ty++) {
    for (let tx = 0; tx < 4; tx++) {
      const idx = ty * 4 + tx;
      const base = palette[idx % palette.length];
      for (let y = 0; y < cell; y++) {
        const v = (y + 0.5) / cell;
        for (let x = 0; x < cell; x++) {
          const u = (x + 0.5) / cell;
          const wave = 0.5 + 0.5 * Math.sin((x * 0.62 + y * 0.78) + idx * 1.7);
          const ring = 0.5 + 0.5 * Math.cos(Math.hypot(u - 0.5, v - 0.5) * 34.0 + idx);
          const checker = ((Math.floor(x / 8) + Math.floor(y / 8)) & 1) === 0 ? 0.82 : 1.0;
          const border = x < 3 || y < 3 || x >= cell - 3 || y >= cell - 3 ? 0.45 : 1.0;
          const shade = (0.45 + 0.55 * wave) * (0.7 + 0.3 * ring) * checker * border;
          const o = ((ty * cell + y) * size + tx * cell + x) * 4;
          data[o] = Math.round(255 * Math.min(1, base[0] * shade + 0.12 * ring));
          data[o + 1] = Math.round(255 * Math.min(1, base[1] * shade + 0.1 * wave));
          data[o + 2] = Math.round(255 * Math.min(1, base[2] * shade + 0.14 * ring));
          data[o + 3] = 255;
        }
      }
    }
  }
  return data;
}

function tileAtlasRepeatState() {
  const { doc, node } = glDocument(640, 480, { webgl2: true });
  const program = glProgram(doc, node, ATLAS_VS, ATLAS_FS);
  const atlasTex = glCreateObj(doc, node, OBJ.TEXTURE, 0);
  const quadVbo = glBuffer(doc, node);
  const aPos = attribLocation(doc, node, program, "aPos");
  const uAtlas = uniformLocation(doc, node, program, "uAtlas");
  const uTiles = uniformLocation(doc, node, program, "uTiles");

  execChecked(
    doc,
    node,
    cmdBuf()
      .viewport(0, 0, 640, 480)
      .disable(GL.DEPTH_TEST)
      .disable(GL.BLEND)
      .disable(GL.CULL_FACE)
      .disable(GL.STENCIL_TEST)
      .disable(GL.SCISSOR_TEST)
      .depthMask(false)
      .colorMask(true, true, true, true)
      .activeTexture(GL.TEXTURE0)
      .bindTexture(GL.TEXTURE_2D, atlasTex)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MIN_FILTER, GL.LINEAR_MIPMAP_LINEAR)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MAG_FILTER, GL.LINEAR)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_S, GL.CLAMP_TO_EDGE)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_T, GL.CLAMP_TO_EDGE)
      .texImage2D(GL.TEXTURE_2D, 0, GL.RGBA8, 256, 256, tileAtlasTexels(), {
        format: GL.RGBA,
        type: GL.UNSIGNED_BYTE,
      })
      .generateMipmap(GL.TEXTURE_2D)
      .bindBuffer(GL.ARRAY_BUFFER, quadVbo)
      .bufferData(
        GL.ARRAY_BUFFER,
        floatBytes([-1, -1, 1, -1, -1, 1, 1, -1, 1, 1, -1, 1]),
      )
      .enableVertexAttribArray(aPos)
      .useProgram(program)
      .uniform1iv(uAtlas, [0])
      .uniform2fv(uTiles, [12, 9])
      .finish(),
  );

  const cmds = cmdBuf()
    .bindFramebuffer(GL.FRAMEBUFFER, 0)
    .viewport(0, 0, 640, 480)
    .disable(GL.DEPTH_TEST)
    .disable(GL.BLEND)
    .disable(GL.CULL_FACE)
    .disable(GL.STENCIL_TEST)
    .disable(GL.SCISSOR_TEST)
    .depthMask(false)
    .colorMask(true, true, true, true)
    .clearColor(0.03, 0.035, 0.05, 1)
    .clear(GL.COLOR_BUFFER_BIT)
    .useProgram(program)
    .bindBuffer(GL.ARRAY_BUFFER, quadVbo)
    .vertexAttribPointer(aPos, 2, GL.FLOAT, false, 8, 0)
    .activeTexture(GL.TEXTURE0)
    .bindTexture(GL.TEXTURE_2D, atlasTex)
    .uniform2fv(uTiles, [12, 9])
    .drawArrays(GL.TRIANGLES, 0, 6)
    .finish();

  return glState("tile-atlas-repeat", doc, node, cmds, (d, n) => {
    checkVisible(d, n, 640, 480, "tile-atlas-repeat");
    const center = pixel(d, n, 320, 240);
    const bg = pixel(d, n, 2, 2);
    check(center.length === 4 && center[3] === 255, "tile-atlas-repeat alpha");
    check(!samePixel(center, bg), "tile-atlas-repeat matches background");
  });
}

// -- webgl.data-texfetch-vis ------------------------------------------------------------

const DATA_VS = `#version 300 es
precision highp float;
precision highp int;
layout(location = 0) in vec2 aGrid;
uniform sampler2D uHeight;
uniform mat4 uMvp;
out vec2 vCell;
out float vHeight;
void main() {
  ivec2 hs = textureSize(uHeight, 0);
  vec2 dims = vec2(float(hs.x), float(hs.y));
  vec2 maxCell = vec2(float(hs.x - 1), float(hs.y - 1));
  ivec2 cell = ivec2(clamp(aGrid * dims, vec2(0.0), maxCell));
  float h = texelFetch(uHeight, cell, 0).r;
  vec3 p = vec3(aGrid.x * 2.0 - 1.0, h * 0.55 - 0.25, aGrid.y * 2.0 - 1.0);
  vCell = aGrid * dims;
  vHeight = h;
  gl_Position = uMvp * vec4(p, 1.0);
}`;

const DATA_FS = `#version 300 es
precision highp float;
precision highp int;
uniform sampler2D uFlow;
uniform highp isampler2D uField;
uniform highp usampler2D uMask;
uniform float uTime;
in vec2 vCell;
in float vHeight;
out vec4 fragColor;
void main() {
  ivec2 fs = textureSize(uFlow, 0);
  ivec2 fls = textureSize(uField, 0);
  ivec2 mss = textureSize(uMask, 0);
  ivec2 c = ivec2(clamp(vCell, vec2(0.0), vec2(float(fs.x - 1), float(fs.y - 1))));
  ivec2 cf = ivec2(clamp(vCell, vec2(0.0), vec2(float(fls.x - 1), float(fls.y - 1))));
  ivec2 cm = ivec2(clamp(vCell, vec2(0.0), vec2(float(mss.x - 1), float(mss.y - 1))));
  vec2 flow = texelFetch(uFlow, c, 0).rg;
  ivec4 field = texelFetch(uField, cf, 0);
  uvec4 mask = texelFetch(uMask, cm, 0);
  vec3 col = vec3(0.5 + 0.5 * flow.x, 0.5 + 0.5 * flow.y, clamp(vHeight, 0.0, 1.0));
  float warm = clamp(float(field.x) * 0.012 + float(field.y) * 0.004, 0.0, 1.0);
  col = mix(col, vec3(0.96, 0.56, 0.18), warm * 0.55);
  col *= 0.35 + 0.65 * (float(mask.r) / 255.0);
  col += 0.1 * sin(float(field.z) * 0.2 + uTime);
  vec2 g = abs(fract(vCell) - 0.5);
  float line = smoothstep(0.46, 0.5, max(g.x, g.y));
  col = mix(col, vec3(0.9, 0.95, 1.0), line * 0.22);
  fragColor = vec4(clamp(col, 0.0, 1.0), 1.0);
}`;

function dataTexfetchVisState() {
  const { doc, node } = glDocument(640, 480, { webgl2: true });
  const program = glProgram(doc, node, DATA_VS, DATA_FS);
  const mesh = planeGridGeometry(64, 48);
  const vbo = glBuffer(doc, node);
  const ibo = glBuffer(doc, node);
  const heightTex = glCreateObj(doc, node, OBJ.TEXTURE, 0);
  const flowTex = glCreateObj(doc, node, OBJ.TEXTURE, 0);
  const fieldTex = glCreateObj(doc, node, OBJ.TEXTURE, 0);
  const maskTex = glCreateObj(doc, node, OBJ.TEXTURE, 0);

  const w = 64;
  const h = 48;
  const heightData = new Float32Array(w * h);
  const flowData = new Float32Array(w * h * 2);
  const fieldData = new Int32Array(w * h * 4);
  const maskData = new Uint8Array(w * h * 4);
  for (let y = 0; y < h; y++) {
    const v = y / (h - 1);
    for (let x = 0; x < w; x++) {
      const u = x / (w - 1);
      const i = y * w + x;
      heightData[i] =
        0.5 +
        0.3 * Math.sin(u * 9.0 + 0.4) * Math.cos(v * 7.0) +
        0.16 * Math.sin((u + v) * 13.0);
      flowData[i * 2] = Math.cos(u * 11.0 + v * 4.0) * 0.85;
      flowData[i * 2 + 1] = Math.sin(v * 12.0 - u * 3.0) * 0.85;
      fieldData[i * 4] = Math.round(Math.sin(u * 14.0 + v * 5.0) * 100);
      fieldData[i * 4 + 1] = Math.round(Math.cos(v * 13.0 - u * 2.0) * 90);
      fieldData[i * 4 + 2] = (x * 3 + y * 5) % 128;
      fieldData[i * 4 + 3] = 255;
      maskData[i * 4] = Math.round(150 + 100 * Math.sin(u * 8.0 + v * 6.0));
      maskData[i * 4 + 1] = Math.round(255 * u);
      maskData[i * 4 + 2] = Math.round(255 * v);
      maskData[i * 4 + 3] = 255;
    }
  }

  const aGrid = attribLocation(doc, node, program, "aGrid");
  const uHeight = uniformLocation(doc, node, program, "uHeight");
  const uFlow = uniformLocation(doc, node, program, "uFlow");
  const uField = uniformLocation(doc, node, program, "uField");
  const uMask = uniformLocation(doc, node, program, "uMask");
  const uMvp = uniformLocation(doc, node, program, "uMvp");
  const uTime = uniformLocation(doc, node, program, "uTime");

  const mvp = multiplyMat4(
    perspective(Math.PI / 4, 640 / 480, 0.1, 100),
    multiplyMat4(
      translation(0, -0.05, -3.2),
      multiplyMat4(rotationX(0.85), rotationY(0.35)),
    ),
  );

  const texParams = (cmds, target, tex) =>
    cmds
      .activeTexture(target)
      .bindTexture(GL.TEXTURE_2D, tex)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MIN_FILTER, GL.NEAREST)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MAG_FILTER, GL.NEAREST)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_S, GL.CLAMP_TO_EDGE)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_T, GL.CLAMP_TO_EDGE);

  const setup = cmdBuf()
    .viewport(0, 0, 640, 480)
    .disable(GL.DEPTH_TEST)
    .disable(GL.BLEND)
    .disable(GL.CULL_FACE)
    .disable(GL.STENCIL_TEST)
    .disable(GL.SCISSOR_TEST)
    .depthMask(false)
    .colorMask(true, true, true, true);
  texParams(setup, GL.TEXTURE0, heightTex).texImage2D(
    GL.TEXTURE_2D,
    0,
    R32F,
    w,
    h,
    floatBytes(heightData),
    { format: RED, type: GL.FLOAT },
  );
  texParams(setup, GL.TEXTURE1, flowTex).texImage2D(
    GL.TEXTURE_2D,
    0,
    RG32F,
    w,
    h,
    floatBytes(flowData),
    { format: RG, type: GL.FLOAT },
  );
  texParams(setup, GL.TEXTURE2, fieldTex).texImage2D(
    GL.TEXTURE_2D,
    0,
    RGBA32I,
    w,
    h,
    new Uint8Array(fieldData.buffer),
    { format: RGBA_INTEGER, type: INT },
  );
  texParams(setup, TEXTURE3, maskTex).texImage2D(
    GL.TEXTURE_2D,
    0,
    RGBA8UI,
    w,
    h,
    maskData,
    { format: RGBA_INTEGER, type: GL.UNSIGNED_BYTE },
  );
  setup
    .bindBuffer(GL.ARRAY_BUFFER, vbo)
    .bufferData(GL.ARRAY_BUFFER, mesh.vertexBytes)
    .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, ibo)
    .bufferData(GL.ELEMENT_ARRAY_BUFFER, mesh.indexBytes)
    .enableVertexAttribArray(aGrid)
    .useProgram(program)
    .uniform1iv(uHeight, [0])
    .uniform1iv(uFlow, [1])
    .uniform1iv(uField, [2])
    .uniform1iv(uMask, [3])
    .uniformMatrix4fv(uMvp, false, mvp)
    .uniform1fv(uTime, [0.7]);
  execChecked(doc, node, setup.finish());

  const cmds = cmdBuf()
    .bindFramebuffer(GL.FRAMEBUFFER, 0)
    .viewport(0, 0, 640, 480)
    .disable(GL.DEPTH_TEST)
    .disable(GL.BLEND)
    .disable(GL.CULL_FACE)
    .disable(GL.STENCIL_TEST)
    .disable(GL.SCISSOR_TEST)
    .depthMask(false)
    .colorMask(true, true, true, true)
    .clearColor(0.02, 0.025, 0.04, 1)
    .clear(GL.COLOR_BUFFER_BIT)
    .useProgram(program)
    .bindBuffer(GL.ARRAY_BUFFER, vbo)
    .vertexAttribPointer(aGrid, 2, GL.FLOAT, false, 20, 12)
    .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, ibo)
    .activeTexture(GL.TEXTURE0)
    .bindTexture(GL.TEXTURE_2D, heightTex)
    .activeTexture(GL.TEXTURE1)
    .bindTexture(GL.TEXTURE_2D, flowTex)
    .activeTexture(GL.TEXTURE2)
    .bindTexture(GL.TEXTURE_2D, fieldTex)
    .activeTexture(TEXTURE3)
    .bindTexture(GL.TEXTURE_2D, maskTex)
    .drawElements(GL.TRIANGLES, mesh.indexCount, GL.UNSIGNED_SHORT, 0)
    .finish();

  return glState("data-texfetch-vis", doc, node, cmds, (d, n) => {
    checkVisible(d, n, 640, 480, "data-texfetch-vis");
    const center = pixel(d, n, 320, 240);
    const bg = pixel(d, n, 2, 2);
    check(center.length === 4 && center[3] === 255, "data-texfetch-vis alpha");
    check(!samePixel(center, bg), "data-texfetch-vis matches background");
  });
}

// -- webgl.depth-prepass-zequal ---------------------------------------------------------

const PREPASS_DEPTH_VS = `#version 300 es
precision highp float;
layout(location = 0) in vec3 aPos;
layout(location = 2) in mat4 instanceMatrix;
uniform mat4 uViewProj;
void main() {
  gl_Position = uViewProj * instanceMatrix * vec4(aPos, 1.0);
}`;

const PREPASS_DEPTH_FS = `#version 300 es
precision highp float;
out vec4 fragColor;
void main() {
  fragColor = vec4(0.0, 0.0, 0.0, 1.0);
}`;

const PREPASS_LIT_VS = `#version 300 es
precision highp float;
layout(location = 0) in vec3 aPos;
layout(location = 1) in vec3 aNormal;
layout(location = 2) in mat4 instanceMatrix;
layout(location = 6) in vec3 instanceColor;
uniform mat4 uViewProj;
out vec3 vNormal;
out vec3 vWorld;
out vec3 vColor;
void main() {
  vec4 world = instanceMatrix * vec4(aPos, 1.0);
  vWorld = world.xyz;
  vNormal = mat3(instanceMatrix) * aNormal;
  vColor = instanceColor;
  gl_Position = uViewProj * world;
}`;

const PREPASS_LIT_FS = `#version 300 es
precision highp float;
in vec3 vNormal;
in vec3 vWorld;
in vec3 vColor;
uniform vec3 uLightDir;
uniform vec3 uEye;
out vec4 fragColor;
void main() {
  vec3 N = normalize(vNormal);
  vec3 L = normalize(uLightDir);
  vec3 V = normalize(uEye - vWorld);
  vec3 H = normalize(L + V);
  float diff = max(dot(N, L), 0.0);
  float sp = max(dot(N, H), 0.0);
  sp = sp * sp;
  sp = sp * sp;
  sp = sp * sp;
  sp = sp * sp;
  vec3 col = vColor * (0.14 + 0.86 * diff) + vec3(1.0, 0.96, 0.9) * sp * 0.5;
  fragColor = vec4(col, 1.0);
}`;

function depthPrepassZequalState() {
  const { doc, node } = glDocument(640, 480, { webgl2: true });
  const depthProgram = glProgram(doc, node, PREPASS_DEPTH_VS, PREPASS_DEPTH_FS);
  const litProgram = glProgram(doc, node, PREPASS_LIT_VS, PREPASS_LIT_FS);
  const sphere = sphereGeometry(4, 3);
  const vbo = glBuffer(doc, node);
  const ibo = glBuffer(doc, node);
  const instanceVbo = glBuffer(doc, node);
  const colorVbo = glBuffer(doc, node);

  const instances = 100;
  const matrices = new Float32Array(instances * 16);
  const colors = new Float32Array(instances * 3);
  for (let i = 0; i < instances; i++) {
    const x = (hash01(i, 21) * 2 - 1) * 1.25;
    const y = (hash01(i, 22) * 2 - 1) * 0.95;
    const z = (hash01(i, 23) * 2 - 1) * 1.15;
    const s = 0.26 + 0.18 * hash01(i, 24);
    const model = multiplyMat4(
      translation(x, y, z),
      multiplyMat4(
        rotationY(hash01(i, 25) * 6.2831),
        multiplyMat4(rotationX(hash01(i, 26) * 6.2831), scaling(s, s, s)),
      ),
    );
    matrices.set(model, i * 16);
    colors[i * 3] = 0.22 + 0.78 * hash01(i, 27);
    colors[i * 3 + 1] = 0.22 + 0.78 * hash01(i, 28);
    colors[i * 3 + 2] = 0.25 + 0.75 * hash01(i, 29);
  }

  const aPos = attribLocation(doc, node, depthProgram, "aPos");
  const instanceMatrix = attribLocation(doc, node, depthProgram, "instanceMatrix");
  const uDepthView = uniformLocation(doc, node, depthProgram, "uViewProj");
  const lPos = attribLocation(doc, node, litProgram, "aPos");
  const lNormal = attribLocation(doc, node, litProgram, "aNormal");
  const lInstanceMatrix = attribLocation(doc, node, litProgram, "instanceMatrix");
  const lInstanceColor = attribLocation(doc, node, litProgram, "instanceColor");
  const uLitView = uniformLocation(doc, node, litProgram, "uViewProj");
  const uLightDir = uniformLocation(doc, node, litProgram, "uLightDir");
  const uEye = uniformLocation(doc, node, litProgram, "uEye");

  const viewProj = multiplyMat4(
    perspective(Math.PI / 4, 640 / 480, 0.1, 100),
    translation(0, 0, -4.5),
  );

  const setup = cmdBuf()
    .viewport(0, 0, 640, 480)
    .disable(GL.DEPTH_TEST)
    .disable(GL.BLEND)
    .disable(GL.CULL_FACE)
    .disable(GL.STENCIL_TEST)
    .disable(GL.SCISSOR_TEST)
    .depthMask(false)
    .colorMask(true, true, true, true)
    .bindBuffer(GL.ARRAY_BUFFER, vbo)
    .bufferData(GL.ARRAY_BUFFER, sphere.vertexBytes)
    .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, ibo)
    .bufferData(GL.ELEMENT_ARRAY_BUFFER, sphere.indexBytes)
    .bindBuffer(GL.ARRAY_BUFFER, vbo)
    .enableVertexAttribArray(aPos)
    .enableVertexAttribArray(lPos)
    .enableVertexAttribArray(lNormal)
    .vertexAttribPointer(aPos, 3, GL.FLOAT, false, 24, 0)
    .vertexAttribPointer(lPos, 3, GL.FLOAT, false, 24, 0)
    .vertexAttribPointer(lNormal, 3, GL.FLOAT, false, 24, 12)
    .bindBuffer(GL.ARRAY_BUFFER, instanceVbo)
    .bufferData(GL.ARRAY_BUFFER, floatBytes(matrices));
  for (let col = 0; col < 4; col++) {
    setup
      .enableVertexAttribArray(instanceMatrix + col)
      .enableVertexAttribArray(lInstanceMatrix + col)
      .vertexAttribPointer(instanceMatrix + col, 4, GL.FLOAT, false, 64, col * 16)
      .vertexAttribPointer(lInstanceMatrix + col, 4, GL.FLOAT, false, 64, col * 16)
      .vertexAttribDivisor(instanceMatrix + col, 1)
      .vertexAttribDivisor(lInstanceMatrix + col, 1);
  }
  setup
    .bindBuffer(GL.ARRAY_BUFFER, colorVbo)
    .bufferData(GL.ARRAY_BUFFER, floatBytes(colors))
    .enableVertexAttribArray(lInstanceColor)
    .vertexAttribPointer(lInstanceColor, 3, GL.FLOAT, false, 12, 0)
    .vertexAttribDivisor(lInstanceColor, 1)
    .useProgram(depthProgram)
    .uniformMatrix4fv(uDepthView, false, viewProj)
    .useProgram(litProgram)
    .uniformMatrix4fv(uLitView, false, viewProj)
    .uniform3fv(uLightDir, [0.4, 0.8, 0.6])
    .uniform3fv(uEye, [0, 0, 4.5]);
  execChecked(doc, node, setup.finish());

  const cmds = cmdBuf()
    .bindFramebuffer(GL.FRAMEBUFFER, 0)
    .viewport(0, 0, 640, 480)
    .disable(GL.BLEND)
    .disable(GL.CULL_FACE)
    .disable(GL.STENCIL_TEST)
    .disable(GL.SCISSOR_TEST)
    .enable(GL.DEPTH_TEST)
    .depthFunc(GL.LESS)
    .depthMask(true)
    .colorMask(false, false, false, false)
    .clearColor(0.02, 0.03, 0.06, 1)
    .clearDepth(1)
    .clear(GL.COLOR_BUFFER_BIT | GL.DEPTH_BUFFER_BIT)
    .useProgram(depthProgram)
    .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, ibo)
    .drawElementsInstanced(
      GL.TRIANGLES,
      sphere.indexCount,
      GL.UNSIGNED_SHORT,
      0,
      instances,
    )
    .depthFunc(GL.EQUAL)
    .depthMask(false)
    .colorMask(true, true, true, true)
    .useProgram(litProgram)
    .drawElementsInstanced(
      GL.TRIANGLES,
      sphere.indexCount,
      GL.UNSIGNED_SHORT,
      0,
      instances,
    )
    .disable(GL.DEPTH_TEST)
    .finish();

  return glState("depth-prepass-zequal", doc, node, cmds, (d, n) => {
    checkVisible(d, n, 640, 480, "depth-prepass-zequal");
    const center = pixel(d, n, 320, 240);
    const bg = pixel(d, n, 2, 2);
    check(center.length === 4 && center[3] === 255, "depth-prepass-zequal alpha");
    check(!samePixel(center, bg), "depth-prepass-zequal matches background");
  });
}

/** Creates the twelve 2D/UI/simulation/data-vis WebGL proxy cases.
 * @returns {object[]} */
export function createCorpus2dSimWebglCases() {
  const entries = [
    { name: "webgl.msdf-text-ui", setup: msdfTextUiState },
    {
      name: "webgl.video-texupload",
      setup: videoTexuploadState,
      run: (state) => {
        const cmds = state.frames[state.phase];
        state.phase ^= 1;
        state.rc = state.doc.webglExec(state.node, cmds);
        return state.rc;
      },
    },
    {
      name: "webgl.picking-id-int",
      setup: pickingIdIntState,
      run: (state) => {
        state.rc = state.doc.webglExec(state.node, state.cmds);
        state.hits = [];
        if (state.rc === 0) {
          for (const [x, y] of state.hitPoints) {
            const px = state.doc.webglReadPixels(
              state.node,
              x,
              y,
              1,
              1,
              GL.RGBA,
              GL.UNSIGNED_BYTE,
            );
            state.hits.push(px[0] | (px[1] << 8) | (px[2] << 16));
          }
        }
        state.blitRc = state.doc.webglExec(state.node, state.cmdsBlit);
        return state.rc === 0 ? state.blitRc : state.rc;
      },
    },
    { name: "webgl.multi-viewport-cad", setup: multiViewportCadState },
    {
      name: "webgl.gpu-particles-tf",
      setup: gpuParticlesState,
      run: (state) => {
        const cmds = state.frames[state.phase];
        state.phase ^= 1;
        state.rc = state.doc.webglExec(state.node, cmds);
        return state.rc;
      },
    },
    {
      name: "webgl.fluid-advect-pingpong",
      setup: fluidAdvectPingpongState,
      run: (state) => {
        const cmds = state.frames[state.phase];
        state.phase ^= 1;
        state.rc = state.doc.webglExec(state.node, cmds);
        return state.rc;
      },
    },
    { name: "webgl.heatmap-additive", setup: heatmapAdditiveState },
    { name: "webgl.vector-stencil-cover", setup: vectorStencilCoverState },
    { name: "webgl.canvas2d-blend-modes", setup: canvas2dBlendModesState },
    { name: "webgl.tile-atlas-repeat", setup: tileAtlasRepeatState },
    { name: "webgl.data-texfetch-vis", setup: dataTexfetchVisState },
    { name: "webgl.depth-prepass-zequal", setup: depthPrepassZequalState },
  ];
  return entries.map(({ name, setup, run, batch = 1, timing }) => ({
    name,
    fn:
      run ??
      ((state) => {
        state.rc = state.doc.webglExec(state.node, state.cmds);
        return state.rc;
      }),
    setup,
    batch,
    timing,
  }));
}

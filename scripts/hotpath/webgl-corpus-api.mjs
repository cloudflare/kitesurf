// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import {
  GL,
  OBJ,
  attribLocation,
  check,
  cmdBuf,
  checkerTexels,
  execChecked,
  floatBytes,
  glBuffer,
  glCreateObj,
  glDocument,
  glProgram,
  multiplyMat4,
  perspective,
  sphereGeometry,
  translation,
  uniformLocation,
} from "./webgl-helpers.mjs";

const WIDTH = 640;
const HEIGHT = 480;

// WebGL 2 enums and texture formats not in the shared helper table.
const TEXTURE3 = 0x84c3;
const TEXTURE4 = 0x84c4;
const TEXTURE5 = 0x84c5;
const TEXTURE6 = 0x84c6;
const TEXTURE7 = 0x84c7;
const COLOR_ATTACHMENT3 = 0x8ce3;
const RED = 0x1903;
const RG = 0x8227;
const RGB = 0x1907;
const RGB565 = 0x8d62;
const RGBA4 = 0x8056;
const RGB5_A1 = 0x8057;
const R8 = 0x8229;
const RG8 = 0x822b;
const R16F = 0x822d;
const RG16F = 0x822f;
const R11F_G11F_B10F = 0x8c3a;
const UNSIGNED_SHORT_5_6_5 = 0x8363;
const UNSIGNED_SHORT_4_4_4_4 = 0x8033;
const UNSIGNED_SHORT_5_5_5_1 = 0x8034;
const TEXTURE_BASE_LEVEL = 0x813c;
const TEXTURE_MAX_LEVEL = 0x813d;
const NEAREST_MIPMAP_LINEAR = 0x2702;
const LINEAR_MIPMAP_NEAREST = 0x2701;
const TRIANGLE_STRIP = 0x0005;
const TRIANGLE_FAN = 0x0006;
const LINE_LOOP = 0x0002;
const LINE_STRIP = 0x0003;
const SHORT = 0x1402;
const UNSIGNED_INT_2_10_10_10_REV = 0x8368;
const INT_2_10_10_10_REV = 0x8d9f;
const GREATER = 0x0204;

const IDENTITY4 = new Float32Array([1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1]);
const QUAD_BYTES = floatBytes([-1, -1, 1, -1, -1, 1, 1, -1, 1, 1, -1, 1]);

function scaling(sx, sy, sz) {
  return new Float32Array([sx, 0, 0, 0, 0, sy, 0, 0, 0, 0, sz, 0, 0, 0, 0, 1]);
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

// Raw command bytes for opcodes the shared `cmdBuf` helper does not expose.
function rawCmd(...fields) {
  let size = 0;
  for (let i = 0; i < fields.length; i += 2) size += fields[i] === "u8" ? 1 : 4;
  const bytes = new Uint8Array(size);
  const view = new DataView(bytes.buffer);
  let at = 0;
  for (let i = 0; i < fields.length; i += 2) {
    const kind = fields[i];
    const value = fields[i + 1];
    if (kind === "u8") bytes[at++] = value & 0xff;
    else if (kind === "u32") {
      view.setUint32(at, value >>> 0, true);
      at += 4;
    } else {
      view.setInt32(at, value | 0, true);
      at += 4;
    }
  }
  return bytes;
}

function concatCmds(...parts) {
  let total = 0;
  for (const part of parts) total += part.length;
  const out = new Uint8Array(total);
  let offset = 0;
  for (const part of parts) {
    out.set(part, offset);
    offset += part.length;
  }
  return out;
}

function cmdBindSampler(unit, id) {
  return rawCmd("u8", 62, "u32", unit, "u32", id);
}

function cmdSamplerParameteri(sampler, pname, param) {
  return rawCmd("u8", 63, "u32", sampler, "u32", pname, "i32", param);
}

function cmdVertexAttribIPointer(location, size, ty, stride, offset) {
  return rawCmd(
    "u8",
    38,
    "u32",
    location,
    "i32",
    size,
    "u32",
    ty,
    "i32",
    stride,
    "u32",
    offset,
  );
}

function cmdCopyTexSubImage2D(target, level, xoffset, yoffset, x, y, width, height) {
  return rawCmd(
    "u8",
    78,
    "u32",
    target,
    "i32",
    level,
    "i32",
    xoffset,
    "i32",
    yoffset,
    "i32",
    x,
    "i32",
    y,
    "i32",
    width,
    "i32",
    height,
  );
}

function cmdRenderbufferStorageMultisample(target, samples, internalFormat, width, height) {
  return rawCmd(
    "u8",
    83,
    "u32",
    target,
    "i32",
    samples,
    "u32",
    internalFormat,
    "i32",
    width,
    "i32",
    height,
  );
}

// -- webgl.mrt-4attach-mixed -------------------------------------------------------------

const MRT4_VS = `#version 300 es
precision highp float;
layout(location = 0) in vec3 aPos;
layout(location = 1) in vec3 aNormal;
uniform mat4 uMvp;
uniform mat4 uModel;
out vec3 vNormal;
out vec3 vWorld;
void main() {
  vec4 world = uModel * vec4(aPos, 1.0);
  vWorld = world.xyz;
  vNormal = mat3(uModel) * aNormal;
  gl_Position = uMvp * world;
}`;

const MRT4_FS = `#version 300 es
precision highp float;
in vec3 vNormal;
in vec3 vWorld;
uniform vec4 uBaseColor;
uniform vec3 uLightPos;
layout(location = 0) out vec4 outAlbedo;
layout(location = 1) out vec4 outNormal;
layout(location = 2) out vec4 outWorld;
layout(location = 3) out vec4 outMask;
void main() {
  vec3 N = normalize(vNormal);
  vec3 L = normalize(uLightPos - vWorld);
  float diff = max(dot(N, L), 0.0);
  outAlbedo = vec4(uBaseColor.rgb * (0.35 + 0.65 * diff), 1.0);
  outNormal = vec4(N * 0.5 + 0.5, 1.0);
  outWorld = vec4(vWorld * 0.25 + 0.5, 1.0);
  outMask = vec4(diff, diff * diff, 0.5 + 0.5 * N.y, 1.0);
}`;

const MRT4_QUAD_VS = `#version 300 es
precision highp float;
layout(location = 0) in vec2 aPos;
out vec2 vUv;
void main() {
  vUv = aPos * 0.5 + 0.5;
  gl_Position = vec4(aPos, 0.0, 1.0);
}`;

const MRT4_COMBINE_FS = `#version 300 es
precision highp float;
in vec2 vUv;
uniform sampler2D uAlbedo;
uniform sampler2D uNormal;
uniform sampler2D uWorld;
uniform sampler2D uMask;
out vec4 fragColor;
void main() {
  vec4 albedo = texture(uAlbedo, vUv);
  vec4 nrm = texture(uNormal, vUv);
  vec4 world = texture(uWorld, vUv);
  vec4 mask = texture(uMask, vUv);
  vec3 col = albedo.rgb * (0.35 + 0.65 * mask.r)
           + (nrm.xyz - 0.5) * 0.18
           + world.xyz * 0.25
           + vec3(0.15, 0.1, 0.05) * mask.g;
  fragColor = vec4(clamp(col, 0.0, 1.0), 1.0);
}`;

function mrt4AttachMixedState() {
  const { doc, node } = glDocument(WIDTH, HEIGHT, { webgl2: true });
  const mrtProgram = glProgram(doc, node, MRT4_VS, MRT4_FS);
  const combineProgram = glProgram(doc, node, MRT4_QUAD_VS, MRT4_COMBINE_FS);
  const sphere = sphereGeometry(12, 12);
  const sphereVbo = glBuffer(doc, node);
  const sphereIbo = glBuffer(doc, node);
  const quadVbo = glBuffer(doc, node);
  const sphereVao = glCreateObj(doc, node, OBJ.VERTEX_ARRAY, 0);
  const quadVao = glCreateObj(doc, node, OBJ.VERTEX_ARRAY, 0);
  const fbo = glCreateObj(doc, node, OBJ.FRAMEBUFFER, 0);
  const depthRb = glCreateObj(doc, node, OBJ.RENDERBUFFER, 0);
  const t0 = glCreateObj(doc, node, OBJ.TEXTURE, 0);
  const t1 = glCreateObj(doc, node, OBJ.TEXTURE, 0);
  const t2 = glCreateObj(doc, node, OBJ.TEXTURE, 0);
  const t3 = glCreateObj(doc, node, OBJ.TEXTURE, 0);

  const aPos = attribLocation(doc, node, mrtProgram, "aPos");
  const aNormal = attribLocation(doc, node, mrtProgram, "aNormal");
  const uMvp = uniformLocation(doc, node, mrtProgram, "uMvp");
  const uModel = uniformLocation(doc, node, mrtProgram, "uModel");
  const uBaseColor = uniformLocation(doc, node, mrtProgram, "uBaseColor");
  const uLightPos = uniformLocation(doc, node, mrtProgram, "uLightPos");
  const qPos = attribLocation(doc, node, combineProgram, "aPos");
  const uAlbedo = uniformLocation(doc, node, combineProgram, "uAlbedo");
  const uNormal = uniformLocation(doc, node, combineProgram, "uNormal");
  const uWorld = uniformLocation(doc, node, combineProgram, "uWorld");
  const uMask = uniformLocation(doc, node, combineProgram, "uMask");

  const gbufW = 256;
  const gbufH = 192;
  const proj = perspective(Math.PI / 4, gbufW / gbufH, 0.1, 100);
  const model1 = multiplyMat4(translation(-0.45, 0.15, -3.0), scaling(0.8, 0.8, 0.8));
  const model2 = multiplyMat4(translation(0.5, -0.2, -3.1), scaling(0.75, 0.75, 0.75));

  const setup = cmdBuf()
    .viewport(0, 0, gbufW, gbufH)
    .disable(GL.DEPTH_TEST)
    .disable(GL.BLEND)
    .disable(GL.CULL_FACE)
    .activeTexture(GL.TEXTURE0)
    .bindTexture(GL.TEXTURE_2D, t0)
    .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MIN_FILTER, GL.NEAREST)
    .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MAG_FILTER, GL.NEAREST)
    .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_S, GL.CLAMP_TO_EDGE)
    .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_T, GL.CLAMP_TO_EDGE)
    .texImage2D(GL.TEXTURE_2D, 0, GL.RGBA8, gbufW, gbufH, null, {
      format: GL.RGBA,
      type: GL.UNSIGNED_BYTE,
    })
    .bindTexture(GL.TEXTURE_2D, t1)
    .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MIN_FILTER, GL.NEAREST)
    .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MAG_FILTER, GL.NEAREST)
    .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_S, GL.CLAMP_TO_EDGE)
    .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_T, GL.CLAMP_TO_EDGE)
    .texImage2D(GL.TEXTURE_2D, 0, GL.RGBA16F, gbufW, gbufH, null, {
      format: GL.RGBA,
      type: GL.HALF_FLOAT,
    })
    .bindTexture(GL.TEXTURE_2D, t2)
    .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MIN_FILTER, GL.NEAREST)
    .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MAG_FILTER, GL.NEAREST)
    .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_S, GL.CLAMP_TO_EDGE)
    .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_T, GL.CLAMP_TO_EDGE)
    .texImage2D(GL.TEXTURE_2D, 0, RG16F, gbufW, gbufH, null, {
      format: GL.RGBA,
      type: GL.HALF_FLOAT,
    })
    .bindTexture(GL.TEXTURE_2D, t3)
    .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MIN_FILTER, GL.NEAREST)
    .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MAG_FILTER, GL.NEAREST)
    .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_S, GL.CLAMP_TO_EDGE)
    .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_T, GL.CLAMP_TO_EDGE)
    .texImage2D(GL.TEXTURE_2D, 0, R8, gbufW, gbufH, null, {
      format: RED,
      type: GL.UNSIGNED_BYTE,
    })
    .bindRenderbuffer(GL.RENDERBUFFER, depthRb)
    .renderbufferStorage(GL.RENDERBUFFER, GL.DEPTH_COMPONENT24, gbufW, gbufH)
    .bindFramebuffer(GL.FRAMEBUFFER, fbo)
    .framebufferTexture2D(GL.FRAMEBUFFER, GL.COLOR_ATTACHMENT0, GL.TEXTURE_2D, t0, 0)
    .framebufferTexture2D(GL.FRAMEBUFFER, GL.COLOR_ATTACHMENT1, GL.TEXTURE_2D, t1, 0)
    .framebufferTexture2D(GL.FRAMEBUFFER, GL.COLOR_ATTACHMENT2, GL.TEXTURE_2D, t2, 0)
    .framebufferTexture2D(GL.FRAMEBUFFER, COLOR_ATTACHMENT3, GL.TEXTURE_2D, t3, 0)
    .framebufferRenderbuffer(GL.FRAMEBUFFER, GL.DEPTH_ATTACHMENT, GL.RENDERBUFFER, depthRb)
    .drawBuffers([
      GL.COLOR_ATTACHMENT0,
      GL.COLOR_ATTACHMENT1,
      GL.COLOR_ATTACHMENT2,
      COLOR_ATTACHMENT3,
    ])
    .finish();
  execChecked(doc, node, setup);
  check(
    doc.webglCheckFramebufferStatus(node, GL.FRAMEBUFFER) === GL.FRAMEBUFFER_COMPLETE,
    "mrt-4attach framebuffer incomplete",
  );

  execChecked(
    doc,
    node,
    cmdBuf()
      .bindFramebuffer(GL.FRAMEBUFFER, 0)
      .bindVertexArray(sphereVao)
      .bindBuffer(GL.ARRAY_BUFFER, sphereVbo)
      .bufferData(GL.ARRAY_BUFFER, sphere.vertexBytes)
      .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, sphereIbo)
      .bufferData(GL.ELEMENT_ARRAY_BUFFER, sphere.indexBytes)
      .bindBuffer(GL.ARRAY_BUFFER, sphereVbo)
      .enableVertexAttribArray(aPos)
      .vertexAttribPointer(aPos, 3, GL.FLOAT, false, 24, 0)
      .enableVertexAttribArray(aNormal)
      .vertexAttribPointer(aNormal, 3, GL.FLOAT, false, 24, 12)
      .bindVertexArray(quadVao)
      .bindBuffer(GL.ARRAY_BUFFER, quadVbo)
      .bufferData(GL.ARRAY_BUFFER, QUAD_BYTES)
      .enableVertexAttribArray(qPos)
      .vertexAttribPointer(qPos, 2, GL.FLOAT, false, 8, 0)
      .bindVertexArray(0)
      .useProgram(mrtProgram)
      .uniformMatrix4fv(uMvp, false, proj)
      .uniform3fv(uLightPos, [1.2, 1.8, 2.4])
      .useProgram(combineProgram)
      .uniform1iv(uAlbedo, [0])
      .uniform1iv(uNormal, [1])
      .uniform1iv(uWorld, [2])
      .uniform1iv(uMask, [3])
      .activeTexture(GL.TEXTURE0)
      .bindTexture(GL.TEXTURE_2D, t0)
      .activeTexture(GL.TEXTURE1)
      .bindTexture(GL.TEXTURE_2D, t1)
      .activeTexture(GL.TEXTURE2)
      .bindTexture(GL.TEXTURE_2D, t2)
      .activeTexture(TEXTURE3)
      .bindTexture(GL.TEXTURE_2D, t3)
      .finish(),
  );

  const cmds = cmdBuf()
    .bindFramebuffer(GL.FRAMEBUFFER, fbo)
    .viewport(0, 0, gbufW, gbufH)
    .enable(GL.DEPTH_TEST)
    .depthFunc(GL.LESS)
    .depthMask(true)
    .colorMask(true, true, true, true)
    .disable(GL.BLEND)
    .disable(GL.CULL_FACE)
    .clearColor(0, 0, 0, 0)
    .clearDepth(1)
    .clear(GL.COLOR_BUFFER_BIT | GL.DEPTH_BUFFER_BIT)
    .useProgram(mrtProgram)
    .bindVertexArray(sphereVao)
    .uniformMatrix4fv(uModel, false, model1)
    .uniform4fv(uBaseColor, [0.85, 0.35, 0.2, 1])
    .drawElements(GL.TRIANGLES, sphere.indexCount, GL.UNSIGNED_SHORT, 0)
    .uniformMatrix4fv(uModel, false, model2)
    .uniform4fv(uBaseColor, [0.2, 0.55, 0.85, 1])
    .drawElements(GL.TRIANGLES, sphere.indexCount, GL.UNSIGNED_SHORT, 0)
    .bindFramebuffer(GL.FRAMEBUFFER, 0)
    .viewport(0, 0, WIDTH, HEIGHT)
    .disable(GL.DEPTH_TEST)
    .depthMask(false)
    .clearColor(0.02, 0.02, 0.04, 1)
    .clear(GL.COLOR_BUFFER_BIT)
    .useProgram(combineProgram)
    .bindVertexArray(quadVao)
    .drawArrays(GL.TRIANGLES, 0, 6)
    .finish();

  return glState("mrt-4attach-mixed", doc, node, cmds, (d, n) => {
    const center = pixel(d, n, 320, 240);
    const left = pixel(d, n, 220, 260);
    const right = pixel(d, n, 430, 230);
    const corner = pixel(d, n, 5, 5);
    for (const p of [center, left, right, corner]) check(p.length === 4, "mrt-4attach readPixels");
    check(center[3] === 255 && corner[3] === 255, "mrt-4attach alpha");
    check(!samePixel(center, corner), "mrt-4attach did not draw");
    check(sumRgb(center) > 60, `mrt-4attach center ${center.join(",")}`);
    check(!samePixel(left, right), "mrt-4attach meshes flat");
  });
}

// -- webgl.tex-formats-packed ------------------------------------------------------------

const PACKED_VS = `#version 300 es
precision highp float;
layout(location = 0) in vec2 aPos;
out vec2 vUv;
void main() {
  vUv = aPos * 0.5 + 0.5;
  gl_Position = vec4(aPos, 0.0, 1.0);
}`;

const PACKED_FS = `#version 300 es
precision highp float;
in vec2 vUv;
uniform sampler2D uT0;
uniform sampler2D uT1;
uniform sampler2D uT2;
uniform sampler2D uT3;
uniform sampler2D uT4;
uniform sampler2D uT5;
uniform sampler2D uT6;
uniform sampler2D uT7;
out vec4 fragColor;
void main() {
  vec2 tile = vUv * vec2(4.0, 2.0);
  int col = int(floor(tile.x));
  int row = int(floor(tile.y));
  vec2 uv = fract(tile) * 3.0;
  vec4 c;
  if (row == 0) {
    if (col == 0) c = texture(uT0, uv);
    else if (col == 1) c = texture(uT1, uv);
    else if (col == 2) c = texture(uT2, uv);
    else c = texture(uT3, uv);
  } else {
    if (col == 0) c = texture(uT4, uv);
    else if (col == 1) c = texture(uT5, uv);
    else if (col == 2) c = texture(uT6, uv);
    else c = texture(uT7, uv);
  }
  fragColor = vec4(c.rgb, 1.0);
}`;

function packedPattern(width, height, channels, valueAt) {
  const out = new Float32Array(width * height * channels);
  for (let y = 0; y < height; y++) {
    for (let x = 0; x < width; x++) {
      const o = (y * width + x) * channels;
      const c = valueAt(x, y);
      for (let k = 0; k < channels; k++) out[o + k] = c[k];
    }
  }
  return out;
}

function texFormatsPackedState() {
  const { doc, node } = glDocument(WIDTH, HEIGHT, { webgl2: true });
  const program = glProgram(doc, node, PACKED_VS, PACKED_FS);
  const vbo = glBuffer(doc, node);
  const vao = glCreateObj(doc, node, OBJ.VERTEX_ARRAY, 0);
  const aPos = attribLocation(doc, node, program, "aPos");
  const samplers = [];
  for (let i = 0; i < 8; i++) {
    samplers.push(uniformLocation(doc, node, program, `uT${i}`));
  }
  const size = 32;
  const palette = [
    [235, 90, 60],
    [60, 190, 120],
    [70, 120, 235],
    [235, 200, 60],
  ];
  const rgbAt = (x, y) => palette[(Math.floor(x / 8) + Math.floor(y / 8)) % palette.length];
  const texs = [];
  for (let i = 0; i < 8; i++) texs.push(glCreateObj(doc, node, OBJ.TEXTURE, 0));

  const words565 = new Uint16Array(size * size);
  const words4444 = new Uint16Array(size * size);
  const words5551 = new Uint16Array(size * size);
  const r8 = new Uint8Array(size * size);
  const rg8 = new Uint8Array(size * size * 2);
  const r16f = new Uint16Array(size * size);
  const rg16f = new Uint16Array(size * size * 2);
  const rgb11f = new Float32Array(size * size * 3);
  const halfLow = 0x3800;
  const halfOne = 0x3c00;
  for (let y = 0; y < size; y++) {
    for (let x = 0; x < size; x++) {
      const i = y * size + x;
      const c = rgbAt(x, y);
      const r5 = Math.round((c[0] / 255) * 31);
      const g6 = Math.round((c[1] / 255) * 63);
      const b5 = Math.round((c[2] / 255) * 31);
      words565[i] = (r5 << 11) | (g6 << 5) | b5;
      const r4 = Math.round((c[0] / 255) * 15);
      const g4 = Math.round((c[1] / 255) * 15);
      const b4 = Math.round((c[2] / 255) * 15);
      words4444[i] = (r4 << 12) | (g4 << 8) | (b4 << 4) | 15;
      const g5 = Math.round((c[1] / 255) * 31);
      words5551[i] = (r5 << 11) | (g5 << 6) | (b5 << 1) | 1;
      r8[i] = (Math.floor(x / 4) + Math.floor(y / 4)) % 2 === 0 ? 230 : 70;
      const chk = (Math.floor(x / 4) + Math.floor(y / 4)) % 2 === 0;
      rg8[i * 2] = chk ? 230 : 50;
      rg8[i * 2 + 1] = chk ? 80 : 220;
      r16f[i] = chk ? halfOne : halfLow;
      rg16f[i * 2] = chk ? halfOne : halfLow;
      rg16f[i * 2 + 1] = chk ? halfLow : halfOne;
      rgb11f[i * 3] = chk ? 0.9 : 0.2;
      rgb11f[i * 3 + 1] = chk ? 0.4 : 0.85;
      rgb11f[i * 3 + 2] = chk ? 0.25 : 0.7;
    }
  }
  const u16Bytes = (arr) => new Uint8Array(arr.buffer, arr.byteOffset, arr.byteLength);
  const specs = [
    { tex: texs[0], internal: RGB565, format: RGB, type: UNSIGNED_SHORT_5_6_5, data: u16Bytes(words565) },
    { tex: texs[1], internal: RGBA4, format: GL.RGBA, type: UNSIGNED_SHORT_4_4_4_4, data: u16Bytes(words4444) },
    { tex: texs[2], internal: RGB5_A1, format: GL.RGBA, type: UNSIGNED_SHORT_5_5_5_1, data: u16Bytes(words5551) },
    { tex: texs[3], internal: R8, format: RED, type: GL.UNSIGNED_BYTE, data: r8 },
    { tex: texs[4], internal: RG8, format: RG, type: GL.UNSIGNED_BYTE, data: rg8 },
    { tex: texs[5], internal: R16F, format: RED, type: GL.HALF_FLOAT, data: u16Bytes(r16f) },
    { tex: texs[6], internal: RG16F, format: RG, type: GL.HALF_FLOAT, data: u16Bytes(rg16f) },
    { tex: texs[7], internal: R11F_G11F_B10F, format: RGB, type: GL.FLOAT, data: floatBytes(rgb11f) },
  ];
  const units = [
    GL.TEXTURE0,
    GL.TEXTURE1,
    GL.TEXTURE2,
    TEXTURE3,
    TEXTURE4,
    TEXTURE5,
    TEXTURE6,
    TEXTURE7,
  ];
  const setup = cmdBuf()
    .viewport(0, 0, WIDTH, HEIGHT)
    .disable(GL.DEPTH_TEST)
    .depthMask(false)
    .disable(GL.BLEND)
    .useProgram(program)
    .bindVertexArray(vao)
    .bindBuffer(GL.ARRAY_BUFFER, vbo)
    .bufferData(GL.ARRAY_BUFFER, QUAD_BYTES)
    .enableVertexAttribArray(aPos)
    .vertexAttribPointer(aPos, 2, GL.FLOAT, false, 8, 0)
    .bindVertexArray(0);
  for (let i = 0; i < specs.length; i++) {
    const spec = specs[i];
    setup
      .activeTexture(units[i])
      .bindTexture(GL.TEXTURE_2D, spec.tex)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MIN_FILTER, GL.NEAREST)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MAG_FILTER, GL.NEAREST)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_S, GL.REPEAT)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_T, GL.REPEAT)
      .texImage2D(GL.TEXTURE_2D, 0, spec.internal, size, size, spec.data, {
        format: spec.format,
        type: spec.type,
      })
      .uniform1iv(samplers[i], [i]);
  }
  execChecked(doc, node, setup.finish());

  const cmds = cmdBuf()
    .viewport(0, 0, WIDTH, HEIGHT)
    .disable(GL.DEPTH_TEST)
    .depthMask(false)
    .clearColor(0.02, 0.02, 0.03, 1)
    .clear(GL.COLOR_BUFFER_BIT)
    .useProgram(program)
    .bindVertexArray(vao)
    .drawArrays(GL.TRIANGLES, 0, 6)
    .finish();

  return glState("tex-formats-packed", doc, node, cmds, (d, n) => {
    const samples = [];
    for (let row = 0; row < 2; row++) {
      for (let col = 0; col < 4; col++) {
        const p = pixel(d, n, col * 160 + 80, row * 240 + 120);
        check(p.length === 4 && p[3] === 255, "tex-formats-packed readPixels");
        check(sumRgb(p) > 30, `tex-formats-packed tile ${row},${col} dark ${p.join(",")}`);
        samples.push(`${p[0]},${p[1]},${p[2]}`);
      }
    }
    check(new Set(samples).size >= 4, `tex-formats-packed flat ${samples.join(" ")}`);
  });
}

// -- webgl.tex-wrap-mirrored -------------------------------------------------------------

const WRAP_VS = `#version 300 es
precision highp float;
layout(location = 0) in vec2 aPos;
out vec2 vUv;
void main() {
  vUv = aPos * 0.5 + 0.5;
  gl_Position = vec4(aPos, 0.0, 1.0);
}`;

const WRAP_FS = `#version 300 es
precision highp float;
in vec2 vUv;
uniform sampler2D uS0;
uniform sampler2D uS1;
uniform sampler2D uS2;
uniform sampler2D uS3;
out vec4 fragColor;
void main() {
  vec2 uv = vUv * vec2(5.0, 4.0) + vec2(0.13, 0.27);
  vec4 c;
  if (vUv.x < 0.5) {
    if (vUv.y < 0.5) c = texture(uS0, uv);
    else c = texture(uS1, uv);
  } else {
    if (vUv.y < 0.5) c = texture(uS2, uv);
    else c = texture(uS3, uv);
  }
  fragColor = vec4(c.rgb, 1.0);
}`;

function texWrapMirroredState() {
  const { doc, node } = glDocument(WIDTH, HEIGHT, { webgl2: true });
  const program = glProgram(doc, node, WRAP_VS, WRAP_FS);
  const vbo = glBuffer(doc, node);
  const vao = glCreateObj(doc, node, OBJ.VERTEX_ARRAY, 0);
  const tex = glCreateObj(doc, node, OBJ.TEXTURE, 0);
  const s0 = glCreateObj(doc, node, OBJ.SAMPLER, 0);
  const s1 = glCreateObj(doc, node, OBJ.SAMPLER, 0);
  const s2 = glCreateObj(doc, node, OBJ.SAMPLER, 0);
  const aPos = attribLocation(doc, node, program, "aPos");
  const uS = [
    uniformLocation(doc, node, program, "uS0"),
    uniformLocation(doc, node, program, "uS1"),
    uniformLocation(doc, node, program, "uS2"),
    uniformLocation(doc, node, program, "uS3"),
  ];
  const texels = checkerTexels(64, 64, 8, [235, 90, 40, 255], [30, 140, 225, 255]);
  execChecked(
    doc,
    node,
    cmdBuf()
      .viewport(0, 0, WIDTH, HEIGHT)
      .disable(GL.DEPTH_TEST)
      .depthMask(false)
      .disable(GL.BLEND)
      .useProgram(program)
      .bindVertexArray(vao)
      .bindBuffer(GL.ARRAY_BUFFER, vbo)
      .bufferData(GL.ARRAY_BUFFER, QUAD_BYTES)
      .enableVertexAttribArray(aPos)
      .vertexAttribPointer(aPos, 2, GL.FLOAT, false, 8, 0)
      .bindVertexArray(0)
      .activeTexture(GL.TEXTURE0)
      .bindTexture(GL.TEXTURE_2D, tex)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MIN_FILTER, GL.LINEAR_MIPMAP_LINEAR)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MAG_FILTER, GL.LINEAR)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_S, GL.REPEAT)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_T, GL.REPEAT)
      .texParameteri(GL.TEXTURE_2D, TEXTURE_BASE_LEVEL, 1)
      .texParameteri(GL.TEXTURE_2D, TEXTURE_MAX_LEVEL, 5)
      .texImage2D(GL.TEXTURE_2D, 0, GL.RGBA8, 64, 64, texels, {
        format: GL.RGBA,
        type: GL.UNSIGNED_BYTE,
      })
      .generateMipmap(GL.TEXTURE_2D)
      .uniform1iv(uS[0], [0])
      .uniform1iv(uS[1], [1])
      .uniform1iv(uS[2], [2])
      .uniform1iv(uS[3], [3])
      .finish(),
  );
  execChecked(
    doc,
    node,
    concatCmds(
      cmdSamplerParameteri(s0, GL.TEXTURE_MIN_FILTER, NEAREST_MIPMAP_LINEAR),
      cmdSamplerParameteri(s0, GL.TEXTURE_MAG_FILTER, GL.NEAREST),
      cmdSamplerParameteri(s0, GL.TEXTURE_WRAP_S, GL.MIRRORED_REPEAT),
      cmdSamplerParameteri(s0, GL.TEXTURE_WRAP_T, GL.MIRRORED_REPEAT),
      cmdSamplerParameteri(s1, GL.TEXTURE_MIN_FILTER, LINEAR_MIPMAP_NEAREST),
      cmdSamplerParameteri(s1, GL.TEXTURE_MAG_FILTER, GL.LINEAR),
      cmdSamplerParameteri(s1, GL.TEXTURE_WRAP_S, GL.CLAMP_TO_EDGE),
      cmdSamplerParameteri(s1, GL.TEXTURE_WRAP_T, GL.CLAMP_TO_EDGE),
      cmdSamplerParameteri(s1, TEXTURE_BASE_LEVEL, 1),
      cmdSamplerParameteri(s1, TEXTURE_MAX_LEVEL, 4),
      cmdSamplerParameteri(s2, GL.TEXTURE_MIN_FILTER, GL.LINEAR_MIPMAP_LINEAR),
      cmdSamplerParameteri(s2, GL.TEXTURE_MAG_FILTER, GL.LINEAR),
      cmdSamplerParameteri(s2, GL.TEXTURE_WRAP_S, GL.REPEAT),
      cmdSamplerParameteri(s2, GL.TEXTURE_WRAP_T, GL.REPEAT),
      cmdBindSampler(0, s0),
      cmdBindSampler(1, s1),
      cmdBindSampler(2, s2),
      cmdBindSampler(3, 0),
    ),
  );

  const units = [GL.TEXTURE0, GL.TEXTURE1, GL.TEXTURE2, TEXTURE3];
  const cmds = concatCmds(
    cmdBindSampler(0, s0),
    cmdBindSampler(1, s1),
    cmdBindSampler(2, s2),
    cmdBindSampler(3, 0),
    cmdBuf()
      .viewport(0, 0, WIDTH, HEIGHT)
      .disable(GL.DEPTH_TEST)
      .depthMask(false)
      .clearColor(0.05, 0.02, 0.08, 1)
      .clear(GL.COLOR_BUFFER_BIT)
      .useProgram(program)
      .bindVertexArray(vao)
      .activeTexture(units[0])
      .bindTexture(GL.TEXTURE_2D, tex)
      .activeTexture(units[1])
      .bindTexture(GL.TEXTURE_2D, tex)
      .activeTexture(units[2])
      .bindTexture(GL.TEXTURE_2D, tex)
      .activeTexture(units[3])
      .bindTexture(GL.TEXTURE_2D, tex)
      .drawArrays(GL.TRIANGLES, 0, 6)
      .finish(),
  );

  return glState("tex-wrap-mirrored", doc, node, cmds, (d, n) => {
    const samples = [
      pixel(d, n, 160, 120),
      pixel(d, n, 160, 360),
      pixel(d, n, 480, 120),
      pixel(d, n, 480, 360),
    ];
    for (const p of samples) {
      check(p.length === 4 && p[3] === 255, "tex-wrap-mirrored readPixels");
      check(sumRgb(p) > 30, `tex-wrap-mirrored dark tile ${p.join(",")}`);
    }
    const unique = new Set(samples.map((p) => `${p[0]},${p[1]},${p[2]}`));
    check(unique.size >= 2, "tex-wrap-mirrored flat");
  });
}

// -- webgl.tex-npot-mips-bias ------------------------------------------------------------

const NPOT_BIAS_VS = `#version 300 es
precision highp float;
layout(location = 0) in vec2 aPos;
layout(location = 1) in float aBias;
out vec2 vUv;
out float vBias;
void main() {
  vUv = aPos * 0.5 + 0.5;
  vBias = aBias;
  gl_Position = vec4(aPos, 0.0, 1.0);
}`;

const NPOT_BIAS_FS = `#version 300 es
precision highp float;
in vec2 vUv;
in float vBias;
uniform sampler2D uTex;
uniform vec2 uUvScale;
out vec4 fragColor;
void main() {
  vec2 uv = vUv * uUvScale;
  vec4 c = texture(uTex, uv, vBias);
  fragColor = vec4(c.rgb, 1.0);
}`;

function texNpotMipsBiasState() {
  const { doc, node } = glDocument(WIDTH, HEIGHT, { webgl2: true });
  const program = glProgram(doc, node, NPOT_BIAS_VS, NPOT_BIAS_FS);
  const vbo = glBuffer(doc, node);
  const vao = glCreateObj(doc, node, OBJ.VERTEX_ARRAY, 0);
  const tex = glCreateObj(doc, node, OBJ.TEXTURE, 0);
  const aPos = attribLocation(doc, node, program, "aPos");
  const aBias = attribLocation(doc, node, program, "aBias");
  const uTex = uniformLocation(doc, node, program, "uTex");
  const uUvScale = uniformLocation(doc, node, program, "uUvScale");
  const biases = [-2.0, 0.0, 1.5, 3.0];
  const verts = new Float32Array(4 * 6 * 3);
  let v = 0;
  for (let q = 0; q < 4; q++) {
    const col = q % 2;
    const row = Math.floor(q / 2);
    const x0 = -1 + col;
    const x1 = x0 + 1;
    const y0 = -1 + row;
    const y1 = y0 + 1;
    const corners = [
      [x0, y0],
      [x1, y0],
      [x0, y1],
      [x1, y0],
      [x1, y1],
      [x0, y1],
    ];
    for (const [x, y] of corners) {
      verts[v++] = x;
      verts[v++] = y;
      verts[v++] = biases[q];
    }
  }
  // Stride is 12 bytes: aPos is 8 bytes, aBias is 4 bytes.
  const stride = 12;
  const texels = checkerTexels(300, 200, 25, [240, 70, 40, 255], [40, 150, 230, 255]);
  execChecked(
    doc,
    node,
    cmdBuf()
      .viewport(0, 0, WIDTH, HEIGHT)
      .disable(GL.DEPTH_TEST)
      .depthMask(false)
      .disable(GL.BLEND)
      .useProgram(program)
      .bindVertexArray(vao)
      .bindBuffer(GL.ARRAY_BUFFER, vbo)
      .bufferData(GL.ARRAY_BUFFER, floatBytes(verts))
      .enableVertexAttribArray(aPos)
      .vertexAttribPointer(aPos, 2, GL.FLOAT, false, stride, 0)
      .enableVertexAttribArray(aBias)
      .vertexAttribPointer(aBias, 1, GL.FLOAT, false, stride, 8)
      .bindVertexArray(0)
      .uniform1iv(uTex, [0])
      .uniform2fv(uUvScale, [6, 4])
      .activeTexture(GL.TEXTURE0)
      .bindTexture(GL.TEXTURE_2D, tex)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MIN_FILTER, GL.LINEAR_MIPMAP_LINEAR)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MAG_FILTER, GL.LINEAR)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_S, GL.REPEAT)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_T, GL.REPEAT)
      .texImage2D(GL.TEXTURE_2D, 0, GL.RGBA8, 300, 200, texels, {
        format: GL.RGBA,
        type: GL.UNSIGNED_BYTE,
      })
      .generateMipmap(GL.TEXTURE_2D)
      .finish(),
  );

  const cmds = cmdBuf()
    .viewport(0, 0, WIDTH, HEIGHT)
    .disable(GL.DEPTH_TEST)
    .depthMask(false)
    .clearColor(0.02, 0.03, 0.05, 1)
    .clear(GL.COLOR_BUFFER_BIT)
    .useProgram(program)
    .bindVertexArray(vao)
    .drawArrays(GL.TRIANGLES, 0, 24)
    .finish();

  return glState("tex-npot-mips-bias", doc, node, cmds, (d, n) => {
    const samples = [
      pixel(d, n, 160, 120),
      pixel(d, n, 480, 120),
      pixel(d, n, 160, 360),
      pixel(d, n, 480, 360),
    ];
    for (const p of samples) {
      check(p.length === 4 && p[3] === 255, "tex-npot-mips-bias readPixels");
      check(sumRgb(p) > 30, `tex-npot-mips-bias dark quadrant ${p.join(",")}`);
    }
    const unique = new Set(samples.map((p) => `${p[0]},${p[1]},${p[2]}`));
    check(unique.size >= 2, "tex-npot-mips-bias flat");
  });
}

// -- webgl.prim-strips-fans --------------------------------------------------------------

const PRIM_VS = `#version 300 es
precision highp float;
layout(location = 0) in vec2 aPos;
layout(location = 1) in vec3 aColor;
out vec3 vColor;
void main() {
  vColor = aColor;
  gl_Position = vec4(aPos, 0.0, 1.0);
}`;

const PRIM_FS = `#version 300 es
precision highp float;
in vec3 vColor;
out vec4 fragColor;
void main() {
  fragColor = vec4(vColor, 1.0);
}`;

function primStripsFansState() {
  const { doc, node } = glDocument(WIDTH, HEIGHT, { webgl2: true });
  const program = glProgram(doc, node, PRIM_VS, PRIM_FS);
  const vbo = glBuffer(doc, node);
  const vao = glCreateObj(doc, node, OBJ.VERTEX_ARRAY, 0);
  const iboByte = glBuffer(doc, node);
  const iboShort = glBuffer(doc, node);
  const iboLoop = glBuffer(doc, node);
  const iboStrip = glBuffer(doc, node);
  const aPos = attribLocation(doc, node, program, "aPos");
  const aColor = attribLocation(doc, node, program, "aColor");

  const verts = [];
  const pushVert = (x, y, c) => {
    verts.push(x, y, c[0], c[1], c[2]);
  };
  // Strip vertices across the middle band.
  const stripColors = [
    [0.95, 0.3, 0.2],
    [0.95, 0.65, 0.2],
  ];
  const stripCols = 8;
  for (let i = 0; i < stripCols; i++) {
    const x = -0.95 + (i * 1.9) / (stripCols - 1);
    pushVert(x, -0.32, stripColors[i % 2]);
    pushVert(x, 0.32, stripColors[(i + 1) % 2]);
  }
  // Fan vertices in the lower-left.
  const fanCenter = stripCols * 2;
  const fanX = -0.46;
  const fanY = -0.46;
  pushVert(fanX, fanY, [0.95, 0.85, 0.3]);
  const fanSegs = 24;
  for (let i = 0; i < fanSegs; i++) {
    const a = (i / fanSegs) * Math.PI * 2;
    const c = [0.2 + 0.8 * (i / (fanSegs - 1)), 0.85 - 0.4 * (i / fanSegs), 0.35 + 0.5 * ((i % 3) / 2)];
    pushVert(fanX + Math.cos(a) * 0.48, fanY + Math.sin(a) * 0.44, c);
  }
  // Line loop vertices in the lower-right.
  const loopBase = fanCenter + 1 + fanSegs;
  const loopSegs = 32;
  for (let i = 0; i < loopSegs; i++) {
    const a = (i / loopSegs) * Math.PI * 2;
    pushVert(0.48 + Math.cos(a) * 0.42, -0.44 + Math.sin(a) * 0.38, [0.25, 0.9, 0.75]);
  }
  // Line strip vertices zigzag across the top.
  const stripLineBase = loopBase + loopSegs;
  const stripLineSegs = 24;
  for (let i = 0; i < stripLineSegs; i++) {
    pushVert(
      -0.9 + (i * 1.8) / (stripLineSegs - 1),
      0.55 + (i % 2 === 0 ? 0.22 : -0.22),
      [0.85, 0.35, 0.95],
    );
  }

  const stripIndices = new Uint8Array(stripCols * 2 + 1);
  for (let i = 0; i < stripCols * 2; i++) stripIndices[i] = i;
  stripIndices[stripCols * 2] = 0xff;
  const fanList = [fanCenter];
  for (let i = 1; i <= fanSegs; i++) fanList.push(fanCenter + i);
  fanList.push(fanCenter + 1, 0xffff);
  const fanIndices = new Uint16Array(fanList);
  const loopIndices = new Uint32Array(loopSegs);
  for (let i = 0; i < loopSegs; i++) loopIndices[i] = loopBase + i;
  const stripIndicesU = new Uint32Array(stripLineSegs + 1);
  for (let i = 0; i < stripLineSegs; i++) stripIndicesU[i] = stripLineBase + i;
  stripIndicesU[stripLineSegs] = 0xffffffff;

  execChecked(
    doc,
    node,
    cmdBuf()
      .viewport(0, 0, WIDTH, HEIGHT)
      .disable(GL.DEPTH_TEST)
      .depthMask(false)
      .disable(GL.BLEND)
      .disable(GL.CULL_FACE)
      .useProgram(program)
      .bindVertexArray(vao)
      .bindBuffer(GL.ARRAY_BUFFER, vbo)
      .bufferData(GL.ARRAY_BUFFER, floatBytes(verts))
      .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, iboByte)
      .bufferData(GL.ELEMENT_ARRAY_BUFFER, stripIndices)
      .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, iboShort)
      .bufferData(GL.ELEMENT_ARRAY_BUFFER, new Uint8Array(fanIndices.buffer))
      .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, iboLoop)
      .bufferData(GL.ELEMENT_ARRAY_BUFFER, new Uint8Array(loopIndices.buffer))
      .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, iboStrip)
      .bufferData(GL.ELEMENT_ARRAY_BUFFER, new Uint8Array(stripIndicesU.buffer))
      .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, iboByte)
      .enableVertexAttribArray(aPos)
      .vertexAttribPointer(aPos, 2, GL.FLOAT, false, 20, 0)
      .enableVertexAttribArray(aColor)
      .vertexAttribPointer(aColor, 3, GL.FLOAT, false, 20, 8)
      .bindVertexArray(0)
      .finish(),
  );

  const cmds = cmdBuf()
    .viewport(0, 0, WIDTH, HEIGHT)
    .disable(GL.DEPTH_TEST)
    .depthMask(false)
    .clearColor(0.03, 0.03, 0.05, 1)
    .clear(GL.COLOR_BUFFER_BIT)
    .useProgram(program)
    .bindVertexArray(vao)
    .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, iboByte)
    .drawElements(TRIANGLE_STRIP, stripIndices.length, GL.UNSIGNED_BYTE, 0)
    .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, iboShort)
    .drawElements(TRIANGLE_FAN, fanIndices.length, GL.UNSIGNED_SHORT, 0)
    .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, iboLoop)
    .drawElements(LINE_LOOP, loopIndices.length, GL.UNSIGNED_INT, 0)
    .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, iboStrip)
    .drawElements(LINE_STRIP, stripIndicesU.length, GL.UNSIGNED_INT, 0)
    .finish();

  return glState("prim-strips-fans", doc, node, cmds, (d, n) => {
    const bg = pixel(d, n, 5, 5);
    check(bg.length === 4 && bg[3] === 255, "prim-strips-fans background");
    const countDrawn = (x, y, w, h) => {
      const px = d.webglReadPixels(n, x, y, w, h, GL.RGBA, GL.UNSIGNED_BYTE);
      let count = 0;
      for (let i = 0; i < px.length; i += 4) {
        if (px[i] !== bg[0] || px[i + 1] !== bg[1] || px[i + 2] !== bg[2]) count++;
      }
      return count;
    };
    check(countDrawn(0, 160, WIDTH, 160) > 500, "prim-strips-fans strip missing");
    check(countDrawn(10, 10, 280, 200) > 500, "prim-strips-fans fan missing");
    check(countDrawn(400, 10, 240, 200) > 50, "prim-strips-fans line loop missing");
    check(countDrawn(0, 360, WIDTH, 120) > 50, "prim-strips-fans line strip missing");
  });
}

// -- webgl.vertex-packed-attribs ---------------------------------------------------------

const PACKED_ATTR_VS = `#version 300 es
precision highp float;
precision highp int;
layout(location = 0) in vec3 aPos;
layout(location = 1) in vec4 aColor;
layout(location = 2) in vec3 aNrm;
layout(location = 3) in vec4 aPacked10;
layout(location = 4) in vec4 aPackedSigned;
layout(location = 5) in vec2 aUv;
layout(location = 6) in uvec4 aUInt;
layout(location = 7) in ivec4 aInt;
uniform mat4 uMvp;
out vec4 vColor;
out vec2 vUv;
out float vMix;
void main() {
  vec3 p = aPos + aNrm * 0.08
         + vec3((float(aUInt.x) - 128.0) / 1024.0, (float(aInt.y) - 6.0) / 512.0, 0.0);
  float intMix = (float(aUInt.w) / 255.0) * 0.5
               + float(aInt.x + 4) * 0.05
               + float(aUInt.y) * 0.002;
  vec3 col = aColor.rgb * aPacked10.rgb * (0.7 + 0.3 * aPackedSigned.r);
  col += vec3(0.05 * float(aInt.z), 0.1 * intMix, 0.2 * aPackedSigned.b);
  vColor = vec4(clamp(col, 0.0, 1.0), 1.0);
  vUv = aUv;
  vMix = intMix;
  gl_Position = uMvp * vec4(p, 1.0);
}`;

const PACKED_ATTR_FS = `#version 300 es
precision highp float;
in vec4 vColor;
in vec2 vUv;
in float vMix;
out vec4 fragColor;
void main() {
  vec2 p = vUv * 2.0 - 1.0;
  float band = 0.75 + 0.25 * sin(p.x * 6.0 + vMix * 8.0);
  fragColor = vec4(vColor.rgb * band, 1.0);
}`;

function vertexPackedAttribsState() {
  const { doc, node } = glDocument(WIDTH, HEIGHT, { webgl2: true });
  const program = glProgram(doc, node, PACKED_ATTR_VS, PACKED_ATTR_FS);
  const vbo = glBuffer(doc, node);
  const ibo = glBuffer(doc, node);
  const vao = glCreateObj(doc, node, OBJ.VERTEX_ARRAY, 0);
  const uMvp = uniformLocation(doc, node, program, "uMvp");
  const stride = 48;
  const quads = 16;
  const bytes = new Uint8Array(quads * 6 * stride);
  const view = new DataView(bytes.buffer);
  const corners = [
    [-1, -1],
    [1, -1],
    [-1, 1],
    [1, -1],
    [1, 1],
    [-1, 1],
  ];
  const halfBits = [0x0000, 0x3c00];
  for (let q = 0; q < quads; q++) {
    const col = q % 4;
    const row = Math.floor(q / 4);
    const cx = -0.72 + col * 0.48;
    const cy = -0.72 + row * 0.48;
    const half = 0.2;
    for (let k = 0; k < 6; k++) {
      const base = (q * 6 + k) * stride;
      const x = cx + corners[k][0] * half;
      const y = cy + corners[k][1] * half;
      view.setFloat32(base, x, true);
      view.setFloat32(base + 4, y, true);
      view.setFloat32(base + 8, 0, true);
      view.setUint8(base + 12, 255);
      view.setUint8(base + 13, 110 + q * 8);
      view.setUint8(base + 14, 50 + q * 10);
      view.setUint8(base + 15, 255);
      view.setInt16(base + 16, col < 2 ? 8192 : -8192, true);
      view.setInt16(base + 18, 16384, true);
      view.setInt16(base + 20, 16384, true);
      const packed10 = 1023 | ((500 + q * 30) << 10) | (300 << 20) | (3 << 30);
      view.setUint32(base + 24, packed10 >>> 0, true);
      const sr = (400 + q * 30) & 0x3ff;
      const sg = 0x300;
      const sb = 0x100;
      const sa = 1;
      const packedSigned = (sr | (sg << 10) | (sb << 20) | (sa << 30)) >>> 0;
      view.setUint32(base + 28, packedSigned, true);
      view.setUint16(base + 32, corners[k][0] > 0 ? halfBits[1] : halfBits[0], true);
      view.setUint16(base + 34, corners[k][1] > 0 ? halfBits[1] : halfBits[0], true);
      view.setUint8(base + 36, 128 + q * 6);
      view.setUint8(base + 37, 64);
      view.setUint8(base + 38, 32);
      view.setUint8(base + 39, 255);
      view.setInt16(base + 40, -4 + (q % 8), true);
      view.setInt16(base + 42, 6, true);
      view.setInt16(base + 44, 2, true);
      view.setInt16(base + 46, 1, true);
    }
  }
  const indices = new Uint16Array(quads * 6);
  for (let i = 0; i < indices.length; i++) indices[i] = i;
  execChecked(
    doc,
    node,
    concatCmds(
      cmdBuf()
        .viewport(0, 0, WIDTH, HEIGHT)
        .disable(GL.DEPTH_TEST)
        .depthMask(false)
        .disable(GL.BLEND)
        .useProgram(program)
        .bindVertexArray(vao)
        .bindBuffer(GL.ARRAY_BUFFER, vbo)
        .bufferData(GL.ARRAY_BUFFER, bytes)
        .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, ibo)
        .bufferData(GL.ELEMENT_ARRAY_BUFFER, new Uint8Array(indices.buffer))
        .bindBuffer(GL.ARRAY_BUFFER, vbo)
        .enableVertexAttribArray(0)
        .vertexAttribPointer(0, 3, GL.FLOAT, false, stride, 0)
        .enableVertexAttribArray(1)
        .vertexAttribPointer(1, 4, GL.UNSIGNED_BYTE, true, stride, 12)
        .enableVertexAttribArray(2)
        .vertexAttribPointer(2, 3, SHORT, true, stride, 16)
        .enableVertexAttribArray(3)
        .vertexAttribPointer(3, 4, UNSIGNED_INT_2_10_10_10_REV, true, stride, 24)
        .enableVertexAttribArray(4)
        .vertexAttribPointer(4, 4, INT_2_10_10_10_REV, true, stride, 28)
        .enableVertexAttribArray(5)
        .vertexAttribPointer(5, 2, GL.HALF_FLOAT, false, stride, 32)
        .enableVertexAttribArray(6)
        .enableVertexAttribArray(7)
        .finish(),
      cmdVertexAttribIPointer(6, 4, GL.UNSIGNED_BYTE, stride, 36),
      cmdVertexAttribIPointer(7, 4, SHORT, stride, 40),
      cmdBuf().uniformMatrix4fv(uMvp, false, IDENTITY4).bindVertexArray(0).finish(),
    ),
  );

  const cmds = cmdBuf()
    .viewport(0, 0, WIDTH, HEIGHT)
    .disable(GL.DEPTH_TEST)
    .depthMask(false)
    .clearColor(0.02, 0.02, 0.04, 1)
    .clear(GL.COLOR_BUFFER_BIT)
    .useProgram(program)
    .bindVertexArray(vao)
    .drawElements(GL.TRIANGLES, indices.length, GL.UNSIGNED_SHORT, 0)
    .finish();

  return glState("vertex-packed-attribs", doc, node, cmds, (d, n) => {
    const bg = pixel(d, n, 5, 5);
    const samples = [
      pixel(d, n, 90, 413),
      pixel(d, n, 243, 298),
      pixel(d, n, 397, 182),
      pixel(d, n, 550, 67),
    ];
    for (const p of samples) {
      check(p.length === 4 && p[3] === 255, "vertex-packed-attribs readPixels");
      check(!samePixel(p, bg), "vertex-packed-attribs blank quad");
    }
    const unique = new Set(samples.map((p) => `${p[0]},${p[1]},${p[2]}`));
    check(unique.size >= 3, "vertex-packed-attribs flat");
  });
}

// -- webgl.ubo-heavy-switch --------------------------------------------------------------

const UBO_VS = `#version 300 es
precision highp float;
layout(location = 0) in vec2 aPos;
layout(std140) uniform Block0 {
  mat4 uMvp;
  vec4 uTint;
} b0;
layout(std140) uniform Block1 {
  mat4 uModel;
  vec4 uOffset;
} b1;
out vec4 vTint;
out vec2 vLocal;
void main() {
  vec4 world = b1.uModel * vec4(aPos, 0.0, 1.0) + b1.uOffset;
  gl_Position = b0.uMvp * world;
  vTint = b0.uTint;
  vLocal = aPos;
}`;

const UBO_FS = `#version 300 es
precision highp float;
struct Light {
  vec4 color;
  vec4 dir;
};
layout(std140) uniform Block2 {
  Light lights[2];
} b2;
layout(std140) uniform Block3 {
  vec4 weights[4];
} b3;
layout(std140) uniform Block4 {
  mat4 uProj;
} b4;
layout(std140) uniform Block5 {
  mat3 uNormalMat;
  vec4 uColor;
} b5;
layout(std140) uniform Block6 {
  vec2 uUvScale;
  vec4 uBias;
} b6;
layout(std140) uniform Block7 {
  vec4 uAccent;
} b7;
in vec4 vTint;
in vec2 vLocal;
out vec4 fragColor;
void main() {
  Light l0 = b2.lights[0];
  Light l1 = b2.lights[1];
  vec3 n = b5.uNormalMat * vec3(vLocal, 1.0);
  float wsum = b3.weights[0].x + b3.weights[1].y + b3.weights[2].z + b3.weights[3].w;
  vec3 proj = (b4.uProj * vec4(vLocal, 0.0, 1.0)).xyz;
  vec2 uv = vLocal * b6.uUvScale + b6.uBias.xy;
  float ndl = clamp(dot(n, l0.dir.xyz), 0.0, 1.0);
  float wave = fract(uv.x * 0.7 + proj.x * 0.25);
  vec3 col = vTint.rgb * b5.uColor.rgb * (0.35 + 0.65 * wsum)
           + l0.color.rgb * ndl * 0.6
           + l1.color.rgb * wave * 0.4
           + b7.uAccent.rgb * 0.25;
  fragColor = vec4(clamp(col, 0.0, 1.0), 1.0);
}`;

function setIdentity(arr, offset) {
  arr.fill(0, offset, offset + 16);
  arr[offset] = 1;
  arr[offset + 5] = 1;
  arr[offset + 10] = 1;
  arr[offset + 15] = 1;
}

function uboHeavySwitchState() {
  const { doc, node } = glDocument(WIDTH, HEIGHT, { webgl2: true });
  const program = glProgram(doc, node, UBO_VS, UBO_FS);
  const blocks = [];
  for (let i = 0; i < 8; i++) {
    const index = doc.webglGetUniformBlockIndex(node, program, `Block${i}`);
    check(index !== 0xffffffff, `ubo-heavy-switch missing Block${i}`);
    blocks.push(index);
  }
  const ubos = [];
  for (let i = 0; i < 8; i++) ubos.push(glBuffer(doc, node));
  const vbo = glBuffer(doc, node);
  const vao = glCreateObj(doc, node, OBJ.VERTEX_ARRAY, 0);
  const aPos = attribLocation(doc, node, program, "aPos");

  const quads = 60;
  const verts = new Float32Array(quads * 6 * 2);
  let v = 0;
  for (let i = 0; i < quads; i++) {
    const col = i % 10;
    const row = Math.floor(i / 10);
    const x0 = -1 + col * 0.2;
    const x1 = x0 + 0.2;
    const y0 = -1 + row * (2 / 6);
    const y1 = y0 + 2 / 6;
    for (const [x, y] of [
      [x0, y0],
      [x1, y0],
      [x0, y1],
      [x1, y0],
      [x1, y1],
      [x0, y1],
    ]) {
      verts[v++] = x;
      verts[v++] = y;
    }
  }

  const uboData = [];
  for (let i = 0; i < 8; i++) {
    const data = new Float32Array(256);
    for (let s = 0; s < 4; s++) {
      const base = s * 64;
      if (i === 0) {
        setIdentity(data, base);
        data.set([0.55 + 0.12 * s, 0.35, 0.8 - 0.15 * s, 1], base + 16);
      } else if (i === 1) {
        setIdentity(data, base);
        data.set([0.02 * s, -0.015 * s, 0, 0], base + 16);
      } else if (i === 2) {
        data.set([0.9, 0.3 + 0.15 * s, 0.25, 1, 0.35, 0.7, 0.55, 0], base);
        data.set([0.25, 0.5, 0.9 - 0.1 * s, 1, -0.4, 0.5, 0.75, 0], base + 8);
      } else if (i === 3) {
        data.set([0.25 + 0.1 * s, 0, 0, 0, 0, 0.5 + 0.08 * s, 0, 0], base);
        data.set([0, 0, 0.4 + 0.12 * s, 0, 0, 0, 0, 0.7 + 0.05 * s], base + 8);
      } else if (i === 4) {
        setIdentity(data, base);
      } else if (i === 5) {
        data[base] = 1;
        data[base + 4] = 1;
        data[base + 8] = 1;
        data[base + 1] = 0.15 * s;
        data[base + 5] = 0.15;
        data[base + 9] = 0.1;
        data.set([0.4 + 0.1 * s, 0.8 - 0.1 * s, 0.5, 1], base + 12);
      } else if (i === 6) {
        data.set([1.0 + 0.5 * s, 1.2], base);
        data.set([0.1 * s, 0.05 * s, 0, 0], base + 4);
      } else {
        data.set([0.3 + 0.1 * s, 0.55, 0.25 + 0.1 * s, 1], base);
      }
    }
    uboData.push(data);
  }

  const setup = cmdBuf()
    .viewport(0, 0, WIDTH, HEIGHT)
    .disable(GL.DEPTH_TEST)
    .depthMask(false)
    .disable(GL.BLEND)
    .useProgram(program)
    .bindVertexArray(vao)
    .bindBuffer(GL.ARRAY_BUFFER, vbo)
    .bufferData(GL.ARRAY_BUFFER, floatBytes(verts))
    .enableVertexAttribArray(aPos)
    .vertexAttribPointer(aPos, 2, GL.FLOAT, false, 8, 0)
    .bindVertexArray(0);
  for (let i = 0; i < 8; i++) {
    setup
      .bindBuffer(GL.UNIFORM_BUFFER, ubos[i])
      .bufferData(GL.UNIFORM_BUFFER, floatBytes(uboData[i]))
      .uniformBlockBinding(program, blocks[i], i);
  }
  execChecked(doc, node, setup.finish());

  const cmds = cmdBuf()
    .viewport(0, 0, WIDTH, HEIGHT)
    .disable(GL.DEPTH_TEST)
    .depthMask(false)
    .clearColor(0.02, 0.02, 0.05, 1)
    .clear(GL.COLOR_BUFFER_BIT)
    .useProgram(program)
    .bindVertexArray(vao);
  for (let i = 0; i < quads; i++) {
    for (let blk = 0; blk < 8; blk++) {
      const slice = (i + blk * 3) % 4;
      cmds.bindBufferRange(GL.UNIFORM_BUFFER, blk, ubos[blk], slice * 256, 256);
    }
    cmds.drawArrays(GL.TRIANGLES, i * 6, 6);
  }
  const finished = cmds.finish();

  return glState("ubo-heavy-switch", doc, node, finished, (d, n) => {
    const bg = pixel(d, n, 5, 5);
    const samples = [
      pixel(d, n, 320, 240),
      pixel(d, n, 96, 80),
      pixel(d, n, 544, 400),
      pixel(d, n, 224, 320),
    ];
    for (const p of samples) {
      check(p.length === 4 && p[3] === 255, "ubo-heavy-switch readPixels");
      check(!samePixel(p, bg), "ubo-heavy-switch blank tile");
    }
    const unique = new Set(samples.map((p) => `${p[0]},${p[1]},${p[2]}`));
    check(unique.size >= 3, "ubo-heavy-switch flat");
  });
}

// -- webgl.copytex-blit-msaa -------------------------------------------------------------

const BLIT_SCENE_VS = `#version 300 es
precision highp float;
layout(location = 0) in vec3 aPos;
layout(location = 1) in vec3 aNormal;
uniform mat4 uMvp;
uniform mat4 uModel;
out vec3 vNormal;
out vec3 vWorld;
void main() {
  vec4 world = uModel * vec4(aPos, 1.0);
  vWorld = world.xyz;
  vNormal = mat3(uModel) * aNormal;
  gl_Position = uMvp * world;
}`;

const BLIT_SCENE_FS = `#version 300 es
precision highp float;
in vec3 vNormal;
in vec3 vWorld;
uniform vec4 uColor;
out vec4 fragColor;
void main() {
  vec3 N = normalize(vNormal);
  vec3 L = normalize(vec3(1.2, 1.8, 2.5) - vWorld);
  vec3 V = normalize(vec3(0.0, 0.0, 3.0) - vWorld);
  vec3 H = normalize(L + V);
  float diff = max(dot(N, L), 0.0);
  float spec = pow(max(dot(N, H), 0.0), 12.0);
  vec3 col = uColor.rgb * (0.25 + 0.75 * diff) + vec3(0.9) * spec * 0.5;
  fragColor = vec4(clamp(col, 0.0, 1.0), 1.0);
}`;

const BLIT_QUAD_FS = `#version 300 es
precision highp float;
in vec2 vUv;
uniform sampler2D uBase;
uniform sampler2D uCopy;
out vec4 fragColor;
void main() {
  vec4 base = texture(uBase, vUv);
  vec4 cp = texture(uCopy, vUv * 1.5 - 0.25);
  vec3 col = base.rgb * 0.8 + cp.rgb * 0.35 + vec3(0.05, 0.02, 0.02);
  fragColor = vec4(clamp(col, 0.0, 1.0), 1.0);
}`;

function copytexBlitMsaaState() {
  const { doc, node } = glDocument(WIDTH, HEIGHT, { webgl2: true });
  const sceneProgram = glProgram(doc, node, BLIT_SCENE_VS, BLIT_SCENE_FS);
  const quadProgram = glProgram(doc, node, MRT4_QUAD_VS, BLIT_QUAD_FS);
  const sphere = sphereGeometry(12, 12);
  const sphereVbo = glBuffer(doc, node);
  const sphereIbo = glBuffer(doc, node);
  const quadVbo = glBuffer(doc, node);
  const sphereVao = glCreateObj(doc, node, OBJ.VERTEX_ARRAY, 0);
  const quadVao = glCreateObj(doc, node, OBJ.VERTEX_ARRAY, 0);
  const aTex = glCreateObj(doc, node, OBJ.TEXTURE, 0);
  const bTex = glCreateObj(doc, node, OBJ.TEXTURE, 0);
  const copyTex = glCreateObj(doc, node, OBJ.TEXTURE, 0);
  const aDepth = glCreateObj(doc, node, OBJ.RENDERBUFFER, 0);
  const bDepth = glCreateObj(doc, node, OBJ.RENDERBUFFER, 0);
  const cColor = glCreateObj(doc, node, OBJ.RENDERBUFFER, 0);
  const cDepth = glCreateObj(doc, node, OBJ.RENDERBUFFER, 0);
  const aFbo = glCreateObj(doc, node, OBJ.FRAMEBUFFER, 0);
  const bFbo = glCreateObj(doc, node, OBJ.FRAMEBUFFER, 0);
  const cFbo = glCreateObj(doc, node, OBJ.FRAMEBUFFER, 0);

  const sPos = attribLocation(doc, node, sceneProgram, "aPos");
  const sNormal = attribLocation(doc, node, sceneProgram, "aNormal");
  const sMvp = uniformLocation(doc, node, sceneProgram, "uMvp");
  const sModel = uniformLocation(doc, node, sceneProgram, "uModel");
  const sColor = uniformLocation(doc, node, sceneProgram, "uColor");
  const qPos = attribLocation(doc, node, quadProgram, "aPos");
  const uBase = uniformLocation(doc, node, quadProgram, "uBase");
  const uCopy = uniformLocation(doc, node, quadProgram, "uCopy");

  const proj = perspective(Math.PI / 4, WIDTH / HEIGHT, 0.1, 100);
  const model1 = multiplyMat4(translation(-0.4, 0.1, -3.0), scaling(0.8, 0.8, 0.8));
  const model2 = multiplyMat4(translation(0.55, -0.15, -3.1), scaling(0.65, 0.65, 0.65));
  const modelC = multiplyMat4(translation(0.1, 0.0, -2.9), scaling(0.9, 0.9, 0.9));

  execChecked(
    doc,
    node,
    cmdBuf()
      .viewport(0, 0, WIDTH, HEIGHT)
      .disable(GL.DEPTH_TEST)
      .depthMask(false)
      .disable(GL.BLEND)
      .disable(GL.CULL_FACE)
      .activeTexture(GL.TEXTURE0)
      .bindTexture(GL.TEXTURE_2D, aTex)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MIN_FILTER, GL.LINEAR)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MAG_FILTER, GL.LINEAR)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_S, GL.CLAMP_TO_EDGE)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_T, GL.CLAMP_TO_EDGE)
      .texImage2D(GL.TEXTURE_2D, 0, GL.RGBA8, WIDTH, HEIGHT, null, {
        format: GL.RGBA,
        type: GL.UNSIGNED_BYTE,
      })
      .bindTexture(GL.TEXTURE_2D, bTex)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MIN_FILTER, GL.LINEAR)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MAG_FILTER, GL.LINEAR)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_S, GL.CLAMP_TO_EDGE)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_T, GL.CLAMP_TO_EDGE)
      .texImage2D(GL.TEXTURE_2D, 0, GL.RGBA8, WIDTH, HEIGHT, null, {
        format: GL.RGBA,
        type: GL.UNSIGNED_BYTE,
      })
      .bindTexture(GL.TEXTURE_2D, copyTex)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MIN_FILTER, GL.LINEAR)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MAG_FILTER, GL.LINEAR)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_S, GL.CLAMP_TO_EDGE)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_T, GL.CLAMP_TO_EDGE)
      .texImage2D(GL.TEXTURE_2D, 0, GL.RGBA8, 256, 256, null, {
        format: GL.RGBA,
        type: GL.UNSIGNED_BYTE,
      })
      .bindRenderbuffer(GL.RENDERBUFFER, aDepth)
      .renderbufferStorage(GL.RENDERBUFFER, GL.DEPTH_COMPONENT24, WIDTH, HEIGHT)
      .bindRenderbuffer(GL.RENDERBUFFER, bDepth)
      .renderbufferStorage(GL.RENDERBUFFER, GL.DEPTH_COMPONENT24, WIDTH, HEIGHT)
      .bindFramebuffer(GL.FRAMEBUFFER, aFbo)
      .framebufferTexture2D(GL.FRAMEBUFFER, GL.COLOR_ATTACHMENT0, GL.TEXTURE_2D, aTex, 0)
      .framebufferRenderbuffer(GL.FRAMEBUFFER, GL.DEPTH_ATTACHMENT, GL.RENDERBUFFER, aDepth)
      .bindFramebuffer(GL.FRAMEBUFFER, bFbo)
      .framebufferTexture2D(GL.FRAMEBUFFER, GL.COLOR_ATTACHMENT0, GL.TEXTURE_2D, bTex, 0)
      .framebufferRenderbuffer(GL.FRAMEBUFFER, GL.DEPTH_ATTACHMENT, GL.RENDERBUFFER, bDepth)
      .finish(),
  );
  execChecked(
    doc,
    node,
    concatCmds(
      cmdBuf().bindRenderbuffer(GL.RENDERBUFFER, cColor).finish(),
      cmdRenderbufferStorageMultisample(GL.RENDERBUFFER, 4, GL.RGBA8, 320, 240),
      cmdBuf().bindRenderbuffer(GL.RENDERBUFFER, cDepth).finish(),
      cmdRenderbufferStorageMultisample(GL.RENDERBUFFER, 4, GL.DEPTH_COMPONENT24, 320, 240),
      cmdBuf()
        .bindFramebuffer(GL.FRAMEBUFFER, cFbo)
        .framebufferRenderbuffer(
          GL.FRAMEBUFFER,
          GL.COLOR_ATTACHMENT0,
          GL.RENDERBUFFER,
          cColor,
        )
        .framebufferRenderbuffer(
          GL.FRAMEBUFFER,
          GL.DEPTH_ATTACHMENT,
          GL.RENDERBUFFER,
          cDepth,
        )
        .finish(),
    ),
  );
  for (const [label, fbo] of [
    ["a", aFbo],
    ["b", bFbo],
    ["c", cFbo],
  ]) {
    execChecked(doc, node, cmdBuf().bindFramebuffer(GL.FRAMEBUFFER, fbo).finish());
    check(
      doc.webglCheckFramebufferStatus(node, GL.FRAMEBUFFER) === GL.FRAMEBUFFER_COMPLETE,
      `copytex-blit-msaa fbo ${label} incomplete`,
    );
  }
  execChecked(
    doc,
    node,
    cmdBuf()
      .bindFramebuffer(GL.FRAMEBUFFER, 0)
      .bindVertexArray(sphereVao)
      .bindBuffer(GL.ARRAY_BUFFER, sphereVbo)
      .bufferData(GL.ARRAY_BUFFER, sphere.vertexBytes)
      .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, sphereIbo)
      .bufferData(GL.ELEMENT_ARRAY_BUFFER, sphere.indexBytes)
      .bindBuffer(GL.ARRAY_BUFFER, sphereVbo)
      .enableVertexAttribArray(sPos)
      .vertexAttribPointer(sPos, 3, GL.FLOAT, false, 24, 0)
      .enableVertexAttribArray(sNormal)
      .vertexAttribPointer(sNormal, 3, GL.FLOAT, false, 24, 12)
      .bindVertexArray(quadVao)
      .bindBuffer(GL.ARRAY_BUFFER, quadVbo)
      .bufferData(GL.ARRAY_BUFFER, QUAD_BYTES)
      .enableVertexAttribArray(qPos)
      .vertexAttribPointer(qPos, 2, GL.FLOAT, false, 8, 0)
      .bindVertexArray(0)
      .useProgram(sceneProgram)
      .uniformMatrix4fv(sMvp, false, proj)
      .useProgram(quadProgram)
      .uniform1iv(uBase, [0])
      .uniform1iv(uCopy, [1])
      .finish(),
  );

  const pre = cmdBuf()
    .bindFramebuffer(GL.FRAMEBUFFER, aFbo)
    .viewport(0, 0, WIDTH, HEIGHT)
    .enable(GL.DEPTH_TEST)
    .depthFunc(GL.LESS)
    .depthMask(true)
    .colorMask(true, true, true, true)
    .disable(GL.BLEND)
    .disable(GL.CULL_FACE)
    .disable(GL.SCISSOR_TEST)
    .clearColor(0.03, 0.04, 0.08, 1)
    .clearDepth(1)
    .clear(GL.COLOR_BUFFER_BIT | GL.DEPTH_BUFFER_BIT)
    .useProgram(sceneProgram)
    .bindVertexArray(sphereVao)
    .uniform4fv(sColor, [0.85, 0.45, 0.2, 1])
    .uniformMatrix4fv(sModel, false, model1)
    .drawElements(GL.TRIANGLES, sphere.indexCount, GL.UNSIGNED_SHORT, 0)
    .uniform4fv(sColor, [0.25, 0.55, 0.9, 1])
    .uniformMatrix4fv(sModel, false, model2)
    .drawElements(GL.TRIANGLES, sphere.indexCount, GL.UNSIGNED_SHORT, 0)
    .enable(GL.SCISSOR_TEST)
    .scissor(0, 0, WIDTH, 300)
    .bindFramebuffer(GL.READ_FRAMEBUFFER, aFbo)
    .bindFramebuffer(GL.DRAW_FRAMEBUFFER, bFbo)
    .blitFramebuffer(
      [0, 0, WIDTH, HEIGHT],
      [0, HEIGHT, WIDTH, 0],
      GL.COLOR_BUFFER_BIT | GL.DEPTH_BUFFER_BIT,
      GL.NEAREST,
    )
    .disable(GL.SCISSOR_TEST)
    .blitFramebuffer(
      [0, 0, WIDTH, HEIGHT],
      [0, 0, 320, 240],
      GL.COLOR_BUFFER_BIT,
      GL.LINEAR,
    )
    .bindFramebuffer(GL.FRAMEBUFFER, cFbo)
    .viewport(0, 0, 320, 240)
    .enable(GL.DEPTH_TEST)
    .depthMask(true)
    .clearColor(0.08, 0.12, 0.05, 1)
    .clearDepth(1)
    .clear(GL.COLOR_BUFFER_BIT | GL.DEPTH_BUFFER_BIT)
    .useProgram(sceneProgram)
    .bindVertexArray(sphereVao)
    .uniform4fv(sColor, [0.4, 0.9, 0.35, 1])
    .uniformMatrix4fv(sModel, false, modelC)
    .drawElements(GL.TRIANGLES, sphere.indexCount, GL.UNSIGNED_SHORT, 0)
    .bindFramebuffer(GL.READ_FRAMEBUFFER, cFbo)
    .bindFramebuffer(GL.DRAW_FRAMEBUFFER, bFbo)
    .blitFramebuffer(
      [0, 0, 320, 240],
      [320, 240, 640, 480],
      GL.COLOR_BUFFER_BIT,
      GL.NEAREST,
    )
    .bindFramebuffer(GL.READ_FRAMEBUFFER, aFbo)
    .activeTexture(GL.TEXTURE1)
    .bindTexture(GL.TEXTURE_2D, copyTex)
    .finish();
  const post = cmdBuf()
    .bindFramebuffer(GL.FRAMEBUFFER, 0)
    .viewport(0, 0, WIDTH, HEIGHT)
    .disable(GL.DEPTH_TEST)
    .disable(GL.SCISSOR_TEST)
    .depthMask(false)
    .disable(GL.BLEND)
    .clearColor(0.01, 0.01, 0.02, 1)
    .clear(GL.COLOR_BUFFER_BIT)
    .activeTexture(GL.TEXTURE0)
    .bindTexture(GL.TEXTURE_2D, bTex)
    .activeTexture(GL.TEXTURE1)
    .bindTexture(GL.TEXTURE_2D, copyTex)
    .useProgram(quadProgram)
    .bindVertexArray(quadVao)
    .drawArrays(GL.TRIANGLES, 0, 6)
    .finish();
  const cmds = concatCmds(
    pre,
    cmdCopyTexSubImage2D(GL.TEXTURE_2D, 0, 0, 0, 0, 0, 256, 256),
    post,
  );

  return glState("copytex-blit-msaa", doc, node, cmds, (d, n) => {
    const bg = pixel(d, n, 5, 5);
    const samples = [
      pixel(d, n, 320, 240),
      pixel(d, n, 160, 120),
      pixel(d, n, 480, 360),
      pixel(d, n, 560, 420),
    ];
    for (const p of samples) {
      check(p.length === 4 && p[3] === 255, "copytex-blit-msaa readPixels");
      check(!samePixel(p, bg), "copytex-blit-msaa blank sample");
    }
    const unique = new Set(samples.map((p) => `${p[0]},${p[1]},${p[2]}`));
    check(unique.size >= 3, "copytex-blit-msaa flat");
  });
}

// -- webgl.discard-fragdepth-z -----------------------------------------------------------

const DISCARD_Z_VS = `#version 300 es
precision highp float;
layout(location = 0) in vec3 aPos;
layout(location = 1) in vec3 aColor;
layout(location = 2) in float aDepth;
uniform float uDepthBias;
out vec3 vColor;
out float vDepth;
out vec2 vLocal;
void main() {
  vColor = aColor;
  vDepth = clamp(aDepth + uDepthBias, 0.0, 1.0);
  vLocal = aPos.xy;
  gl_Position = vec4(aPos.xy, 0.0, 1.0);
}`;

const DISCARD_Z_FS = `#version 300 es
precision highp float;
in vec3 vColor;
in float vDepth;
in vec2 vLocal;
uniform float uCut;
uniform vec3 uTint;
out vec4 fragColor;
void main() {
  float r2 = dot(vLocal, vLocal);
  if (r2 > uCut) discard;
  gl_FragDepth = vDepth;
  float shade = 0.7 + 0.3 * vLocal.x - 0.2 * vLocal.y;
  fragColor = vec4(clamp(vColor * shade * uTint, 0.0, 1.0), 1.0);
}`;

function discardFragdepthZState() {
  const { doc, node } = glDocument(WIDTH, HEIGHT, { webgl2: true, stencil: true });
  const program = glProgram(doc, node, DISCARD_Z_VS, DISCARD_Z_FS);
  const vbo = glBuffer(doc, node);
  const vao = glCreateObj(doc, node, OBJ.VERTEX_ARRAY, 0);
  const aPos = attribLocation(doc, node, program, "aPos");
  const aColor = attribLocation(doc, node, program, "aColor");
  const aDepth = attribLocation(doc, node, program, "aDepth");
  const uDepthBias = uniformLocation(doc, node, program, "uDepthBias");
  const uCut = uniformLocation(doc, node, program, "uCut");
  const uTint = uniformLocation(doc, node, program, "uTint");
  const cols = 3;
  const rows = 4;
  const verts = new Float32Array(cols * rows * 6 * 7);
  let v = 0;
  const put = (x, y, r, g, b, depth) => {
    verts[v++] = x;
    verts[v++] = y;
    verts[v++] = 0;
    verts[v++] = r;
    verts[v++] = g;
    verts[v++] = b;
    verts[v++] = depth;
  };
  const halfSpan = 0.42;
  for (let row = 0; row < rows; row++) {
    const y0 = -halfSpan + (row * 2 * halfSpan) / rows;
    const y1 = -halfSpan + ((row + 1) * 2 * halfSpan) / rows;
    for (let col = 0; col < cols; col++) {
      const x0 = -halfSpan + (col * 2 * halfSpan) / cols;
      const x1 = -halfSpan + ((col + 1) * 2 * halfSpan) / cols;
      const r = 0.85;
      const g = 0.3 + 0.55 * (col / (cols - 1));
      const b = 0.2 + 0.4 * (row / (rows - 1));
      const depth = 0.35 + 0.02 * (col + row);
      put(x0, y0, r, g, b, depth);
      put(x1, y0, r, g, b, depth);
      put(x0, y1, r, g, b, depth);
      put(x1, y0, r, g, b, depth);
      put(x1, y1, r, g, b, depth);
      put(x0, y1, r, g, b, depth);
    }
  }
  const stride = 28;
  execChecked(
    doc,
    node,
    cmdBuf()
      .viewport(0, 0, WIDTH, HEIGHT)
      .disable(GL.BLEND)
      .disable(GL.CULL_FACE)
      .disable(GL.SCISSOR_TEST)
      .useProgram(program)
      .bindVertexArray(vao)
      .bindBuffer(GL.ARRAY_BUFFER, vbo)
      .bufferData(GL.ARRAY_BUFFER, floatBytes(verts))
      .enableVertexAttribArray(aPos)
      .vertexAttribPointer(aPos, 3, GL.FLOAT, false, stride, 0)
      .enableVertexAttribArray(aColor)
      .vertexAttribPointer(aColor, 3, GL.FLOAT, false, stride, 12)
      .enableVertexAttribArray(aDepth)
      .vertexAttribPointer(aDepth, 1, GL.FLOAT, false, stride, 24)
      .bindVertexArray(0)
      .uniform1fv(uCut, [0.09])
      .finish(),
  );

  const count = cols * rows * 6;
  const cmds = cmdBuf()
    .viewport(0, 0, WIDTH, HEIGHT)
    .disable(GL.BLEND)
    .disable(GL.CULL_FACE)
    .disable(GL.SCISSOR_TEST)
    .enable(GL.DEPTH_TEST)
    .depthFunc(GL.LEQUAL)
    .depthMask(true)
    .colorMask(true, true, true, true)
    .enable(GL.STENCIL_TEST)
    .stencilMask(0xff)
    .clearColor(0.05, 0.02, 0.08, 1)
    .clearDepth(1)
    .clearStencil(0)
    .clear(GL.COLOR_BUFFER_BIT | GL.DEPTH_BUFFER_BIT | GL.STENCIL_BUFFER_BIT)
    .useProgram(program)
    .bindVertexArray(vao)
    .uniform1fv(uDepthBias, [0])
    .uniform3fv(uTint, [1.0, 0.85, 0.7])
    .stencilFunc(GL.ALWAYS, 1, 0xff)
    .stencilOp(GL.KEEP, GL.KEEP, GL.REPLACE)
    .drawArrays(GL.TRIANGLES, 0, count)
    .depthFunc(GREATER)
    .stencilFunc(GL.EQUAL, 1, 0xff)
    .stencilOp(GL.KEEP, GL.KEEP, GL.KEEP)
    .stencilMask(0)
    .uniform1fv(uDepthBias, [0.45])
    .uniform3fv(uTint, [0.4, 0.7, 1.0])
    .drawArrays(GL.TRIANGLES, 0, count)
    .finish();

  return glState("discard-fragdepth-z", doc, node, cmds, (d, n) => {
    const center = pixel(d, n, 320, 240);
    const edge = pixel(d, n, 5, 5);
    const side = pixel(d, n, 360, 270);
    for (const p of [center, edge, side]) check(p.length === 4, "discard-fragdepth-z readPixels");
    check(center[3] === 255 && edge[3] === 255, "discard-fragdepth-z alpha");
    check(!samePixel(center, edge), "discard-fragdepth-z did not draw");
    check(sumRgb(center) > 60, `discard-fragdepth-z center ${center.join(",")}`);
    check(!samePixel(center, side), "discard-fragdepth-z flat");
  });
}

// -- webgl.glsl-control-flow -------------------------------------------------------------

const CONTROL_FS = `#version 300 es
precision highp float;
precision highp int;
in vec2 vUv;
uniform float uPhase;
out vec4 fragColor;

struct Cell {
  vec4 base;
  vec3 accent;
  float gain;
};

void mutate(inout vec3 acc, float t, int mode) {
  if (mode == 0) {
    acc += vec3(0.10, 0.16, 0.22) * t;
  } else if (mode == 1) {
    acc *= 0.55 + 0.45 * fract(t * 3.0);
    acc += vec3(0.05, 0.09, 0.04) * t;
  } else {
    acc = mix(acc, vec3(0.85, 0.72, 0.35), 0.18 * t);
  }
}

float fold(float v, inout float acc) {
  acc += v * 0.25;
  return fract(v * 1.7 + 0.11);
}

void main() {
  vec2 p = vUv * 2.0 - 1.0;
  Cell cells[4];
  cells[0] = Cell(vec4(0.90, 0.24, 0.30, 1.0), vec3(0.20, 0.78, 0.42), 1.0);
  cells[1] = Cell(vec4(0.22, 0.80, 0.42, 1.0), vec3(0.35, 0.30, 0.92), 2.0);
  cells[2] = Cell(vec4(0.28, 0.40, 0.95, 1.0), vec3(0.92, 0.70, 0.22), 3.0);
  cells[3] = Cell(vec4(0.95, 0.76, 0.24, 1.0), vec3(0.80, 0.22, 0.68), 4.0);
  int idx = int(clamp(floor((p.x * 0.5 + 0.5) * 4.0), 0.0, 3.0));
  Cell cur = cells[idx];
  vec3 acc = cur.base.rgb;
  int mode = 0;
  switch (idx) {
    case 0:
      mode = 0;
      acc += vec3(0.04, 0.0, 0.0);
      break;
    case 1:
    case 2:
      mode = 1;
      acc += cur.accent * 0.12;
      break;
    default:
      mode = 2;
      acc += vec3(0.08, 0.08, 0.0);
      break;
  }
  float accFold = 0.0;
  float w = 0.0;
  int i = 0;
  while (i < 6) {
    i++;
    if (i == 3) continue;
    if (i == 6 && p.y > 0.35) break;
    float t = float(i) / 6.0 + 0.05 * p.x + 0.03 * uPhase;
    mutate(acc, t, (mode + i) % 3);
    w += fold(t + p.x * 0.2, accFold);
  }
  if (w > 3.0) {
    if (p.y > 0.0) {
      acc *= 1.08;
    } else {
      acc = mix(acc, cur.accent, 0.35);
    }
  } else if (w < 1.5) {
    acc *= 0.82;
  } else {
    acc += 0.08 * cur.gain;
  }
  mat3 m = mat3(1.0, 0.18 * p.x, 0.0,
                0.0, 1.0, 0.18 * p.y,
                0.12 * p.x, 0.0, 1.0);
  mat3 mt = transpose(m);
  float det = determinant(mt);
  mat2 m2 = mat2(cur.gain, 0.15, -0.15, cur.gain);
  mat2 inv2 = inverse(m2);
  vec2 q = inv2 * p;
  acc += vec3(q.x * 0.06, q.y * 0.06, 0.0) * det;
  acc += vec3(0.08, 0.06, 0.04) * accFold;
  acc = clamp(acc, 0.0, 1.0);
  fragColor = vec4(acc, 1.0);
}`;

function glslControlFlowState() {
  const { doc, node } = glDocument(WIDTH, HEIGHT, { webgl2: true });
  const program = glProgram(doc, node, MRT4_QUAD_VS, CONTROL_FS);
  const vbo = glBuffer(doc, node);
  const vao = glCreateObj(doc, node, OBJ.VERTEX_ARRAY, 0);
  const aPos = attribLocation(doc, node, program, "aPos");
  const uPhase = uniformLocation(doc, node, program, "uPhase");
  execChecked(
    doc,
    node,
    cmdBuf()
      .viewport(0, 0, WIDTH, HEIGHT)
      .disable(GL.DEPTH_TEST)
      .depthMask(false)
      .disable(GL.BLEND)
      .useProgram(program)
      .bindVertexArray(vao)
      .bindBuffer(GL.ARRAY_BUFFER, vbo)
      .bufferData(GL.ARRAY_BUFFER, QUAD_BYTES)
      .enableVertexAttribArray(aPos)
      .vertexAttribPointer(aPos, 2, GL.FLOAT, false, 8, 0)
      .bindVertexArray(0)
      .uniform1fv(uPhase, [1.3])
      .finish(),
  );
  const cmds = cmdBuf()
    .viewport(0, 0, WIDTH, HEIGHT)
    .disable(GL.DEPTH_TEST)
    .depthMask(false)
    .enable(GL.SCISSOR_TEST)
    .scissor(0, 0, 320, 240)
    .clearColor(0.02, 0.02, 0.04, 1)
    .clear(GL.COLOR_BUFFER_BIT)
    .useProgram(program)
    .bindVertexArray(vao)
    .drawArrays(GL.TRIANGLES, 0, 6)
    .disable(GL.SCISSOR_TEST)
    .finish();

  return glState("glsl-control-flow", doc, node, cmds, (d, n) => {
    const samples = [
      pixel(d, n, 40, 60),
      pixel(d, n, 120, 90),
      pixel(d, n, 200, 150),
      pixel(d, n, 280, 200),
    ];
    for (const p of samples) {
      check(p.length === 4 && p[3] === 255, "glsl-control-flow readPixels");
      check(sumRgb(p) > 30, `glsl-control-flow dark sample ${p.join(",")}`);
    }
    const unique = new Set(samples.map((p) => `${p[0]},${p[1]},${p[2]}`));
    check(unique.size >= 3, "glsl-control-flow flat");
  });
}

// -- webgl.glsl-int-bitwise --------------------------------------------------------------

const INT_BITS_FS = `#version 300 es
precision highp float;
precision highp int;
in vec2 vUv;
uniform float uSeed;
out vec4 fragColor;

void churn(inout uvec4 v, uint k) {
  v = (v << uvec4(3u, 5u, 7u, 9u)) ^ (v >> uvec4(1u, 2u, 3u, 4u));
  v = (v | uvec4(k)) + (v & uvec4(0x7FFF0000u));
}

void main() {
  ivec2 pix = ivec2(gl_FragCoord.xy);
  uint x = uint(pix.x) * 7477u ^ uint(pix.y) * 3931u ^ floatBitsToUint(uSeed);
  uvec4 v = uvec4(x, x ^ 0xBC000000u, x + 0x00FF00FFu, x << 4u);
  for (int i = 0; i < 2; i++) {
    churn(v, uint(i) * 7477u + 0x00FF00FFu);
    v.x = v.x ^ (~v.y);
    v.z = v.z ^ (v.w & 0x00FF00FFu);
  }
  ivec4 s = ivec4(v) >> ivec4(3, 5, 7, 11);
  s = (s << ivec4(2)) & ivec4(0x00FFFFFF);
  uvec4 bits = floatBitsToUint(vec4(vUv, float(v.x & 255u) * 0.00390625, 1.0));
  vec4 f = uintBitsToFloat((bits & uvec4(0x007FFFFFu)) | uvec4(0x3F800000u));
  int hp = packHalf2x16(vec2(vUv.x * 1.5 - 0.25, vUv.y * 1.5 - 0.25));
  vec2 uvh = unpackHalf2x16(hp);
  vec3 col = vec3(f.x - 1.0, f.y - 1.0, f.z - 1.0) * 0.55;
  col += vec3(
    abs(float(s.x & 255)) * 0.003,
    abs(float(s.y & 255)) * 0.003,
    float((s.z ^ s.w) & 255) * 0.003
  );
  col += vec3(uvh.x * 0.5 + 0.25, uvh.y * 0.5 + 0.25, 0.0) * 0.25;
  col = clamp(col, 0.0, 1.0);
  fragColor = vec4(col, 1.0);
}`;

function glslIntBitwiseState() {
  const { doc, node } = glDocument(WIDTH, HEIGHT, { webgl2: true });
  const program = glProgram(doc, node, MRT4_QUAD_VS, INT_BITS_FS);
  const vbo = glBuffer(doc, node);
  const vao = glCreateObj(doc, node, OBJ.VERTEX_ARRAY, 0);
  const aPos = attribLocation(doc, node, program, "aPos");
  const uSeed = uniformLocation(doc, node, program, "uSeed");
  execChecked(
    doc,
    node,
    cmdBuf()
      .viewport(0, 0, WIDTH, HEIGHT)
      .disable(GL.DEPTH_TEST)
      .depthMask(false)
      .disable(GL.BLEND)
      .useProgram(program)
      .bindVertexArray(vao)
      .bindBuffer(GL.ARRAY_BUFFER, vbo)
      .bufferData(GL.ARRAY_BUFFER, QUAD_BYTES)
      .enableVertexAttribArray(aPos)
      .vertexAttribPointer(aPos, 2, GL.FLOAT, false, 8, 0)
      .bindVertexArray(0)
      .uniform1fv(uSeed, [0.75])
      .finish(),
  );
  const cmds = cmdBuf()
    .viewport(0, 0, WIDTH, HEIGHT)
    .disable(GL.DEPTH_TEST)
    .depthMask(false)
    .enable(GL.SCISSOR_TEST)
    .scissor(0, 0, 200, 150)
    .clearColor(0.02, 0.02, 0.04, 1)
    .clear(GL.COLOR_BUFFER_BIT)
    .useProgram(program)
    .bindVertexArray(vao)
    .drawArrays(GL.TRIANGLES, 0, 6)
    .disable(GL.SCISSOR_TEST)
    .finish();

  return glState("glsl-int-bitwise", doc, node, cmds, (d, n) => {
    const samples = [
      pixel(d, n, 20, 30),
      pixel(d, n, 80, 60),
      pixel(d, n, 140, 100),
      pixel(d, n, 180, 130),
    ];
    for (const p of samples) {
      check(p.length === 4 && p[3] === 255, "glsl-int-bitwise readPixels");
      check(sumRgb(p) > 20, `glsl-int-bitwise dark sample ${p.join(",")}`);
    }
    const unique = new Set(samples.map((p) => `${p[0]},${p[1]},${p[2]}`));
    check(unique.size >= 3, "glsl-int-bitwise flat");
  });
}

// -- webgl.state-churn-multidraw ---------------------------------------------------------

const CHURN_VS = `#version 300 es
precision highp float;
layout(location = 0) in vec2 aPos;
layout(location = 1) in vec2 aUv;
out vec2 vUv;
void main() {
  vUv = aUv;
  gl_Position = vec4(aPos, 0.0, 1.0);
}`;

const CHURN_INST_VS = `#version 300 es
precision highp float;
layout(location = 0) in vec2 aPos;
layout(location = 1) in vec2 aUv;
out vec2 vUv;
out float vId;
void main() {
  float id = float(gl_InstanceID);
  vec2 p = aPos * (1.0 - 0.12 * id) + vec2(id * 0.08, -0.05 * id);
  vUv = aUv + id * 0.1;
  vId = id;
  gl_Position = vec4(p, 0.0, 1.0);
}`;

const CHURN_FS = `#version 300 es
precision highp float;
in vec2 vUv;
uniform sampler2D uTex;
out vec4 fragColor;
void main() {
  vec4 c = texture(uTex, vUv);
  fragColor = vec4(c.rgb, 0.85);
}`;

const CHURN_FS_WAVE = `#version 300 es
precision highp float;
in vec2 vUv;
uniform sampler2D uTex;
out vec4 fragColor;
void main() {
  vec4 c = texture(uTex, vUv * 2.0);
  float g = 0.5 + 0.5 * sin(vUv.x * 12.0 + vUv.y * 9.0);
  fragColor = vec4(c.rgb * g, 0.9);
}`;

const CHURN_FS_FLIP = `#version 300 es
precision highp float;
in vec2 vUv;
uniform sampler2D uTex;
out vec4 fragColor;
void main() {
  vec4 c = texture(uTex, vec2(vUv.x, 1.0 - vUv.y));
  fragColor = vec4(c.rgb * vec3(1.0, 0.7, 0.5), 0.75);
}`;

const CHURN_FS_INST = `#version 300 es
precision highp float;
in vec2 vUv;
in float vId;
uniform sampler2D uTex;
out vec4 fragColor;
void main() {
  vec4 c = texture(uTex, vUv);
  fragColor = vec4(c.rgb * (0.6 + 0.2 * vId), 0.9);
}`;

function stateChurnMultidrawState() {
  const { doc, node } = glDocument(WIDTH, HEIGHT, { webgl2: true });
  const programs = [
    glProgram(doc, node, CHURN_VS, CHURN_FS),
    glProgram(doc, node, CHURN_VS, CHURN_FS_WAVE),
    glProgram(doc, node, CHURN_VS, CHURN_FS_FLIP),
    glProgram(doc, node, CHURN_INST_VS, CHURN_FS_INST),
  ];
  const vaos = [];
  const vbos = [];
  const ibos = [];
  const verts = new Float32Array([
    -1, -1, 0, 0, 1, -1, 1, 0, -1, 1, 0, 1, 1, -1, 1, 0, 1, 1, 1, 1, -1, 1, 0, 1,
  ]);
  const indices = new Uint16Array([0, 1, 2, 1, 3, 2]);
  const quadVerts = new Float32Array(6 * 4);
  for (let i = 0; i < 6; i++) quadVerts.set(verts.subarray(i * 4, i * 4 + 4), i * 4);
  const setup = cmdBuf()
    .viewport(0, 0, WIDTH, HEIGHT)
    .disable(GL.DEPTH_TEST)
    .disable(GL.STENCIL_TEST)
    .depthMask(false);
  for (let i = 0; i < 4; i++) {
    const vao = glCreateObj(doc, node, OBJ.VERTEX_ARRAY, 0);
    const vbo = glBuffer(doc, node);
    const ibo = glBuffer(doc, node);
    vaos.push(vao);
    vbos.push(vbo);
    ibos.push(ibo);
    setup
      .bindVertexArray(vao)
      .bindBuffer(GL.ARRAY_BUFFER, vbo)
      .bufferData(GL.ARRAY_BUFFER, floatBytes(quadVerts))
      .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, ibo)
      .bufferData(GL.ELEMENT_ARRAY_BUFFER, new Uint8Array(indices.buffer))
      .bindBuffer(GL.ARRAY_BUFFER, vbo)
      .enableVertexAttribArray(0)
      .vertexAttribPointer(0, 2, GL.FLOAT, false, 16, 0)
      .enableVertexAttribArray(1)
      .vertexAttribPointer(1, 2, GL.FLOAT, false, 16, 8);
  }
  setup.bindVertexArray(0);
  for (let i = 0; i < 4; i++) {
    const loc = uniformLocation(doc, node, programs[i], "uTex");
    setup.useProgram(programs[i]).uniform1iv(loc, [0]);
  }
  const texColors = [
    [[235, 90, 60, 255], [60, 190, 120, 255]],
    [[70, 120, 235, 255], [240, 210, 70, 255]],
    [[200, 70, 210, 255], [60, 210, 210, 255]],
    [[240, 150, 60, 255], [90, 80, 200, 255]],
  ];
  const texs = [];
  for (let i = 0; i < 4; i++) {
    const tex = glCreateObj(doc, node, OBJ.TEXTURE, 0);
    texs.push(tex);
    const texels = checkerTexels(32, 32, 4, texColors[i][0], texColors[i][1]);
    setup
      .activeTexture(GL.TEXTURE0)
      .bindTexture(GL.TEXTURE_2D, tex)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MIN_FILTER, GL.NEAREST)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MAG_FILTER, GL.NEAREST)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_S, GL.REPEAT)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_T, GL.REPEAT)
      .texImage2D(GL.TEXTURE_2D, 0, GL.RGBA8, 32, 32, texels, {
        format: GL.RGBA,
        type: GL.UNSIGNED_BYTE,
      });
  }
  execChecked(doc, node, setup.finish());

  const blendPairs = [
    [GL.SRC_ALPHA, GL.ONE_MINUS_SRC_ALPHA],
    [GL.ONE, GL.ONE],
    [GL.SRC_ALPHA, GL.ONE],
    [GL.ONE_MINUS_SRC_ALPHA, GL.ONE],
  ];
  const steps = [];
  let b = cmdBuf()
    .viewport(0, 0, WIDTH, HEIGHT)
    .disable(GL.DEPTH_TEST)
    .disable(GL.STENCIL_TEST)
    .depthMask(false)
    .colorMask(true, true, true, true)
    .enable(GL.SCISSOR_TEST)
    .scissor(0, 0, WIDTH, HEIGHT)
    .clearColor(0.02, 0.02, 0.03, 1)
    .clear(GL.COLOR_BUFFER_BIT)
    .activeTexture(GL.TEXTURE0)
    .blendEquation(GL.FUNC_ADD);
  const total = 300;
  for (let i = 0; i < total; i++) {
    const col = i % 20;
    const row = Math.floor(i / 20);
    b.useProgram(programs[i % 4])
      .bindVertexArray(vaos[i % 4])
      .bindTexture(GL.TEXTURE_2D, texs[i % 4])
      .scissor(col * 32, row * 32, 32, 32)
      .colorMask(i % 11 !== 0, true, true, true)
      .enable(GL.BLEND)
      .blendFunc(blendPairs[i % 4][0], blendPairs[i % 4][1]);
    const mode = i % 4;
    if (mode === 0) b.enable(GL.CULL_FACE).cullFace(GL.BACK).frontFace(GL.CCW);
    else if (mode === 1) b.enable(GL.CULL_FACE).cullFace(GL.FRONT).frontFace(GL.CW);
    else if (mode === 2) b.disable(GL.CULL_FACE).frontFace(GL.CCW);
    else b.enable(GL.CULL_FACE).cullFace(GL.FRONT).frontFace(GL.CCW);
    if (i % 10 === 0) {
      steps.push({ bytes: b.finish() });
      steps.push({ range: true });
      b = cmdBuf();
    } else if (i % 10 === 5) {
      b.drawArraysInstanced(GL.TRIANGLES, 0, 6, 2);
    } else if (i % 2 === 0) {
      b.drawElements(GL.TRIANGLES, 6, GL.UNSIGNED_SHORT, 0);
    } else {
      b.drawArrays(GL.TRIANGLES, 0, 6);
    }
  }
  const tail = b.finish();
  if (tail.length > 0) steps.push({ bytes: tail });

  const state = {
    doc,
    node,
    steps,
    rc: -1,
    verify() {
      check(state.rc === 0, `state-churn-multidraw webglExec failed (${state.rc})`);
      const err = doc.webglGetError(node);
      check(err === 0, `state-churn-multidraw gl error 0x${err.toString(16)}`);
      const bg = pixel(doc, node, 112, 16);
      const samples = [
        pixel(doc, node, 16, 16),
        pixel(doc, node, 48, 16),
        pixel(doc, node, 80, 16),
      ];
      for (const p of samples) {
        check(p.length === 4, "state-churn-multidraw readPixels");
        check(!samePixel(p, bg), `state-churn-multidraw blank tile ${p.join(",")}`);
      }
      const unique = new Set(samples.map((p) => `${p[0]},${p[1]},${p[2]}`));
      check(unique.size >= 2, "state-churn-multidraw flat");
    },
  };
  return state;
}

/** Creates the twelve WebGL 2 API, format, shader and state-churn corpus cases.
 * @returns {object[]} */
export function createCorpusApiWebglCases() {
  const entries = [
    { name: "webgl.mrt-4attach-mixed", setup: mrt4AttachMixedState },
    { name: "webgl.tex-formats-packed", setup: texFormatsPackedState },
    { name: "webgl.tex-wrap-mirrored", setup: texWrapMirroredState },
    { name: "webgl.tex-npot-mips-bias", setup: texNpotMipsBiasState },
    { name: "webgl.prim-strips-fans", setup: primStripsFansState },
    { name: "webgl.vertex-packed-attribs", setup: vertexPackedAttribsState },
    { name: "webgl.ubo-heavy-switch", setup: uboHeavySwitchState },
    { name: "webgl.copytex-blit-msaa", setup: copytexBlitMsaaState },
    { name: "webgl.discard-fragdepth-z", setup: discardFragdepthZState },
    { name: "webgl.glsl-control-flow", setup: glslControlFlowState },
    { name: "webgl.glsl-int-bitwise", setup: glslIntBitwiseState },
    { name: "webgl.state-churn-multidraw", setup: stateChurnMultidrawState },
  ];
  return entries.map(({ name, setup, batch = 1, timing }) => ({
    name,
    fn: (state) => {
      if (state.steps) {
        let rc = 0;
        for (const step of state.steps) {
          if (step.bytes && step.bytes.length > 0) {
            rc = state.doc.webglExec(state.node, step.bytes);
            if (rc !== 0) break;
          }
          if (step.range) {
            state.doc.webglDrawRangeElements(
              state.node,
              GL.TRIANGLES,
              0,
              3,
              6,
              GL.UNSIGNED_SHORT,
              0,
            );
          }
        }
        state.rc = rc;
        return rc;
      }
      state.rc = state.doc.webglExec(state.node, state.cmds);
      return state.rc;
    },
    setup,
    batch,
    timing,
  }));
}

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import {
  GL,
  IDENTITY3,
  OBJ,
  attribLocation,
  check,
  cmdBuf,
  cubeFaceTexels,
  execChecked,
  floatBytes,
  glBuffer,
  glCreateObj,
  glDocument,
  glProgram,
  multiplyMat4,
  perspective,
  planeGridGeometry,
  rotationX,
  rotationY,
  sphereGeometry,
  translation,
  uniformLocation,
} from "./webgl-helpers.mjs";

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

function nearChannel(p, want, tol = 4) {
  return (
    Math.abs(p[0] - want[0]) <= tol &&
    Math.abs(p[1] - want[1]) <= tol &&
    Math.abs(p[2] - want[2]) <= tol &&
    p[3] === 255
  );
}

function glState(name, doc, node, cmds, verify) {
  const state = {
    doc,
    node,
    cmds,
    rc: -1,
    verify() {
      check(state.rc === 0, `${name} webglExec failed (${state.rc})`);
      verify(doc, node);
    },
  };
  return state;
}

function hasBytes(haystack, needle) {
  outer: for (let i = 0; i + needle.length <= haystack.length; i++) {
    for (let j = 0; j < needle.length; j++) {
      if (haystack[i + j] !== needle[j]) continue outer;
    }
    return true;
  }
  return false;
}

const KSC0_MAGIC = [0x4b, 0x53, 0x43, 0x30];
const QOI_MAGIC = [0x71, 0x6f, 0x69, 0x66];

function findQoi(bytes) {
  for (let i = 0; i + 12 <= bytes.length; i++) {
    let match = true;
    for (let j = 0; j < 4; j++) {
      if (bytes[i + j] !== QOI_MAGIC[j]) {
        match = false;
        break;
      }
    }
    if (!match) continue;
    const width =
      ((bytes[i + 4] << 24) | (bytes[i + 5] << 16) | (bytes[i + 6] << 8) | bytes[i + 7]) >>> 0;
    const height =
      ((bytes[i + 8] << 24) | (bytes[i + 9] << 16) | (bytes[i + 10] << 8) | bytes[i + 11]) >>> 0;
    return { width, height };
  }
  return null;
}

// -- webgl.skinned-mesh ------------------------------------------------------------------

const SKIN_VS = `precision highp float;
attribute vec3 aPos;
attribute vec3 aNormal;
attribute vec4 aBoneIds;
attribute vec4 aWeights;
uniform mat4 uMvp;
uniform mat4 uBones[4];
varying vec3 vNormal;
void main() {
  int b0 = int(aBoneIds.x);
  int b1 = int(aBoneIds.y);
  int b2 = int(aBoneIds.z);
  int b3 = int(aBoneIds.w);
  vec4 p = uBones[b0] * vec4(aPos, 1.0) * aWeights.x
         + uBones[b1] * vec4(aPos, 1.0) * aWeights.y
         + uBones[b2] * vec4(aPos, 1.0) * aWeights.z
         + uBones[b3] * vec4(aPos, 1.0) * aWeights.w;
  vec4 n = uBones[b0] * vec4(aNormal, 0.0) * aWeights.x
         + uBones[b1] * vec4(aNormal, 0.0) * aWeights.y
         + uBones[b2] * vec4(aNormal, 0.0) * aWeights.z
         + uBones[b3] * vec4(aNormal, 0.0) * aWeights.w;
  vNormal = n.xyz;
  gl_Position = uMvp * p;
}`;

const SKIN_FS = `precision mediump float;
varying vec3 vNormal;
uniform vec3 uLightDir;
void main() {
  vec3 N = normalize(vNormal);
  float diff = max(dot(N, normalize(uLightDir)), 0.0);
  vec3 base = vec3(0.25, 0.55, 0.85);
  gl_FragColor = vec4(base * (0.2 + 0.8 * diff), 1.0);
}`;

function skinWeights(x) {
  const d0 = Math.max(0, 1 - Math.abs(x + 0.75) * 1.4);
  const d1 = Math.max(0, 1 - Math.abs(x + 0.25) * 1.4);
  const d2 = Math.max(0, 1 - Math.abs(x - 0.25) * 1.4);
  const d3 = Math.max(0, 1 - Math.abs(x - 0.75) * 1.4);
  const sum = d0 + d1 + d2 + d3;
  return [d0 / sum, d1 / sum, d2 / sum, d3 / sum];
}

function skinMesh(cols, rows) {
  const verts = new Float32Array((cols + 1) * (rows + 1) * 14);
  let v = 0;
  for (let iy = 0; iy <= rows; iy++) {
    const y = (iy / rows) * 2 - 1;
    for (let ix = 0; ix <= cols; ix++) {
      const x = (ix / cols) * 2 - 1;
      const z = 0.22 * Math.sin(x * 3.0) * Math.cos(y * 3.0);
      const nx = -0.66 * Math.cos(x * 3.0) * Math.cos(y * 3.0);
      const ny = 0.66 * Math.sin(x * 3.0) * Math.sin(y * 3.0);
      const inv = 1 / Math.hypot(nx, ny, 1.0);
      const w = skinWeights(x);
      verts[v++] = x;
      verts[v++] = y;
      verts[v++] = z;
      verts[v++] = nx * inv;
      verts[v++] = ny * inv;
      verts[v++] = inv;
      verts[v++] = 0;
      verts[v++] = 1;
      verts[v++] = 2;
      verts[v++] = 3;
      verts[v++] = w[0];
      verts[v++] = w[1];
      verts[v++] = w[2];
      verts[v++] = w[3];
    }
  }
  const indices = new Uint16Array(cols * rows * 6);
  let k = 0;
  for (let iy = 0; iy < rows; iy++) {
    for (let ix = 0; ix < cols; ix++) {
      const a = iy * (cols + 1) + ix;
      const b = a + cols + 1;
      const c = a + 1;
      const d = b + 1;
      indices[k++] = a;
      indices[k++] = c;
      indices[k++] = b;
      indices[k++] = c;
      indices[k++] = d;
      indices[k++] = b;
    }
  }
  return {
    vertexBytes: new Uint8Array(verts.buffer, verts.byteOffset, verts.byteLength),
    indexBytes: new Uint8Array(indices.buffer, indices.byteOffset, indices.byteLength),
    indexCount: indices.length,
  };
}

function skinnedMeshState() {
  const { doc, node } = glDocument(800, 600);
  const program = glProgram(doc, node, SKIN_VS, SKIN_FS);
  const mesh = skinMesh(90, 90);
  const vbo = glBuffer(doc, node);
  const ibo = glBuffer(doc, node);
  const aPos = attribLocation(doc, node, program, "aPos");
  const aNormal = attribLocation(doc, node, program, "aNormal");
  const aBoneIds = attribLocation(doc, node, program, "aBoneIds");
  const aWeights = attribLocation(doc, node, program, "aWeights");
  const uMvp = uniformLocation(doc, node, program, "uMvp");
  const uBones = uniformLocation(doc, node, program, "uBones");
  const uLightDir = uniformLocation(doc, node, program, "uLightDir");
  const bones = new Float32Array(64);
  bones.set(translation(0, 0, 0), 0);
  bones.set(multiplyMat4(translation(0.06, 0.03, 0.05), rotationY(0.18)), 16);
  bones.set(multiplyMat4(translation(-0.05, 0.07, -0.04), rotationX(0.22)), 32);
  bones.set(multiplyMat4(translation(0.04, -0.06, 0.03), rotationY(-0.2)), 48);
  const model = multiplyMat4(
    translation(0, 0, -3),
    multiplyMat4(rotationY(0.3), scaling(1.15, 1.15, 1.15)),
  );
  const mvp = multiplyMat4(perspective(Math.PI / 4, 800 / 600, 0.1, 100), model);
  execChecked(
    doc,
    node,
    cmdBuf()
      .viewport(0, 0, 800, 600)
      .enable(GL.DEPTH_TEST)
      .depthFunc(GL.LESS)
      .depthMask(true)
      .enable(GL.CULL_FACE)
      .cullFace(GL.BACK)
      .frontFace(GL.CCW)
      .disable(GL.BLEND)
      .disable(GL.STENCIL_TEST)
      .disable(GL.SCISSOR_TEST)
      .colorMask(true, true, true, true)
      .clearColor(0.04, 0.05, 0.09, 1)
      .clearDepth(1)
      .useProgram(program)
      .bindBuffer(GL.ARRAY_BUFFER, vbo)
      .bufferData(GL.ARRAY_BUFFER, mesh.vertexBytes)
      .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, ibo)
      .bufferData(GL.ELEMENT_ARRAY_BUFFER, mesh.indexBytes)
      .bindBuffer(GL.ARRAY_BUFFER, vbo)
      .enableVertexAttribArray(aPos)
      .vertexAttribPointer(aPos, 3, GL.FLOAT, false, 56, 0)
      .enableVertexAttribArray(aNormal)
      .vertexAttribPointer(aNormal, 3, GL.FLOAT, false, 56, 12)
      .enableVertexAttribArray(aBoneIds)
      .vertexAttribPointer(aBoneIds, 4, GL.FLOAT, false, 56, 24)
      .enableVertexAttribArray(aWeights)
      .vertexAttribPointer(aWeights, 4, GL.FLOAT, false, 56, 40)
      .uniformMatrix4fv(uMvp, false, mvp)
      .uniformMatrix4fv(uBones, false, bones)
      .uniform3fv(uLightDir, [0.3, 0.6, 0.8])
      .finish(),
  );
  const cmds = cmdBuf()
    .disable(GL.BLEND)
    .disable(GL.STENCIL_TEST)
    .disable(GL.SCISSOR_TEST)
    .enable(GL.DEPTH_TEST)
    .depthFunc(GL.LESS)
    .depthMask(true)
    .enable(GL.CULL_FACE)
    .cullFace(GL.BACK)
    .frontFace(GL.CCW)
    .colorMask(true, true, true, true)
    .clearColor(0.04, 0.05, 0.09, 1)
    .clearDepth(1)
    .clear(GL.COLOR_BUFFER_BIT | GL.DEPTH_BUFFER_BIT)
    .useProgram(program)
    .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, ibo)
    .drawElements(GL.TRIANGLES, mesh.indexCount, GL.UNSIGNED_SHORT, 0)
    .finish();
  return glState("skinned-mesh", doc, node, cmds, (d, n) => {
    const center = pixel(d, n, 400, 300);
    const bg = pixel(d, n, 5, 5);
    check(center.length === 4 && bg.length === 4, "skinned readPixels");
    check(center[3] === 255 && bg[3] === 255, "skinned alpha");
    check(!samePixel(center, bg), "skinned did not draw");
    check(sumRgb(center) > 40, `skinned center ${center.join(",")}`);
    check(sumRgb(bg) < 60, `skinned background ${bg.join(",")}`);
  });
}

// -- webgl.sprite-batch ------------------------------------------------------------------

const SPRITE_VS = `precision highp float;
attribute vec2 aPos;
attribute vec2 aUv;
attribute vec4 aColor;
varying vec2 vUv;
varying vec4 vColor;
void main() {
  vUv = aUv;
  vColor = aColor;
  gl_Position = vec4(aPos, 0.0, 1.0);
}`;

const SPRITE_FS = `#extension GL_OES_standard_derivatives : enable
precision highp float;
varying vec2 vUv;
varying vec4 vColor;
uniform sampler2D uSprite;
void main() {
  vec2 p = vUv * 2.0 - 1.0;
  float r = length(p);
  float edge = max(fwidth(r), 0.001);
  float alpha = clamp((1.0 - r) / edge, 0.0, 1.0);
  vec4 tex = texture2D(uSprite, vUv);
  float glow = 0.8 + 0.2 * sin(gl_FragCoord.x * 0.05 + gl_FragCoord.y * 0.04);
  vec3 col = vColor.rgb * tex.rgb * glow;
  gl_FragColor = vec4(col, vColor.a) * alpha;
}`;

function hash01(i, salt) {
  let h = (i * 374761393 + salt * 668265263) >>> 0;
  h = ((h ^ (h >>> 13)) * 1274126177) >>> 0;
  return ((h ^ (h >>> 16)) >>> 0) / 4294967296;
}

function spriteTexels(size) {
  const texels = new Uint8Array(size * size * 4);
  for (let y = 0; y < size; y++) {
    for (let x = 0; x < size; x++) {
      const dx = ((x + 0.5) / size) * 2 - 1;
      const dy = ((y + 0.5) / size) * 2 - 1;
      const t = Math.max(0, 1 - Math.hypot(dx, dy));
      const o = (y * size + x) * 4;
      texels[o] = 235;
      texels[o + 1] = Math.round(140 + 115 * t);
      texels[o + 2] = Math.round(90 + 165 * t);
      texels[o + 3] = 255;
    }
  }
  return texels;
}

const SPRITE_QUADS = 1500;
const SPRITE_CORNERS = [
  [-1, -1],
  [1, -1],
  [1, 1],
  [-1, -1],
  [1, 1],
  [-1, 1],
];

function spriteVertices() {
  const verts = new Float32Array(SPRITE_QUADS * 6 * 8);
  for (let i = 0; i < SPRITE_QUADS; i++) {
    const angle = hash01(i, 1) * Math.PI * 2;
    const radius = Math.sqrt(hash01(i, 2)) * 0.34;
    const cx = Math.cos(angle) * radius;
    const cy = Math.sin(angle) * radius * 0.75;
    const halfW = 0.016 + hash01(i, 3) * 0.02;
    const halfH = 0.02 + hash01(i, 4) * 0.024;
    const r = 0.25 + 0.75 * hash01(i, 5);
    const g = 0.25 + 0.75 * hash01(i, 6);
    const b = 0.25 + 0.75 * hash01(i, 7);
    const a = 0.22 + 0.35 * hash01(i, 8);
    for (let k = 0; k < 6; k++) {
      const [sx, sy] = SPRITE_CORNERS[k];
      const o = (i * 6 + k) * 8;
      verts[o] = cx + sx * halfW;
      verts[o + 1] = cy + sy * halfH;
      verts[o + 2] = sx * 0.5 + 0.5;
      verts[o + 3] = sy * 0.5 + 0.5;
      verts[o + 4] = r;
      verts[o + 5] = g;
      verts[o + 6] = b;
      verts[o + 7] = a;
    }
  }
  return verts;
}

function spriteBatchState() {
  const { doc, node } = glDocument(800, 600);
  doc.webglEnableExtension(node, "OES_standard_derivatives");
  const program = glProgram(doc, node, SPRITE_VS, SPRITE_FS);
  const vbo = glBuffer(doc, node);
  const tex = glCreateObj(doc, node, OBJ.TEXTURE, 0);
  const aPos = attribLocation(doc, node, program, "aPos");
  const aUv = attribLocation(doc, node, program, "aUv");
  const aColor = attribLocation(doc, node, program, "aColor");
  const uSprite = uniformLocation(doc, node, program, "uSprite");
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
      .clearColor(0.05, 0.06, 0.1, 1)
      .useProgram(program)
      .bindBuffer(GL.ARRAY_BUFFER, vbo)
      .bufferData(GL.ARRAY_BUFFER, floatBytes(spriteVertices()))
      .enableVertexAttribArray(aPos)
      .vertexAttribPointer(aPos, 2, GL.FLOAT, false, 32, 0)
      .enableVertexAttribArray(aUv)
      .vertexAttribPointer(aUv, 2, GL.FLOAT, false, 32, 8)
      .enableVertexAttribArray(aColor)
      .vertexAttribPointer(aColor, 4, GL.FLOAT, false, 32, 16)
      .activeTexture(GL.TEXTURE0)
      .bindTexture(GL.TEXTURE_2D, tex)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MIN_FILTER, GL.LINEAR)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MAG_FILTER, GL.LINEAR)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_S, GL.CLAMP_TO_EDGE)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_T, GL.CLAMP_TO_EDGE)
      .texImage2D(GL.TEXTURE_2D, 0, GL.RGBA, 32, 32, spriteTexels(32))
      .uniform1iv(uSprite, [0])
      .finish(),
  );
  const cmds = cmdBuf()
    .disable(GL.DEPTH_TEST)
    .disable(GL.CULL_FACE)
    .disable(GL.STENCIL_TEST)
    .disable(GL.SCISSOR_TEST)
    .disable(GL.BLEND)
    .depthMask(false)
    .colorMask(true, true, true, true)
    .clearColor(0.05, 0.06, 0.1, 1)
    .clear(GL.COLOR_BUFFER_BIT)
    .enable(GL.BLEND)
    .blendFunc(GL.ONE, GL.ONE_MINUS_SRC_ALPHA)
    .blendEquation(GL.FUNC_ADD)
    .useProgram(program)
    .drawArrays(GL.TRIANGLES, 0, SPRITE_QUADS * 6)
    .finish();
  return glState("sprite-batch", doc, node, cmds, (d, n) => {
    const bg = pixel(d, n, 5, 5);
    check(bg.length === 4 && nearChannel(bg, [13, 15, 26]), `sprite background ${bg.join(",")}`);
    const samples = [
      [400, 300],
      [360, 280],
      [440, 320],
      [400, 335],
      [370, 270],
    ].map(([x, y]) => pixel(d, n, x, y));
    for (const p of samples) {
      check(p.length === 4 && p[3] === 255, "sprite readPixels");
      check(!samePixel(p, bg), `sprite matches background ${p.join(",")}`);
    }
    const unique = new Set(samples.map((p) => `${p[0]},${p[1]},${p[2]}`));
    check(unique.size >= 3, `sprite flat ${Array.from(unique).join(" ")}`);
  });
}

// -- webgl.srgb-mipmap-gen ---------------------------------------------------------------

const SRGB_VS = `#version 300 es
precision highp float;
layout(location = 0) in vec3 aPos;
layout(location = 1) in vec2 aUv;
uniform mat4 uMvp;
out vec2 vUv;
void main() {
  vUv = aUv;
  gl_Position = uMvp * vec4(aPos, 1.0);
}`;

const SRGB_FS = `#version 300 es
precision highp float;
in vec2 vUv;
uniform sampler2D uTex;
out vec4 fragColor;
void main() { fragColor = texture(uTex, vUv); }`;

const FETCH_VS = `#version 300 es
precision highp float;
layout(location = 0) in vec3 aPos;
void main() { gl_Position = vec4(aPos.xy, 0.0, 1.0); }`;

const FETCH_FS = `#version 300 es
precision highp float;
uniform highp sampler2D uTex;
out vec4 fragColor;
void main() {
  ivec2 p = ivec2(gl_FragCoord.xy);
  fragColor = vec4(texelFetch(uTex, p, 0).rgb, 1.0);
}`;

function stripeTexels(size, cell, colorA, colorB) {
  const texels = new Uint8Array(size * size * 4);
  for (let y = 0; y < size; y++) {
    for (let x = 0; x < size; x++) {
      const color = Math.floor(x / cell) % 2 === 0 ? colorA : colorB;
      const o = (y * size + x) * 4;
      texels[o] = color[0];
      texels[o + 1] = color[1];
      texels[o + 2] = color[2];
      texels[o + 3] = color[3] ?? 255;
    }
  }
  return texels;
}

function srgbMipmapState() {
  const { doc, node } = glDocument(800, 600, { webgl2: true });
  const texProgram = glProgram(doc, node, SRGB_VS, SRGB_FS);
  const fetchProgram = glProgram(doc, node, FETCH_VS, FETCH_FS);
  const plane = planeGridGeometry(1, 1);
  const vbo = glBuffer(doc, node);
  const ibo = glBuffer(doc, node);
  const srgbTex = glCreateObj(doc, node, OBJ.TEXTURE, 0);
  const aPos = attribLocation(doc, node, texProgram, "aPos");
  const aUv = attribLocation(doc, node, texProgram, "aUv");
  const uMvp = uniformLocation(doc, node, texProgram, "uMvp");
  const uTex = uniformLocation(doc, node, texProgram, "uTex");
  const fPos = attribLocation(doc, node, fetchProgram, "aPos");
  const fTex = uniformLocation(doc, node, fetchProgram, "uTex");
  const baseTexels = stripeTexels(128, 16, [230, 120, 60, 255], [40, 150, 210, 255]);
  const patchTexels = cubeFaceTexels(32, [250, 220, 40, 255]);
  const mvp = multiplyMat4(perspective(Math.PI / 4, 800 / 600, 0.1, 100), translation(0, 0, -3));
  execChecked(
    doc,
    node,
    cmdBuf()
      .viewport(0, 0, 800, 600)
      .enable(GL.DEPTH_TEST)
      .depthFunc(GL.LESS)
      .depthMask(true)
      .disable(GL.BLEND)
      .disable(GL.CULL_FACE)
      .disable(GL.STENCIL_TEST)
      .disable(GL.SCISSOR_TEST)
      .colorMask(true, true, true, true)
      .clearColor(0.03, 0.03, 0.06, 1)
      .clearDepth(1)
      .bindBuffer(GL.ARRAY_BUFFER, vbo)
      .bufferData(GL.ARRAY_BUFFER, plane.vertexBytes)
      .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, ibo)
      .bufferData(GL.ELEMENT_ARRAY_BUFFER, plane.indexBytes)
      .bindBuffer(GL.ARRAY_BUFFER, vbo)
      .useProgram(texProgram)
      .enableVertexAttribArray(aPos)
      .vertexAttribPointer(aPos, 3, GL.FLOAT, false, 20, 0)
      .enableVertexAttribArray(aUv)
      .vertexAttribPointer(aUv, 2, GL.FLOAT, false, 20, 12)
      .uniformMatrix4fv(uMvp, false, mvp)
      .uniform1iv(uTex, [0])
      .useProgram(fetchProgram)
      .enableVertexAttribArray(fPos)
      .vertexAttribPointer(fPos, 3, GL.FLOAT, false, 20, 0)
      .uniform1iv(fTex, [0])
      .pixelStorei(GL.UNPACK_FLIP_Y_WEBGL, 1)
      .activeTexture(GL.TEXTURE0)
      .bindTexture(GL.TEXTURE_2D, srgbTex)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MIN_FILTER, GL.LINEAR_MIPMAP_LINEAR)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MAG_FILTER, GL.LINEAR)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_S, GL.CLAMP_TO_EDGE)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_T, GL.CLAMP_TO_EDGE)
      .texImage2D(GL.TEXTURE_2D, 0, GL.SRGB8_ALPHA8, 128, 128, baseTexels, {
        format: GL.RGBA,
        type: GL.UNSIGNED_BYTE,
      })
      .generateMipmap(GL.TEXTURE_2D)
      .finish(),
  );
  const cmds = cmdBuf()
    .disable(GL.STENCIL_TEST)
    .disable(GL.SCISSOR_TEST)
    .disable(GL.CULL_FACE)
    .disable(GL.BLEND)
    .enable(GL.DEPTH_TEST)
    .depthFunc(GL.LESS)
    .depthMask(true)
    .colorMask(true, true, true, true)
    .viewport(0, 0, 800, 600)
    .clearColor(0.03, 0.03, 0.06, 1)
    .clearDepth(1)
    .clear(GL.COLOR_BUFFER_BIT | GL.DEPTH_BUFFER_BIT)
    .activeTexture(GL.TEXTURE0)
    .bindTexture(GL.TEXTURE_2D, srgbTex)
    .texSubImage2D(GL.TEXTURE_2D, 0, [48, 48, 32, 32], patchTexels, {
      format: GL.RGBA,
      type: GL.UNSIGNED_BYTE,
    })
    .generateMipmap(GL.TEXTURE_2D)
    .useProgram(texProgram)
    .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, ibo)
    .drawElements(GL.TRIANGLES, plane.indexCount, GL.UNSIGNED_SHORT, 0)
    .disable(GL.DEPTH_TEST)
    .depthMask(false)
    .useProgram(fetchProgram)
    .viewport(0, 0, 128, 128)
    .drawElements(GL.TRIANGLES, plane.indexCount, GL.UNSIGNED_SHORT, 0)
    .viewport(0, 0, 800, 600)
    .finish();
  return glState("srgb-mipmap-gen", doc, node, cmds, (d, n) => {
    const center = pixel(d, n, 400, 300);
    const left = pixel(d, n, 200, 300);
    const right = pixel(d, n, 600, 300);
    const fetchPatch = pixel(d, n, 64, 64);
    const fetchBase = pixel(d, n, 32, 64);
    for (const p of [center, left, right, fetchPatch, fetchBase]) {
      check(p.length === 4 && p[3] === 255, "srgb readPixels");
    }
    check(center[0] > 170 && center[1] > 120 && center[2] < 80, `srgb patch ${center.join(",")}`);
    check(left[0] > 120 && left[0] > left[2] + 60, `srgb left ${left.join(",")}`);
    check(right[2] > 120 && right[2] > right[0] + 60, `srgb right ${right.join(",")}`);
    check(
      fetchPatch[0] > 170 && fetchPatch[1] > 120 && fetchPatch[2] < 80,
      `srgb fetch patch ${fetchPatch.join(",")}`,
    );
    check(
      fetchBase[0] > 120 && fetchBase[0] > fetchBase[2] + 60,
      `srgb fetch base ${fetchBase.join(",")}`,
    );
  });
}

// -- webgl.hd-1080p ----------------------------------------------------------------------

const HD_QUAD_VS = `precision highp float;
attribute vec2 aPos;
varying vec2 vUv;
void main() {
  vUv = aPos * 0.5 + 0.5;
  gl_Position = vec4(aPos, 0.0, 1.0);
}`;

const HD_QUAD_FS = `precision mediump float;
varying vec2 vUv;
uniform sampler2D uTex;
void main() { gl_FragColor = texture2D(uTex, vUv); }`;

const HD_LIT_VS = `precision highp float;
attribute vec3 aPos;
attribute vec3 aNormal;
uniform mat4 uMvp;
uniform mat3 uNormalMat;
varying vec3 vNormal;
varying vec3 vWorld;
void main() {
  vNormal = uNormalMat * aNormal;
  vWorld = aPos;
  gl_Position = uMvp * vec4(aPos, 1.0);
}`;

const HD_LIT_FS = `precision mediump float;
varying vec3 vNormal;
varying vec3 vWorld;
uniform vec3 uEye;
uniform vec3 uLightPos;
uniform vec3 uBaseColor;
uniform float uShininess;
void main() {
  vec3 N = normalize(vNormal);
  vec3 L = normalize(uLightPos - vWorld);
  vec3 V = normalize(uEye - vWorld);
  vec3 H = normalize(L + V);
  float diff = max(dot(N, L), 0.0);
  float spec = pow(max(dot(N, H), 0.0), uShininess);
  vec3 col = uBaseColor * (0.15 + 0.85 * diff) + vec3(1.0, 0.98, 0.92) * spec;
  gl_FragColor = vec4(col, 1.0);
}`;

function gradientTexels(size) {
  const texels = new Uint8Array(size * size * 4);
  for (let y = 0; y < size; y++) {
    const v = y / (size - 1);
    for (let x = 0; x < size; x++) {
      const u = x / (size - 1);
      const o = (y * size + x) * 4;
      texels[o] = Math.round(60 + 170 * u);
      texels[o + 1] = Math.round(90 + 120 * v);
      texels[o + 2] = Math.round(120 + 90 * (1 - u * 0.5));
      texels[o + 3] = 255;
    }
  }
  return texels;
}

function hd1080State() {
  const { doc, node } = glDocument(1920, 1080);
  const quadProgram = glProgram(doc, node, HD_QUAD_VS, HD_QUAD_FS);
  const litProgram = glProgram(doc, node, HD_LIT_VS, HD_LIT_FS);
  const sphere = sphereGeometry(24, 24);
  const quadVbo = glBuffer(doc, node);
  const sphereVbo = glBuffer(doc, node);
  const sphereIbo = glBuffer(doc, node);
  const quadVao = glCreateObj(doc, node, OBJ.VERTEX_ARRAY, 0);
  const sphereVao = glCreateObj(doc, node, OBJ.VERTEX_ARRAY, 0);
  const tex = glCreateObj(doc, node, OBJ.TEXTURE, 0);
  const qPos = attribLocation(doc, node, quadProgram, "aPos");
  const uQuadTex = uniformLocation(doc, node, quadProgram, "uTex");
  const sPos = attribLocation(doc, node, litProgram, "aPos");
  const sNormal = attribLocation(doc, node, litProgram, "aNormal");
  const uMvp = uniformLocation(doc, node, litProgram, "uMvp");
  const uNormalMat = uniformLocation(doc, node, litProgram, "uNormalMat");
  const uEye = uniformLocation(doc, node, litProgram, "uEye");
  const uLightPos = uniformLocation(doc, node, litProgram, "uLightPos");
  const uBaseColor = uniformLocation(doc, node, litProgram, "uBaseColor");
  const uShininess = uniformLocation(doc, node, litProgram, "uShininess");
  const model = multiplyMat4(translation(0.25, 0.1, -3.2), scaling(0.95, 0.95, 0.95));
  const mvp = multiplyMat4(perspective(Math.PI / 4, 1920 / 1080, 0.1, 100), model);
  const quad = floatBytes([-1, -1, 1, -1, -1, 1, 1, -1, 1, 1, -1, 1]);
  execChecked(
    doc,
    node,
    cmdBuf()
      .viewport(0, 0, 1920, 1080)
      .enable(GL.DEPTH_TEST)
      .depthFunc(GL.LESS)
      .depthMask(true)
      .disable(GL.BLEND)
      .disable(GL.CULL_FACE)
      .disable(GL.STENCIL_TEST)
      .disable(GL.SCISSOR_TEST)
      .colorMask(true, true, true, true)
      .clearColor(0.05, 0.08, 0.14, 1)
      .clearDepth(1)
      .activeTexture(GL.TEXTURE0)
      .bindTexture(GL.TEXTURE_2D, tex)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MIN_FILTER, GL.LINEAR)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MAG_FILTER, GL.LINEAR)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_S, GL.CLAMP_TO_EDGE)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_T, GL.CLAMP_TO_EDGE)
      .texImage2D(GL.TEXTURE_2D, 0, GL.RGBA8, 128, 128, gradientTexels(128), {
        format: GL.RGBA,
        type: GL.UNSIGNED_BYTE,
      })
      .useProgram(quadProgram)
      .uniform1iv(uQuadTex, [0])
      .bindVertexArray(quadVao)
      .bindBuffer(GL.ARRAY_BUFFER, quadVbo)
      .bufferData(GL.ARRAY_BUFFER, quad)
      .enableVertexAttribArray(qPos)
      .vertexAttribPointer(qPos, 2, GL.FLOAT, false, 8, 0)
      .useProgram(litProgram)
      .uniformMatrix4fv(uMvp, false, mvp)
      .uniformMatrix3fv(uNormalMat, false, IDENTITY3)
      .uniform3fv(uEye, [0, 0, 3])
      .uniform3fv(uLightPos, [1.5, 2.5, 2.5])
      .uniform3fv(uBaseColor, [0.25, 0.55, 0.85])
      .uniform1fv(uShininess, [32])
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
      .bindVertexArray(0)
      .finish(),
  );
  const cmds = cmdBuf()
    .disable(GL.BLEND)
    .disable(GL.CULL_FACE)
    .disable(GL.STENCIL_TEST)
    .disable(GL.SCISSOR_TEST)
    .enable(GL.DEPTH_TEST)
    .depthFunc(GL.LESS)
    .depthMask(true)
    .colorMask(true, true, true, true)
    .viewport(0, 0, 1920, 1080)
    .clearColor(0.05, 0.08, 0.14, 1)
    .clearDepth(1)
    .clear(GL.COLOR_BUFFER_BIT | GL.DEPTH_BUFFER_BIT)
    .disable(GL.DEPTH_TEST)
    .depthMask(false)
    .useProgram(quadProgram)
    .bindVertexArray(quadVao)
    .drawArrays(GL.TRIANGLES, 0, 6)
    .enable(GL.DEPTH_TEST)
    .depthMask(true)
    .useProgram(litProgram)
    .bindVertexArray(sphereVao)
    .drawElements(GL.TRIANGLES, sphere.indexCount, GL.UNSIGNED_SHORT, 0)
    .bindVertexArray(0)
    .finish();
  const state = {
    doc,
    node,
    cmds,
    rc: -1,
    presentRc: -1,
    scene: new Uint8Array(),
    verify() {
      check(state.rc === 0, `hd-1080p webglExec failed (${state.rc})`);
      check(state.presentRc >= 0, `hd-1080p webglPresent failed (${state.presentRc})`);
      check(state.scene.length > 1000, "hd-1080p empty scene");
      check(hasBytes(state.scene, KSC0_MAGIC), "hd-1080p scene missing KSC0 header");
      const qoi = findQoi(state.scene);
      check(qoi !== null, "hd-1080p scene missing QOI payload");
      check(qoi.width === 1920 && qoi.height === 1080, `hd-1080p qoi ${qoi.width}x${qoi.height}`);
      const center = pixel(doc, node, 960, 540);
      const corner = pixel(doc, node, 5, 5);
      check(center.length === 4 && corner.length === 4, "hd-1080p readPixels");
      check(center[3] === 255 && corner[3] === 255, "hd-1080p alpha");
      check(!samePixel(center, corner), "hd-1080p did not draw");
      check(sumRgb(center) > 40, `hd-1080p center ${center.join(",")}`);
    },
  };
  return state;
}

// -- webgl.frag-depth-ubo ----------------------------------------------------------------

const UBO_VS = `#version 300 es
precision highp float;
layout(location = 0) in vec3 aPos;
layout(std140) uniform Scene {
  mat4 uMvp;
  vec4 uTint;
  vec4 uDepth;
};
out vec4 vTint;
out float vDepth;
void main() {
  vTint = uTint;
  vDepth = uDepth.x;
  vec4 p = uMvp * vec4(aPos, 1.0);
  gl_Position = vec4(p.xy, uDepth.y, 1.0);
}`;

const UBO_FS = `#version 300 es
precision highp float;
in vec4 vTint;
in float vDepth;
out vec4 fragColor;
void main() {
  gl_FragDepth = vDepth;
  fragColor = vTint;
}`;

const MASK_VS = `#version 300 es
precision highp float;
layout(location = 0) in vec3 aPos;
void main() {
  gl_Position = vec4(aPos.x, aPos.y * 0.25 - 0.75, 0.0, 1.0);
}`;

const MASK_FS = `#version 300 es
precision highp float;
out vec4 fragColor;
void main() { fragColor = vec4(0.25, 0.75, 1.0, 1.0); }`;

function fragDepthUboState() {
  const { doc, node } = glDocument(800, 600, { webgl2: true });
  const uboProgram = glProgram(doc, node, UBO_VS, UBO_FS);
  const maskProgram = glProgram(doc, node, MASK_VS, MASK_FS);
  const block = doc.webglGetUniformBlockIndex(node, uboProgram, "Scene");
  check(block !== 0xffffffff, "frag-depth-ubo missing Scene block");
  const plane = planeGridGeometry(1, 1);
  const vbo = glBuffer(doc, node);
  const ibo = glBuffer(doc, node);
  const ubo = glBuffer(doc, node);
  const uboPos = attribLocation(doc, node, uboProgram, "aPos");
  const maskPos = attribLocation(doc, node, maskProgram, "aPos");
  const blocks = new Float32Array(128);
  blocks.set(translation(0, 0, 0), 0);
  blocks[16] = 0.85;
  blocks[17] = 0.2;
  blocks[18] = 0.2;
  blocks[19] = 1;
  blocks[20] = 0.8;
  blocks[21] = 0;
  blocks.set(scaling(0.5, 0.5, 1), 64);
  blocks[80] = 0.2;
  blocks[81] = 0.8;
  blocks[82] = 0.3;
  blocks[83] = 1;
  blocks[84] = 0.2;
  blocks[85] = 0.6;
  execChecked(
    doc,
    node,
    cmdBuf()
      .viewport(0, 0, 800, 600)
      .enable(GL.DEPTH_TEST)
      .depthFunc(GL.LESS)
      .depthMask(true)
      .disable(GL.BLEND)
      .disable(GL.CULL_FACE)
      .disable(GL.STENCIL_TEST)
      .disable(GL.SCISSOR_TEST)
      .colorMask(true, true, true, true)
      .clearColor(0.02, 0.02, 0.04, 1)
      .clearDepth(1)
      .bindBuffer(GL.ARRAY_BUFFER, vbo)
      .bufferData(GL.ARRAY_BUFFER, plane.vertexBytes)
      .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, ibo)
      .bufferData(GL.ELEMENT_ARRAY_BUFFER, plane.indexBytes)
      .bindBuffer(GL.ARRAY_BUFFER, vbo)
      .bindBuffer(GL.UNIFORM_BUFFER, ubo)
      .bufferData(GL.UNIFORM_BUFFER, floatBytes(blocks))
      .uniformBlockBinding(uboProgram, block, 0)
      .useProgram(uboProgram)
      .enableVertexAttribArray(uboPos)
      .vertexAttribPointer(uboPos, 3, GL.FLOAT, false, 20, 0)
      .useProgram(maskProgram)
      .enableVertexAttribArray(maskPos)
      .vertexAttribPointer(maskPos, 3, GL.FLOAT, false, 20, 0)
      .finish(),
  );
  const cmds = cmdBuf()
    .disable(GL.BLEND)
    .disable(GL.CULL_FACE)
    .disable(GL.STENCIL_TEST)
    .disable(GL.SCISSOR_TEST)
    .enable(GL.DEPTH_TEST)
    .depthFunc(GL.LESS)
    .depthMask(true)
    .colorMask(true, true, true, true)
    .viewport(0, 0, 800, 600)
    .clearColor(0.02, 0.02, 0.04, 1)
    .clearDepth(1)
    .clear(GL.COLOR_BUFFER_BIT | GL.DEPTH_BUFFER_BIT)
    .useProgram(uboProgram)
    .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, ibo)
    .bindBufferRange(GL.UNIFORM_BUFFER, 0, ubo, 0, 256)
    .drawElements(GL.TRIANGLES, plane.indexCount, GL.UNSIGNED_SHORT, 0)
    .bindBufferRange(GL.UNIFORM_BUFFER, 0, ubo, 256, 256)
    .drawElements(GL.TRIANGLES, plane.indexCount, GL.UNSIGNED_SHORT, 0)
    .disable(GL.DEPTH_TEST)
    .depthMask(false)
    .colorMask(true, true, false, true)
    .useProgram(maskProgram)
    .drawElements(GL.TRIANGLES, plane.indexCount, GL.UNSIGNED_SHORT, 0)
    .finish();
  return glState("frag-depth-ubo", doc, node, cmds, (d, n) => {
    const center = pixel(d, n, 400, 300);
    const outer = pixel(d, n, 100, 500);
    const strip = pixel(d, n, 400, 60);
    check(center.length === 4 && outer.length === 4 && strip.length === 4, "ubo readPixels");
    check(nearChannel(center, [51, 204, 77]), `ubo center ${center.join(",")}`);
    check(nearChannel(outer, [217, 51, 51]), `ubo outer ${outer.join(",")}`);
    check(
      Math.abs(strip[0] - 64) <= 4 &&
        Math.abs(strip[1] - 191) <= 4 &&
        Math.abs(strip[2] - 51) <= 4 &&
        strip[3] === 255,
      `ubo strip ${strip.join(",")}`,
    );
  });
}

/** Registers the extra WebGL 1 & 2 benchmark cases.
 * @returns {void} */
export function registerWebglExtraCases({ runWebgl }) {
  function execCase(name, setup, batch = 1, timing) {
    runWebgl(
      name,
      (state) => {
        state.rc = state.doc.webglExec(state.node, state.cmds);
        return state.rc;
      },
      setup,
      batch,
      timing,
    );
  }

  execCase("webgl.skinned-mesh", skinnedMeshState);
  execCase("webgl.sprite-batch", spriteBatchState);
  execCase("webgl.srgb-mipmap-gen", srgbMipmapState);
  runWebgl(
    "webgl.hd-1080p",
    (state) => {
      state.rc = state.doc.webglExec(state.node, state.cmds);
      state.presentRc = state.doc.webglPresent(state.node);
      state.scene = state.doc.renderSceneRaw(0, 0, 0, 0, false, false);
      return state.scene.length;
    },
    hd1080State,
    1,
    { batch: 1, warmup: 0 },
  );
  execCase("webgl.frag-depth-ubo", fragDepthUboState);
}

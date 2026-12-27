// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import {
  GL,
  IDENTITY3,
  attribLocation,
  check,
  cmdBuf,
  cubeGeometry,
  execChecked,
  floatBytes,
  glBuffer,
  glDocument,
  glProgram,
  multiplyMat4,
  perspective,
  sphereGeometry,
  uniformLocation,
} from "./webgl-helpers.mjs";
import { createCorpus2dSimWebglCases } from "./webgl-corpus-2d-sim.mjs";
import { createCorpus3dWebglCases } from "./webgl-corpus-3d.mjs";
import { createCorpusApiWebglCases } from "./webgl-corpus-api.mjs";
import { registerWebglCorpusModernCases } from "./webgl-corpus-modern.mjs";
import { registerWebglExtraCases } from "./webgl-extra-cases.mjs";
import { createRealWebglCases } from "./webgl-real-cases.mjs";
import { registerWebglSuiteCases } from "./webgl-suite-cases.mjs";

const FLAT_VS = `attribute vec2 a_pos;
void main() { gl_Position = vec4(a_pos, 0.0, 1.0); }`;

const FLAT_FS = `precision mediump float;
void main() { gl_FragColor = vec4(0.2, 0.6, 0.9, 1.0); }`;

const LIT_VS = `precision highp float;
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

const LIT_FS = `precision mediump float;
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

const OVERDRAW_VS = `attribute vec3 a_pos;
attribute vec3 a_color;
varying vec3 v_color;
void main() {
  v_color = a_color;
  gl_Position = vec4(a_pos, 1.0);
}`;

const OVERDRAW_FS = `precision mediump float;
varying vec3 v_color;
void main() { gl_FragColor = vec4(v_color, 1.0); }`;

const INSTANCED_VS = `#version 300 es
precision highp float;
layout(location = 0) in vec3 aPos;
layout(location = 1) in vec3 aNormal;
layout(location = 2) in mat4 instanceMatrix;
layout(location = 6) in vec3 instanceColor;
uniform mat4 uMvp;
out vec3 vNormal;
out vec3 vColor;
void main() {
  vNormal = (instanceMatrix * vec4(aNormal, 0.0)).xyz;
  vColor = instanceColor;
  gl_Position = uMvp * instanceMatrix * vec4(aPos, 1.0);
}`;

const INSTANCED_FS = `#version 300 es
precision highp float;
in vec3 vNormal;
in vec3 vColor;
uniform vec3 uLightDir;
out vec4 fragColor;
void main() {
  vec3 N = normalize(vNormal);
  float diff = max(dot(N, normalize(uLightDir)), 0.0);
  fragColor = vec4(vColor * (0.2 + 0.8 * diff), 1.0);
}`;

const BLUR_VS = `precision highp float;
attribute vec2 aPos;
varying vec2 vUv;
void main() {
  vUv = aPos * 0.5 + 0.5;
  gl_Position = vec4(aPos, 0.0, 1.0);
}`;

const BLUR_FS = `precision mediump float;
varying vec2 vUv;
uniform sampler2D uTex;
uniform vec2 uOff1;
uniform vec2 uOff2;
uniform vec2 uOff3;
uniform vec2 uOff4;
void main() {
  vec4 s = texture2D(uTex, vUv) * 0.2042;
  s += texture2D(uTex, vUv + uOff1) * 0.1802;
  s += texture2D(uTex, vUv - uOff1) * 0.1802;
  s += texture2D(uTex, vUv + uOff2) * 0.1238;
  s += texture2D(uTex, vUv - uOff2) * 0.1238;
  s += texture2D(uTex, vUv + uOff3) * 0.0663;
  s += texture2D(uTex, vUv - uOff3) * 0.0663;
  s += texture2D(uTex, vUv + uOff4) * 0.0276;
  s += texture2D(uTex, vUv - uOff4) * 0.0276;
  gl_FragColor = vec4(s.rgb, 1.0);
}`;

const CLIP_VS = `precision highp float;
attribute vec3 aPos;
attribute vec3 aNormal;
uniform mat4 uMvp;
uniform mat3 uNormalMat;
varying vec3 vNormal;
varying vec3 vPos;
void main() {
  vNormal = uNormalMat * aNormal;
  vPos = aPos;
  gl_Position = uMvp * vec4(aPos, 1.0);
}`;

const CLIP_FS = `precision mediump float;
varying vec3 vNormal;
varying vec3 vPos;
uniform vec3 uLightPos;
uniform vec3 uBaseColor;
void main() {
  if (vPos.x > 0.1) discard;
  vec3 N = normalize(vNormal);
  vec3 L = normalize(uLightPos - vPos);
  float diff = max(dot(N, L), 0.0);
  gl_FragColor = vec4(uBaseColor * (0.15 + 0.85 * diff), 1.0);
}`;

const SPHERE = sphereGeometry(32, 32);
const CUBE = cubeGeometry();
const SPHERE_MVP = multiplyMat4(
  perspective(Math.PI / 4, 800 / 600, 0.1, 100),
  new Float32Array([1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 0, 0, -3, 1]),
);

function flatFillState() {
  const { doc, node } = glDocument(800, 600);
  const program = glProgram(doc, node, FLAT_VS, FLAT_FS);
  const buffer = glBuffer(doc, node);
  const position = attribLocation(doc, node, program, "a_pos");
  execChecked(
    doc,
    node,
    cmdBuf()
      .viewport(0, 0, 800, 600)
      .disable(GL.DEPTH_TEST)
      .depthMask(false)
      .useProgram(program)
      .bindBuffer(GL.ARRAY_BUFFER, buffer)
      .bufferData(GL.ARRAY_BUFFER, floatBytes([-1, -1, 3, -1, -1, 3]))
      .enableVertexAttribArray(position)
      .vertexAttribPointer(position, 2, GL.FLOAT, false, 8, 0)
      .finish(),
  );
  const cmds = cmdBuf().drawArrays(GL.TRIANGLES, 0, 3).finish();
  const state = {
    doc,
    node,
    cmds,
    rc: -1,
    verify() {
      check(state.rc === 0, `flat-fill webglExec failed (${state.rc})`);
      const pixel = doc.webglReadPixels(node, 400, 300, 1, 1, GL.RGBA, GL.UNSIGNED_BYTE);
      check(pixel.length === 4, "flat-fill readPixels");
      check(
        pixel[3] === 255 &&
          Math.abs(pixel[0] - 51) <= 2 &&
          Math.abs(pixel[1] - 153) <= 2 &&
          Math.abs(pixel[2] - 230) <= 2,
        `flat-fill pixel ${pixel.join(",")}`,
      );
    },
  };
  return state;
}

function setupLitSphere(doc, node) {
  const program = glProgram(doc, node, LIT_VS, LIT_FS);
  const vbo = glBuffer(doc, node);
  const ibo = glBuffer(doc, node);
  const aPos = attribLocation(doc, node, program, "aPos");
  const aNormal = attribLocation(doc, node, program, "aNormal");
  const uMvp = uniformLocation(doc, node, program, "uMvp");
  const uNormalMat = uniformLocation(doc, node, program, "uNormalMat");
  const uEye = uniformLocation(doc, node, program, "uEye");
  const uLightPos = uniformLocation(doc, node, program, "uLightPos");
  const uBaseColor = uniformLocation(doc, node, program, "uBaseColor");
  const uShininess = uniformLocation(doc, node, program, "uShininess");
  execChecked(
    doc,
    node,
    cmdBuf()
      .viewport(0, 0, 800, 600)
      .enable(GL.DEPTH_TEST)
      .depthFunc(GL.LESS)
      .depthMask(true)
      .clearColor(0.05, 0.05, 0.1, 1)
      .clearDepth(1)
      .useProgram(program)
      .bindBuffer(GL.ARRAY_BUFFER, vbo)
      .bufferData(GL.ARRAY_BUFFER, SPHERE.vertexBytes)
      .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, ibo)
      .bufferData(GL.ELEMENT_ARRAY_BUFFER, SPHERE.indexBytes)
      .bindBuffer(GL.ARRAY_BUFFER, vbo)
      .enableVertexAttribArray(aPos)
      .vertexAttribPointer(aPos, 3, GL.FLOAT, false, 24, 0)
      .enableVertexAttribArray(aNormal)
      .vertexAttribPointer(aNormal, 3, GL.FLOAT, false, 24, 12)
      .uniformMatrix4fv(uMvp, false, SPHERE_MVP)
      .uniformMatrix3fv(uNormalMat, false, IDENTITY3)
      .uniform3fv(uEye, [0, 0, 3])
      .uniform3fv(uLightPos, [1.5, 2.5, 2.5])
      .uniform3fv(uBaseColor, [0.25, 0.55, 0.85])
      .uniform1fv(uShininess, [32])
      .finish(),
  );
  const drawCommands = cmdBuf()
    .clear(GL.COLOR_BUFFER_BIT | GL.DEPTH_BUFFER_BIT)
    .drawElements(GL.TRIANGLES, SPHERE.indexCount, GL.UNSIGNED_SHORT, 0)
    .finish();
  return { drawCommands };
}

function litSphereState() {
  const { doc, node } = glDocument(800, 600);
  const { drawCommands } = setupLitSphere(doc, node);
  const state = {
    doc,
    node,
    cmds: drawCommands,
    rc: -1,
    verify() {
      check(state.rc === 0, `lit-sphere webglExec failed (${state.rc})`);
      const center = doc.webglReadPixels(node, 400, 300, 1, 1, GL.RGBA, GL.UNSIGNED_BYTE);
      check(center.length === 4, "lit-sphere readPixels");
      check(
        center[3] === 255 && (center[0] > 10 || center[1] > 10 || center[2] > 10),
        `lit-sphere pixel ${center.join(",")}`,
      );
      const edge = doc.webglReadPixels(node, 5, 5, 1, 1, GL.RGBA, GL.UNSIGNED_BYTE);
      check(edge.length === 4 && edge[3] === 255, "lit-sphere background");
      check(center.join(",") !== edge.join(","), "lit-sphere did not draw");
    },
  };
  return state;
}

function overdrawState() {
  const { doc, node } = glDocument(800, 600);
  const program = glProgram(doc, node, OVERDRAW_VS, OVERDRAW_FS);
  const buffer = glBuffer(doc, node);
  const position = attribLocation(doc, node, program, "a_pos");
  const color = attribLocation(doc, node, program, "a_color");
  const vertices = [];
  const layers = 8;
  for (let layer = 0; layer < layers; layer++) {
    const z = -0.8 + layer * 0.1;
    const rgb = layer === 0 ? [0.25, 0.5, 0.75] : [0.9 - layer * 0.1, 0.1 + layer * 0.1, 0.2];
    for (const [x, y] of [
      [-1, -1],
      [1, -1],
      [-1, 1],
      [1, -1],
      [1, 1],
      [-1, 1],
    ]) {
      vertices.push(x, y, z, ...rgb);
    }
  }
  execChecked(
    doc,
    node,
    cmdBuf()
      .viewport(0, 0, 800, 600)
      .enable(GL.DEPTH_TEST)
      .depthFunc(GL.LESS)
      .depthMask(true)
      .clearColor(0.05, 0.05, 0.1, 1)
      .clearDepth(1)
      .useProgram(program)
      .bindBuffer(GL.ARRAY_BUFFER, buffer)
      .bufferData(GL.ARRAY_BUFFER, floatBytes(vertices))
      .enableVertexAttribArray(position)
      .vertexAttribPointer(position, 3, GL.FLOAT, false, 24, 0)
      .enableVertexAttribArray(color)
      .vertexAttribPointer(color, 3, GL.FLOAT, false, 24, 12)
      .finish(),
  );
  const commands = cmdBuf().clear(GL.COLOR_BUFFER_BIT | GL.DEPTH_BUFFER_BIT);
  for (let layer = 0; layer < layers; layer++) {
    commands.drawArrays(GL.TRIANGLES, layer * 6, 6);
  }
  const cmds = commands.finish();
  const state = {
    doc,
    node,
    cmds,
    rc: -1,
    verify() {
      check(state.rc === 0, `overdraw-z webglExec failed (${state.rc})`);
      const pixel = doc.webglReadPixels(node, 400, 300, 1, 1, GL.RGBA, GL.UNSIGNED_BYTE);
      check(pixel.length === 4, "overdraw-z readPixels");
      check(
        pixel[3] === 255 &&
          Math.abs(pixel[0] - 64) <= 2 &&
          Math.abs(pixel[1] - 128) <= 2 &&
          Math.abs(pixel[2] - 191) <= 2,
        `overdraw-z pixel ${pixel.join(",")}`,
      );
    },
  };
  return state;
}

function instancedState() {
  const { doc, node } = glDocument(800, 600, { webgl2: true });
  const program = glProgram(doc, node, INSTANCED_VS, INSTANCED_FS);
  const vbo = glBuffer(doc, node);
  const ibo = glBuffer(doc, node);
  const instanceVbo = glBuffer(doc, node);
  const colorVbo = glBuffer(doc, node);
  const aPos = attribLocation(doc, node, program, "aPos");
  const aNormal = attribLocation(doc, node, program, "aNormal");
  const instanceMatrix = attribLocation(doc, node, program, "instanceMatrix");
  const instanceColor = attribLocation(doc, node, program, "instanceColor");
  const uMvp = uniformLocation(doc, node, program, "uMvp");
  const uLightDir = uniformLocation(doc, node, program, "uLightDir");
  const instances = 512;
  const matrices = new Float32Array(instances * 16);
  const colors = new Float32Array(instances * 3);
  const spacing = 0.22;
  const scale = 0.24;
  for (let i = 0; i < instances; i++) {
    const ix = i % 8;
    const iy = Math.floor(i / 8) % 8;
    const iz = Math.floor(i / 64);
    const x = (ix - 3.5) * spacing;
    const y = (iy - 3.5) * spacing;
    const z = (iz - 3.5) * spacing;
    const m = i * 16;
    matrices[m] = scale;
    matrices[m + 5] = scale;
    matrices[m + 10] = scale;
    matrices[m + 12] = x;
    matrices[m + 13] = y;
    matrices[m + 14] = z;
    matrices[m + 15] = 1;
    const c = i * 3;
    colors[c] = 0.25 + 0.75 * (ix / 7);
    colors[c + 1] = 0.25 + 0.75 * (iy / 7);
    colors[c + 2] = 0.25 + 0.75 * (iz / 7);
  }
  const mvp = multiplyMat4(
    perspective(Math.PI / 4, 800 / 600, 0.1, 100),
    new Float32Array([1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 0, 0, -5, 1]),
  );
  const setup = cmdBuf()
    .viewport(0, 0, 800, 600)
    .enable(GL.DEPTH_TEST)
    .depthFunc(GL.LESS)
    .depthMask(true)
    .clearColor(0.05, 0.05, 0.1, 1)
    .clearDepth(1)
    .useProgram(program)
    .bindBuffer(GL.ARRAY_BUFFER, vbo)
    .bufferData(GL.ARRAY_BUFFER, CUBE.vertexBytes)
    .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, ibo)
    .bufferData(GL.ELEMENT_ARRAY_BUFFER, CUBE.indexBytes)
    .bindBuffer(GL.ARRAY_BUFFER, vbo)
    .enableVertexAttribArray(aPos)
    .vertexAttribPointer(aPos, 3, GL.FLOAT, false, 24, 0)
    .enableVertexAttribArray(aNormal)
    .vertexAttribPointer(aNormal, 3, GL.FLOAT, false, 24, 12)
    .bindBuffer(GL.ARRAY_BUFFER, instanceVbo)
    .bufferData(GL.ARRAY_BUFFER, floatBytes(matrices));
  for (let col = 0; col < 4; col++) {
    setup
      .enableVertexAttribArray(instanceMatrix + col)
      .vertexAttribPointer(instanceMatrix + col, 4, GL.FLOAT, false, 64, col * 16)
      .vertexAttribDivisor(instanceMatrix + col, 1);
  }
  setup
    .bindBuffer(GL.ARRAY_BUFFER, colorVbo)
    .bufferData(GL.ARRAY_BUFFER, floatBytes(colors))
    .enableVertexAttribArray(instanceColor)
    .vertexAttribPointer(instanceColor, 3, GL.FLOAT, false, 12, 0)
    .vertexAttribDivisor(instanceColor, 1)
    .uniformMatrix4fv(uMvp, false, mvp)
    .uniform3fv(uLightDir, [0.4, 0.8, 1.0]);
  execChecked(doc, node, setup.finish());
  const cmds = cmdBuf()
    .clear(GL.COLOR_BUFFER_BIT | GL.DEPTH_BUFFER_BIT)
    .drawElementsInstanced(GL.TRIANGLES, CUBE.indexCount, GL.UNSIGNED_SHORT, 0, instances)
    .finish();
  const state = {
    doc,
    node,
    cmds,
    rc: -1,
    verify() {
      check(state.rc === 0, `instanced webglExec failed (${state.rc})`);
      const center = doc.webglReadPixels(node, 400, 300, 1, 1, GL.RGBA, GL.UNSIGNED_BYTE);
      check(center.length === 4, "instanced readPixels");
      check(
        center[3] === 255 && (center[0] > 10 || center[1] > 10 || center[2] > 10),
        `instanced pixel ${center.join(",")}`,
      );
      const edge = doc.webglReadPixels(node, 5, 5, 1, 1, GL.RGBA, GL.UNSIGNED_BYTE);
      check(edge.length === 4 && edge[3] === 255, "instanced background");
      check(center.join(",") !== edge.join(","), "instanced did not draw");
    },
  };
  return state;
}

function blurState() {
  const { doc, node } = glDocument(800, 600);
  const program = glProgram(doc, node, BLUR_VS, BLUR_FS);
  const vbo = glBuffer(doc, node);
  const source = doc.webglCreateObject(node, 4, 0);
  check(source > 0, "createTexture");
  const target = doc.webglCreateObject(node, 4, 0);
  check(target > 0, "createTexture");
  const fbo = doc.webglCreateObject(node, 5, 0);
  check(fbo > 0, "createFramebuffer");
  const aPos = attribLocation(doc, node, program, "aPos");
  const uTex = uniformLocation(doc, node, program, "uTex");
  const uOff1 = uniformLocation(doc, node, program, "uOff1");
  const uOff2 = uniformLocation(doc, node, program, "uOff2");
  const uOff3 = uniformLocation(doc, node, program, "uOff3");
  const uOff4 = uniformLocation(doc, node, program, "uOff4");
  const size = 128;
  const texels = new Uint8Array(size * size * 4);
  const colorA = [230, 60, 30, 255];
  const colorB = [20, 180, 220, 255];
  for (let y = 0; y < size; y++) {
    const cellY = Math.floor(y / 32);
    const ySym = cellY < 2 ? cellY : 3 - cellY;
    for (let x = 0; x < size; x++) {
      const cellX = Math.floor(x / 32);
      const color = (cellX + ySym) % 2 === 0 ? colorA : colorB;
      const o = (y * size + x) * 4;
      texels[o] = color[0];
      texels[o + 1] = color[1];
      texels[o + 2] = color[2];
      texels[o + 3] = color[3];
    }
  }
  const setup = cmdBuf()
    .viewport(0, 0, 800, 600)
    .disable(GL.DEPTH_TEST)
    .depthMask(false)
    .clearColor(0.05, 0.05, 0.1, 1)
    .useProgram(program)
    .bindBuffer(GL.ARRAY_BUFFER, vbo)
    .bufferData(GL.ARRAY_BUFFER, floatBytes([-1, -1, 1, -1, -1, 1, 1, -1, 1, 1, -1, 1]))
    .enableVertexAttribArray(aPos)
    .vertexAttribPointer(aPos, 2, GL.FLOAT, false, 8, 0)
    .activeTexture(GL.TEXTURE0)
    .bindTexture(GL.TEXTURE_2D, source)
    .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MIN_FILTER, GL.LINEAR)
    .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MAG_FILTER, GL.LINEAR)
    .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_S, GL.CLAMP_TO_EDGE)
    .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_T, GL.CLAMP_TO_EDGE)
    .texImage2D(GL.TEXTURE_2D, 0, GL.RGBA, size, size, texels)
    .bindTexture(GL.TEXTURE_2D, target)
    .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MIN_FILTER, GL.LINEAR)
    .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MAG_FILTER, GL.LINEAR)
    .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_S, GL.CLAMP_TO_EDGE)
    .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_T, GL.CLAMP_TO_EDGE)
    .texImage2D(GL.TEXTURE_2D, 0, GL.RGBA, size, size, null)
    .bindFramebuffer(GL.FRAMEBUFFER, fbo)
    .framebufferTexture2D(GL.FRAMEBUFFER, GL.COLOR_ATTACHMENT0, GL.TEXTURE_2D, target, 0)
    .uniform1iv(uTex, [0]);
  execChecked(doc, node, setup.finish());
  const step = 1 / size;
  const cmds = cmdBuf()
    .bindFramebuffer(GL.FRAMEBUFFER, fbo)
    .bindTexture(GL.TEXTURE_2D, source)
    .viewport(0, 0, size, size)
    .uniform2fv(uOff1, [step, 0])
    .uniform2fv(uOff2, [2 * step, 0])
    .uniform2fv(uOff3, [3 * step, 0])
    .uniform2fv(uOff4, [4 * step, 0])
    .clear(GL.COLOR_BUFFER_BIT)
    .drawArrays(GL.TRIANGLES, 0, 6)
    .bindFramebuffer(GL.FRAMEBUFFER, 0)
    .bindTexture(GL.TEXTURE_2D, target)
    .viewport(0, 0, 800, 600)
    .uniform2fv(uOff1, [0, step])
    .uniform2fv(uOff2, [0, 2 * step])
    .uniform2fv(uOff3, [0, 3 * step])
    .uniform2fv(uOff4, [0, 4 * step])
    .clear(GL.COLOR_BUFFER_BIT)
    .drawArrays(GL.TRIANGLES, 0, 6)
    .finish();
  const state = {
    doc,
    node,
    cmds,
    rc: -1,
    verify() {
      check(state.rc === 0, `blur9 webglExec failed (${state.rc})`);
      const a = doc.webglReadPixels(node, 103, 77, 1, 1, GL.RGBA, GL.UNSIGNED_BYTE);
      const b = doc.webglReadPixels(node, 303, 77, 1, 1, GL.RGBA, GL.UNSIGNED_BYTE);
      check(a.length === 4 && b.length === 4, "blur9 readPixels");
      check(
        a[3] === 255 &&
          Math.abs(a[0] - 230) <= 2 &&
          Math.abs(a[1] - 60) <= 2 &&
          Math.abs(a[2] - 30) <= 2,
        `blur9 A ${a.join(",")}`,
      );
      check(
        b[3] === 255 &&
          Math.abs(b[0] - 20) <= 2 &&
          Math.abs(b[1] - 180) <= 2 &&
          Math.abs(b[2] - 220) <= 2,
        `blur9 B ${b.join(",")}`,
      );
    },
  };
  return state;
}

function discardClipState() {
  const { doc, node } = glDocument(800, 600);
  const program = glProgram(doc, node, CLIP_VS, CLIP_FS);
  const vbo = glBuffer(doc, node);
  const ibo = glBuffer(doc, node);
  const aPos = attribLocation(doc, node, program, "aPos");
  const aNormal = attribLocation(doc, node, program, "aNormal");
  const uMvp = uniformLocation(doc, node, program, "uMvp");
  const uNormalMat = uniformLocation(doc, node, program, "uNormalMat");
  const uLightPos = uniformLocation(doc, node, program, "uLightPos");
  const uBaseColor = uniformLocation(doc, node, program, "uBaseColor");
  execChecked(
    doc,
    node,
    cmdBuf()
      .viewport(0, 0, 800, 600)
      .enable(GL.DEPTH_TEST)
      .depthFunc(GL.LESS)
      .depthMask(true)
      .clearColor(0.05, 0.05, 0.1, 1)
      .clearDepth(1)
      .useProgram(program)
      .bindBuffer(GL.ARRAY_BUFFER, vbo)
      .bufferData(GL.ARRAY_BUFFER, SPHERE.vertexBytes)
      .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, ibo)
      .bufferData(GL.ELEMENT_ARRAY_BUFFER, SPHERE.indexBytes)
      .bindBuffer(GL.ARRAY_BUFFER, vbo)
      .enableVertexAttribArray(aPos)
      .vertexAttribPointer(aPos, 3, GL.FLOAT, false, 24, 0)
      .enableVertexAttribArray(aNormal)
      .vertexAttribPointer(aNormal, 3, GL.FLOAT, false, 24, 12)
      .uniformMatrix4fv(uMvp, false, SPHERE_MVP)
      .uniformMatrix3fv(uNormalMat, false, IDENTITY3)
      .uniform3fv(uLightPos, [1.5, 2.5, 2.5])
      .uniform3fv(uBaseColor, [0.25, 0.55, 0.85])
      .finish(),
  );
  const cmds = cmdBuf()
    .clear(GL.COLOR_BUFFER_BIT | GL.DEPTH_BUFFER_BIT)
    .drawElements(GL.TRIANGLES, SPHERE.indexCount, GL.UNSIGNED_SHORT, 0)
    .finish();
  const state = {
    doc,
    node,
    cmds,
    rc: -1,
    verify() {
      check(state.rc === 0, `discard-clip webglExec failed (${state.rc})`);
      const center = doc.webglReadPixels(node, 400, 300, 1, 1, GL.RGBA, GL.UNSIGNED_BYTE);
      check(center.length === 4, "discard-clip readPixels");
      check(
        center[3] === 255 && (center[0] > 10 || center[1] > 10 || center[2] > 10),
        `discard-clip pixel ${center.join(",")}`,
      );
      const clipped = doc.webglReadPixels(node, 480, 300, 1, 1, GL.RGBA, GL.UNSIGNED_BYTE);
      const edge = doc.webglReadPixels(node, 5, 5, 1, 1, GL.RGBA, GL.UNSIGNED_BYTE);
      check(clipped.length === 4 && edge.length === 4, "discard-clip background");
      check(clipped.join(",") === edge.join(","), "discard-clip leaked past plane");
      check(center.join(",") !== edge.join(","), "discard-clip did not draw");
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

const QOI_MAGIC = [0x71, 0x6f, 0x69, 0x66];
const KSC0_MAGIC = [0x4b, 0x53, 0x43, 0x30];

function presentQoiState() {
  const { doc, node } = glDocument(800, 600);
  const { drawCommands } = setupLitSphere(doc, node);
  execChecked(doc, node, drawCommands);
  const state = {
    doc,
    node,
    presentRc: -1,
    scene: new Uint8Array(),
    verify() {
      check(state.presentRc >= 0, `webglPresent failed (${state.presentRc})`);
      check(state.scene.length > 1000, "empty scene");
      check(hasBytes(state.scene, KSC0_MAGIC), "scene missing KSC0 header");
      check(hasBytes(state.scene, QOI_MAGIC), "scene missing QOI payload");
    },
  };
  return state;
}

/** Registers the WebGL workloads; the helpers are the ones cases.mjs builds its own cases with.
 * @returns {void} */
export function registerWebglCases({ run }) {
  function runWebgl(name, fn, setup, batch = 1, timing) {
    run(name, fn, {
      setup,
      batch,
      timing,
      verify(state) {
        try {
          state.verify();
        } finally {
          state.doc.webglRelease(state.node);
        }
      },
    });
  }

  runWebgl(
    "webgl.flat-fill",
    (state) => {
      state.rc = state.doc.webglExec(state.node, state.cmds);
      return state.rc;
    },
    flatFillState,
    4,
  );
  runWebgl(
    "webgl.lit-sphere",
    (state) => {
      state.rc = state.doc.webglExec(state.node, state.cmds);
      return state.rc;
    },
    litSphereState,
  );
  runWebgl(
    "webgl.overdraw-z",
    (state) => {
      state.rc = state.doc.webglExec(state.node, state.cmds);
      return state.rc;
    },
    overdrawState,
    2,
  );
  runWebgl(
    "webgl.instanced",
    (state) => {
      state.rc = state.doc.webglExec(state.node, state.cmds);
      return state.rc;
    },
    instancedState,
  );
  runWebgl(
    "webgl.blur9",
    (state) => {
      state.rc = state.doc.webglExec(state.node, state.cmds);
      return state.rc;
    },
    blurState,
    2,
  );
  runWebgl(
    "webgl.discard-clip",
    (state) => {
      state.rc = state.doc.webglExec(state.node, state.cmds);
      return state.rc;
    },
    discardClipState,
  );
  runWebgl(
    "webgl.present-qoi",
    (state) => {
      state.presentRc = state.doc.webglPresent(state.node);
      state.scene = state.doc.renderSceneRaw(0, 0, 0, 0, false, false);
      return state.scene.length;
    },
    presentQoiState,
    1,
    { batch: 1, warmup: 0 },
  );

  registerWebglSuiteCases({ runWebgl });
  registerWebglExtraCases({ runWebgl });
  registerWebglCorpusModernCases({ runWebgl });
  for (const list of [
    createRealWebglCases(),
    createCorpus3dWebglCases(),
    createCorpus2dSimWebglCases(),
    createCorpusApiWebglCases(),
  ]) {
    for (const { name, fn, setup, batch, timing } of list) {
      runWebgl(name, fn, setup, batch, timing);
    }
  }
}

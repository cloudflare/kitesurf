// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import {
  GL, OBJ, attribLocation, check, cmdBuf, execChecked, floatBytes,
  glBuffer, glCreateObj, glDocument, glProgram, perspective, uniformLocation,
} from "./webgl-helpers.mjs";

const DEPTH32F = 0x8cac;
const R8 = 0x8229;
const RED = 0x1903;
const FSQ_VS = `#version 300 es
layout(location = 0) in vec2 aPos;
out vec2 vUv;
void main() { vUv = aPos * 0.5 + 0.5; gl_Position = vec4(aPos, 0.0, 1.0); }`;
const FSQ_BYTES = floatBytes([-1, -1, 1, -1, -1, 1, 1, -1, 1, 1, -1, 1]);
function hash01(i, salt) {
  let h = (i * 374761393 + salt * 668265263) >>> 0;
  h = ((h ^ (h >>> 13)) * 1274126177) >>> 0;
  return ((h ^ (h >>> 16)) >>> 0) / 4294967296;
}
function pixel(doc, node, x, y) {
  return doc.webglReadPixels(node, x, y, 1, 1, GL.RGBA, GL.UNSIGNED_BYTE);
}
function sumRgb(p) { return p[0] + p[1] + p[2]; }
function checkGrid(name, doc, node, width, height, opts = {}) {
  const bg = opts.fullscreen ? null : pixel(doc, node, 2, 2);
  if (bg) check(bg.length === 4 && bg[3] === 255, `${name} background ${bg.join(",")}`);
  const floor = bg ? sumRgb(bg) + 20 : 24;
  let lit = 0, checksum = 0;
  for (let i = 0; i < 16; i++) {
    const p = pixel(doc, node, Math.floor((width * ((i % 4) + 1)) / 5), Math.floor((height * (((i / 4) | 0) + 1)) / 5));
    check(p.length === 4 && p[3] === 255, `${name} sample ${p.join(",")}`);
    if (sumRgb(p) > floor) lit++;
    checksum = (checksum * 31 + p[0] + p[1] * 3 + p[2] * 7 + p[3] * 13) >>> 0;
  }
  check(lit >= (opts.minLit ?? (opts.fullscreen ? 12 : 4)), `${name} only ${lit} lit samples`);
  check(checksum !== 0, `${name} zero checksum`);
  return checksum;
}
function fullscreenQuad(doc, node, program) {
  const vbo = glBuffer(doc, node);
  const loc = attribLocation(doc, node, program, "aPos");
  execChecked(doc, node, cmdBuf().bindBuffer(GL.ARRAY_BUFFER, vbo).bufferData(GL.ARRAY_BUFFER, FSQ_BYTES)
    .enableVertexAttribArray(loc).vertexAttribPointer(loc, 2, GL.FLOAT, false, 8, 0).finish());
  return vbo;
}
function frameBuf(width, height, clearColor) {
  return cmdBuf().bindFramebuffer(GL.FRAMEBUFFER, 0).viewport(0, 0, width, height)
    .disable(GL.DEPTH_TEST).disable(GL.BLEND).disable(GL.CULL_FACE).disable(GL.SCISSOR_TEST)
    .depthMask(false).clearColor(clearColor[0], clearColor[1], clearColor[2], 1).clear(GL.COLOR_BUFFER_BIT);
}
function makeTexture(doc, node, width, height, internal, format, type, data = null) {
  const tex = glCreateObj(doc, node, OBJ.TEXTURE, 0);
  const buf = cmdBuf().bindTexture(GL.TEXTURE_2D, tex)
    .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MIN_FILTER, GL.NEAREST).texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MAG_FILTER, GL.NEAREST)
    .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_S, GL.CLAMP_TO_EDGE).texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_T, GL.CLAMP_TO_EDGE)
    .texImage2D(GL.TEXTURE_2D, 0, internal, width, height, data, { format, type });
  execChecked(doc, node, buf.finish());
  return tex;
}
function makeFbo(doc, node, name, attachments) {
  const fbo = glCreateObj(doc, node, OBJ.FRAMEBUFFER, 0);
  let buf = cmdBuf().bindFramebuffer(GL.FRAMEBUFFER, fbo);
  for (const [attachment, tex] of attachments) buf = buf.framebufferTexture2D(GL.FRAMEBUFFER, attachment, GL.TEXTURE_2D, tex, 0);
  execChecked(doc, node, buf.finish());
  const status = doc.webglCheckFramebufferStatus(node, GL.FRAMEBUFFER);
  check(status === GL.FRAMEBUFFER_COMPLETE, `${name} framebuffer 0x${status.toString(16)}`);
  execChecked(doc, node, cmdBuf().bindFramebuffer(GL.FRAMEBUFFER, 0).finish());
  return fbo;
}
function frameState(name, doc, node, frames, verify) {
  const state = { doc, node, cmds: frames[0], frames, phase: 0, rc: -1 };
  state.verify = () => {
    check(state.rc === 0, `${name} webglExec failed (${state.rc})`);
    const err = state.doc.webglGetError(state.node);
    check(err === 0, `${name} gl error 0x${err.toString(16)}`);
    verify(doc, node);
  };
  return state;
}
function runFrame(state) {
  state.rc = state.doc.webglExec(state.node, state.frames[state.phase]);
  state.phase = (state.phase + 1) % state.frames.length;
  return state.rc;
}
const SPLAT_VS = `#version 300 es
layout(location = 0) in vec2 aCorner; layout(location = 1) in vec2 aCenter; layout(location = 2) in vec2 aAxis;
layout(location = 3) in vec2 aMinor; layout(location = 4) in vec4 aColor; out vec2 vLocal; out vec4 vColor;
void main() {
  vLocal = aCorner; vColor = aColor; gl_Position = vec4(aCenter + aCorner.x * aAxis + aCorner.y * aMinor, 0.0, 1.0);
}`;
const SPLAT_FS = `#version 300 es
precision highp float; in vec2 vLocal; in vec4 vColor; out vec4 fragColor;
void main() {
  vec2 p = vLocal * 2.6; float w = exp(-dot(p, p)); if (w < 0.012) discard;
  float a = w * vColor.a; fragColor = vec4(vColor.rgb * a, a);
}`;
function splatInstances(phase) {
  const data = new Float32Array(1200 * 10);
  for (let i = 0; i < 1200; i++) {
    const o = i * 10, ang = hash01(i, 3) * Math.PI + phase * 0.5, rx = 0.04 + 0.11 * hash01(i, 4);
    const ry = rx * (0.35 + 0.6 * hash01(i, 5)), c = Math.cos(ang), s = Math.sin(ang);
    data[o] = (hash01(i, 1) * 2 - 1) * 0.86 + 0.05 * Math.sin(phase * 3.1 + i * 0.11);
    data[o + 1] = (hash01(i, 2) * 2 - 1) * 0.78 + 0.04 * Math.cos(phase * 2.3 + i * 0.07);
    data[o + 2] = c * rx; data[o + 3] = s * rx; data[o + 4] = -s * ry; data[o + 5] = c * ry;
    for (let k = 0; k < 4; k++) data[o + 6 + k] = 0.22 + 0.68 * hash01(i, 6 + k);
  }
  return data;
}
function gaussianSplatState() {
  const { doc, node } = glDocument(640, 480, { webgl2: true });
  const program = glProgram(doc, node, SPLAT_VS, SPLAT_FS);
  const quadVbo = glBuffer(doc, node), instVbo = glBuffer(doc, node);
  const setup = cmdBuf().bindBuffer(GL.ARRAY_BUFFER, quadVbo).bufferData(GL.ARRAY_BUFFER, FSQ_BYTES)
    .bindBuffer(GL.ARRAY_BUFFER, instVbo).bufferData(GL.ARRAY_BUFFER, floatBytes(splatInstances(0))).useProgram(program);
  const corner = attribLocation(doc, node, program, "aCorner"); setup.bindBuffer(GL.ARRAY_BUFFER, quadVbo).enableVertexAttribArray(corner).vertexAttribPointer(corner, 2, GL.FLOAT, false, 8, 0).bindBuffer(GL.ARRAY_BUFFER, instVbo);
  for (const [name, size, offset] of [["aCenter", 2, 0], ["aAxis", 2, 8], ["aMinor", 2, 16], ["aColor", 4, 24]]) {
    const loc = attribLocation(doc, node, program, name);
    setup.enableVertexAttribArray(loc).vertexAttribPointer(loc, size, GL.FLOAT, false, 40, offset).vertexAttribDivisor(loc, 1);
  }
  execChecked(doc, node, setup.finish());
  const frames = [0, 1].map((phase) => frameBuf(640, 480, [0.02, 0.03, 0.05])
    .enable(GL.BLEND).blendFunc(GL.ONE, GL.ONE_MINUS_SRC_ALPHA).useProgram(program)
    .bindBuffer(GL.ARRAY_BUFFER, instVbo).bufferData(GL.ARRAY_BUFFER, floatBytes(splatInstances(phase)))
    .drawArraysInstanced(GL.TRIANGLES, 0, 6, 1200).finish());
  return frameState("gaussian-splat-sort", doc, node, frames, (d, n) => {
    check(checkGrid("gaussian-splat-sort", d, n, 640, 480) > 500, "gaussian-splat-sort checksum low");
  });
}
const RAYMARCH_FS = `#version 300 es
precision highp float; in vec2 vUv; out vec4 fragColor;
float map(vec3 p) {
  float sphere = length(p - vec3(-0.55, 0.1, 0.0)) - 0.62;
  vec2 q = vec2(length(p.xz - vec2(0.65, 0.25)) - 0.5, p.y + 0.1);
  return min(sphere, length(q) - 0.18);
}
vec3 normalAt(vec3 p) {
  vec2 e = vec2(0.0015, 0.0);
  return normalize(vec3(map(p + e.xyy) - map(p - e.xyy), map(p + e.yxy) - map(p - e.yxy), map(p + e.yyx) - map(p - e.yyx)));
}
float shadow(vec3 ro, vec3 rd) {
  float res = 1.0, t = 0.06;
  for (int i = 0; i < 8; i++) {
    float h = map(ro + rd * t); res = min(res, 8.0 * h / t); t += clamp(h, 0.04, 0.35);
    if (res < 0.02 || t > 3.5) break;
  }
  return clamp(res, 0.0, 1.0);
}
void main() {
  vec3 ro = vec3(0.0, 0.0, 3.4), rd = normalize(vec3((vUv * 2.0 - 1.0) * vec2(1.3333, 1.0), -1.6));
  float t = 0.0, hit = 0.0;
  for (int i = 0; i < 56; i++) {
    float d = map(ro + rd * t); if (d < 0.0015) { hit = 1.0; break; }
    t += d * 0.85; if (t > 8.0) break;
  }
  vec3 col = mix(vec3(0.02, 0.03, 0.06), vec3(0.1, 0.16, 0.28), vUv.y);
  if (hit > 0.5) {
    vec3 p = ro + rd * t, n = normalAt(p), l = normalize(vec3(0.6, 0.8, 0.4));
    float diff = clamp(dot(n, l), 0.0, 1.0), sh = shadow(p + n * 0.02, l);
    vec3 albedo = mix(vec3(0.85, 0.35, 0.22), vec3(0.24, 0.6, 0.85), 0.5 + 0.5 * n.y);
    col = albedo * (0.15 + 0.9 * diff * sh) + vec3(0.04, 0.06, 0.09) * (0.5 + 0.5 * n.y);
  }
  fragColor = vec4(pow(clamp(col, 0.0, 1.0), vec3(0.4545)), 1.0);
}`;
function raymarchSdfState() {
  const { doc, node } = glDocument(320, 240, { webgl2: true });
  const program = glProgram(doc, node, FSQ_VS, RAYMARCH_FS);
  fullscreenQuad(doc, node, program);
  const frames = [frameBuf(320, 240, [0.01, 0.02, 0.04]).useProgram(program).drawArrays(GL.TRIANGLES, 0, 6).finish()];
  return frameState("raymarch-sdf-volumetric", doc, node, frames, (d, n) => {
    checkGrid("raymarch-sdf-volumetric", d, n, 320, 240, { fullscreen: true });
    check(sumRgb(pixel(d, n, 160, 120)) > 80, "raymarch-sdf-volumetric center dark");
  });
}
const TAA_SCENE_FS = `#version 300 es
precision highp float; in vec2 vUv; uniform float uFrame; out vec4 fragColor;
void main() {
  vec2 p = vUv * 2.0 - 1.0;
  float d = length(p - vec2(sin(uFrame) * 0.4, cos(uFrame * 0.7) * 0.3));
  vec3 col = vec3(0.06, 0.09, 0.16) + vec3(2.6, 1.1, 0.35) * exp(-d * 3.2);
  fragColor = vec4(col + vec3(0.2, 0.8, 1.8) * (1.0 - smoothstep(0.05, 0.45, abs(p.y + 0.35 * sin(p.x * 4.0 + uFrame)))), 1.0);
}`;
const TAA_FS = `#version 300 es
precision highp float; in vec2 vUv; uniform sampler2D uScene; uniform sampler2D uHistory; uniform vec2 uTexel; out vec4 fragColor;
void main() {
  vec3 cur = texture(uScene, vUv).rgb, lo = cur, hi = cur;
  for (int i = 0; i < 9; i++) {
    vec2 o = vec2(float(i % 3) - 1.0, float(i / 3) - 1.0) * uTexel;
    vec3 c = texture(uScene, vUv + o).rgb; lo = min(lo, c); hi = max(hi, c);
  }
  fragColor = vec4(mix(clamp(texture(uHistory, vUv).rgb, lo, hi), cur, 0.12), 1.0);
}`;
const TAA_PRESENT_FS = `#version 300 es
precision highp float; in vec2 vUv; uniform sampler2D uHistory; out vec4 fragColor;
void main() {
  vec3 c = texture(uHistory, vUv).rgb; c = c / (1.0 + c); fragColor = vec4(pow(c, vec3(0.4545)), 1.0);
}`;
function hdrTaaState() {
  const { doc, node } = glDocument(400, 300, { webgl2: true });
  const sceneProg = glProgram(doc, node, FSQ_VS, TAA_SCENE_FS), taaProg = glProgram(doc, node, FSQ_VS, TAA_FS);
  const presentProg = glProgram(doc, node, FSQ_VS, TAA_PRESENT_FS); fullscreenQuad(doc, node, sceneProg);
  const sceneTex = makeTexture(doc, node, 400, 300, GL.RGBA16F, GL.RGBA, GL.HALF_FLOAT), sceneFbo = makeFbo(doc, node, "taa scene", [[GL.COLOR_ATTACHMENT0, sceneTex]]);
  const histATex = makeTexture(doc, node, 400, 300, GL.RGBA16F, GL.RGBA, GL.HALF_FLOAT), histAFbo = makeFbo(doc, node, "taa hist a", [[GL.COLOR_ATTACHMENT0, histATex]]);
  const histBTex = makeTexture(doc, node, 400, 300, GL.RGBA16F, GL.RGBA, GL.HALF_FLOAT), histBFbo = makeFbo(doc, node, "taa hist b", [[GL.COLOR_ATTACHMENT0, histBTex]]);
  execChecked(doc, node, cmdBuf().bindFramebuffer(GL.FRAMEBUFFER, histAFbo).clearColor(0, 0, 0, 1).clear(GL.COLOR_BUFFER_BIT)
    .bindFramebuffer(GL.FRAMEBUFFER, histBFbo).clear(GL.COLOR_BUFFER_BIT).bindFramebuffer(GL.FRAMEBUFFER, 0)
    .useProgram(taaProg).uniform1iv(uniformLocation(doc, node, taaProg, "uScene"), [0])
    .uniform1iv(uniformLocation(doc, node, taaProg, "uHistory"), [1]).uniform2fv(uniformLocation(doc, node, taaProg, "uTexel"), [1 / 400, 1 / 300])
    .useProgram(presentProg).uniform1iv(uniformLocation(doc, node, presentProg, "uHistory"), [0]).finish());
  const uFrame = uniformLocation(doc, node, sceneProg, "uFrame"), frames = [0, 1].map((phase) => cmdBuf()
    .bindFramebuffer(GL.FRAMEBUFFER, sceneFbo).viewport(0, 0, 400, 300)
    .disable(GL.DEPTH_TEST).disable(GL.BLEND).disable(GL.CULL_FACE).disable(GL.SCISSOR_TEST)
    .depthMask(false).useProgram(sceneProg).uniform1fv(uFrame, [phase * 1.3]).drawArrays(GL.TRIANGLES, 0, 6)
    .bindFramebuffer(GL.FRAMEBUFFER, phase === 0 ? histAFbo : histBFbo).useProgram(taaProg)
    .activeTexture(GL.TEXTURE0).bindTexture(GL.TEXTURE_2D, sceneTex)
    .activeTexture(GL.TEXTURE1).bindTexture(GL.TEXTURE_2D, phase === 0 ? histBTex : histATex)
    .drawArrays(GL.TRIANGLES, 0, 6).bindFramebuffer(GL.FRAMEBUFFER, 0).useProgram(presentProg)
    .activeTexture(GL.TEXTURE0).bindTexture(GL.TEXTURE_2D, phase === 0 ? histATex : histBTex)
    .drawArrays(GL.TRIANGLES, 0, 6).finish());
  return frameState("hdr-taa-pingpong", doc, node, frames, (d, n) => {
    checkGrid("hdr-taa-pingpong", d, n, 400, 300, { fullscreen: true });
    check(sumRgb(pixel(d, n, 200, 150)) > 80, "hdr-taa-pingpong center dark");
  });
}
const DOF_SCENE_FS = `#version 300 es
precision highp float; in vec2 vUv; out vec4 fragColor;
void main() {
  vec2 p = vUv * 2.0 - 1.0;
  float d1 = length(p - vec2(-0.45, 0.15)), d2 = length(p - vec2(0.42, -0.2)), d3 = length(p - vec2(0.05, 0.45));
  float depth = 0.85; vec3 col = vec3(0.03, 0.04, 0.07);
  if (d1 < 0.36) { depth = 0.25; col = vec3(2.4, 0.7, 0.3) * (1.0 - 0.6 * d1 / 0.36); }
  if (d2 < 0.3 && 0.25 < depth) { depth = 0.45; col = vec3(0.3, 1.8, 0.6) * (1.0 - 0.6 * d2 / 0.3); }
  if (d3 < 0.26 && 0.45 < depth) { depth = 0.7; col = vec3(0.3, 0.5, 2.0) * (1.0 - 0.6 * d3 / 0.26); }
  gl_FragDepth = depth; fragColor = vec4(col, 1.0);
}`;
const DOF_GATHER_FS = `#version 300 es
precision highp float; in vec2 vUv; uniform sampler2D uColor; uniform sampler2D uDepth; uniform vec2 uTexel; out vec4 fragColor;
vec2 tap(int i) {
  if (i == 0) return vec2(-0.326, -0.406); if (i == 1) return vec2(-0.840, -0.074); if (i == 2) return vec2(-0.696, 0.457);
  if (i == 3) return vec2(-0.203, 0.621); if (i == 4) return vec2(0.962, -0.195); if (i == 5) return vec2(0.473, -0.480);
  if (i == 6) return vec2(0.519, 0.767); if (i == 7) return vec2(0.185, -0.893); if (i == 8) return vec2(0.507, 0.064);
  if (i == 9) return vec2(0.896, 0.412); if (i == 10) return vec2(-0.322, -0.933); return vec2(-0.792, -0.598);
}
void main() {
  float depth = texture(uDepth, vUv).r;
  float radius = abs(clamp((depth - 0.55) * 2.2, -1.0, 1.0)) * 9.0;
  vec3 acc = texture(uColor, vUv).rgb * 1.4; float wsum = 1.4;
  for (int i = 0; i < 12; i++) {
    vec2 o = tap(i); vec3 c = texture(uColor, vUv + o * uTexel * (1.0 + radius)).rgb;
    float w = 1.0 / (1.0 + dot(o, o) * 2.0); acc += c * w; wsum += w;
  }
  vec3 col = acc / wsum; col = col / (1.0 + col); fragColor = vec4(pow(col, vec3(0.4545)), 1.0);
}`;
function dofBokehState() {
  const { doc, node } = glDocument(400, 300, { webgl2: true });
  const sceneProg = glProgram(doc, node, FSQ_VS, DOF_SCENE_FS), gatherProg = glProgram(doc, node, FSQ_VS, DOF_GATHER_FS);
  fullscreenQuad(doc, node, sceneProg);
  const colorTex = makeTexture(doc, node, 400, 300, GL.RGBA16F, GL.RGBA, GL.HALF_FLOAT), depthTex = makeTexture(doc, node, 400, 300, DEPTH32F, GL.DEPTH_COMPONENT, GL.FLOAT);
  const sceneFbo = makeFbo(doc, node, "dof scene", [[GL.COLOR_ATTACHMENT0, colorTex], [GL.DEPTH_ATTACHMENT, depthTex]]);
  execChecked(doc, node, cmdBuf().useProgram(gatherProg)
    .uniform1iv(uniformLocation(doc, node, gatherProg, "uColor"), [0]).uniform1iv(uniformLocation(doc, node, gatherProg, "uDepth"), [1])
    .uniform2fv(uniformLocation(doc, node, gatherProg, "uTexel"), [1 / 400, 1 / 300]).finish());
  const frames = [cmdBuf().bindFramebuffer(GL.FRAMEBUFFER, sceneFbo).viewport(0, 0, 400, 300)
    .enable(GL.DEPTH_TEST).depthFunc(GL.ALWAYS).depthMask(true)
    .disable(GL.BLEND).disable(GL.CULL_FACE).disable(GL.SCISSOR_TEST)
    .clearColor(0.03, 0.04, 0.07, 1).clearDepth(1).clear(GL.COLOR_BUFFER_BIT | GL.DEPTH_BUFFER_BIT)
    .useProgram(sceneProg).drawArrays(GL.TRIANGLES, 0, 6)
    .bindFramebuffer(GL.FRAMEBUFFER, 0).disable(GL.DEPTH_TEST).depthMask(false).useProgram(gatherProg)
    .activeTexture(GL.TEXTURE0).bindTexture(GL.TEXTURE_2D, colorTex)
    .activeTexture(GL.TEXTURE1).bindTexture(GL.TEXTURE_2D, depthTex).drawArrays(GL.TRIANGLES, 0, 6).finish()];
  return frameState("dof-bokeh-gather", doc, node, frames, (d, n) => {
    checkGrid("dof-bokeh-gather", d, n, 400, 300, { fullscreen: true });
    check(sumRgb(pixel(d, n, 200, 150)) > 60, "dof-bokeh-gather center dark");
  });
}
const CHURN_SCENE_FS = `#version 300 es
precision highp float; in vec2 vUv; uniform float uFrame; out vec4 fragColor;
void main() {
  vec2 p = vUv * 2.0 - 1.0;
  float d = length(p - vec2(sin(uFrame * 1.3) * 0.4, cos(uFrame * 0.9) * 0.35));
  vec3 col = vec3(0.05, 0.08, 0.14) + vec3(2.4, 1.2, 0.4) * exp(-d * 3.0);
  fragColor = vec4(col + vec3(0.25, 0.9, 1.7) * (1.0 - smoothstep(0.05, 0.45, abs(p.y - 0.4 * sin(p.x * 3.0 + uFrame)))), 1.0);
}`;
const CHURN_COPY_FS = `#version 300 es
precision highp float; in vec2 vUv; uniform sampler2D uTex; out vec4 fragColor;
void main() {
  vec3 c = texture(uTex, vUv).rgb; c = c / (1.0 + c); fragColor = vec4(pow(c, vec3(0.4545)), 1.0);
}`;
function fboChurnState() {
  const { doc, node } = glDocument(400, 300, { webgl2: true });
  const sceneProg = glProgram(doc, node, FSQ_VS, CHURN_SCENE_FS), copyProg = glProgram(doc, node, FSQ_VS, CHURN_COPY_FS);
  fullscreenQuad(doc, node, sceneProg);
  const hdrTex = makeTexture(doc, node, 400, 300, GL.RGBA16F, GL.RGBA, GL.HALF_FLOAT), hdrFbo = makeFbo(doc, node, "churn hdr", [[GL.COLOR_ATTACHMENT0, hdrTex]]);
  const outTex = makeTexture(doc, node, 400, 300, GL.RGBA8, GL.RGBA, GL.UNSIGNED_BYTE), outFbo = makeFbo(doc, node, "churn out", [[GL.COLOR_ATTACHMENT0, outTex]]);
  execChecked(doc, node, cmdBuf().useProgram(copyProg).uniform1iv(uniformLocation(doc, node, copyProg, "uTex"), [0]).finish());
  const uFrame = uniformLocation(doc, node, sceneProg, "uFrame"), sizes = [[320, 240], [400, 300]];
  const frames = [0, 1].map((phase) => {
    const [w, h] = sizes[phase];
    return cmdBuf().bindTexture(GL.TEXTURE_2D, hdrTex).texImage2D(GL.TEXTURE_2D, 0, GL.RGBA16F, w, h, null, { format: GL.RGBA, type: GL.HALF_FLOAT })
      .bindFramebuffer(GL.FRAMEBUFFER, hdrFbo).framebufferTexture2D(GL.FRAMEBUFFER, GL.COLOR_ATTACHMENT0, GL.TEXTURE_2D, hdrTex, 0)
      .viewport(0, 0, w, h).disable(GL.DEPTH_TEST).disable(GL.BLEND).disable(GL.CULL_FACE).disable(GL.SCISSOR_TEST)
      .depthMask(false).useProgram(sceneProg).uniform1fv(uFrame, [phase * 1.1]).clearColor(0, 0, 0, 1).clear(GL.COLOR_BUFFER_BIT).drawArrays(GL.TRIANGLES, 0, 6)
      .bindTexture(GL.TEXTURE_2D, outTex).texImage2D(GL.TEXTURE_2D, 0, GL.RGBA8, w, h, null, { format: GL.RGBA, type: GL.UNSIGNED_BYTE })
      .bindFramebuffer(GL.FRAMEBUFFER, outFbo).framebufferTexture2D(GL.FRAMEBUFFER, GL.COLOR_ATTACHMENT0, GL.TEXTURE_2D, outTex, 0)
      .useProgram(copyProg).bindTexture(GL.TEXTURE_2D, hdrTex).drawArrays(GL.TRIANGLES, 0, 6)
      .bindFramebuffer(GL.FRAMEBUFFER, 0).viewport(0, 0, 400, 300).bindTexture(GL.TEXTURE_2D, outTex).drawArrays(GL.TRIANGLES, 0, 6).finish();
  });
  return frameState("fbo-null-alloc-churn", doc, node, frames, (d, n) => {
    checkGrid("fbo-null-alloc-churn", d, n, 400, 300, { fullscreen: true });
    check(sumRgb(pixel(d, n, 200, 150)) > 60, "fbo-null-alloc-churn center dark");
  });
}
const FOLIAGE_VS = `#version 300 es
layout(location = 0) in vec2 aCorner; layout(location = 1) in vec3 aPos; layout(location = 2) in vec2 aSize; layout(location = 3) in float aPhase;
uniform mat4 uMvp; uniform float uTime; out vec2 vUv; out float vShade;
void main() {
  float bend = aCorner.y * 0.5 + 0.5, sway = sin(uTime * 1.6 + aPhase * 6.28) * 0.35 * bend * bend;
  vec3 world = aPos + vec3(aCorner.x * aSize.x + sway, aCorner.y * aSize.y, 0.0);
  vUv = aCorner * 0.5 + 0.5; vShade = 0.5 + 0.5 * bend; gl_Position = uMvp * vec4(world, 1.0);
}`;
const FOLIAGE_FS = `#version 300 es
precision highp float; in vec2 vUv; in float vShade; uniform sampler2D uLeaf; out vec4 fragColor;
void main() {
  vec4 t = texture(uLeaf, vUv); if (t.a < 0.4) discard; fragColor = vec4(t.rgb * vShade, 1.0);
}`;
function leafBytes() {
  const out = new Uint8Array(128 * 128 * 4); for (let i = 0; i < 128 * 128; i++) {
    const u = ((i % 128) + 0.5) / 64 - 1, v = (((i / 128) | 0) + 0.5) / 64 - 1;
    const half = 0.5 * Math.pow(Math.max(0, 1 - v * v), 0.7) * (1 + 0.08 * Math.sin(v * 22));
    if (Math.abs(u) > half) continue;
    const t = 1 - Math.abs(u) / half, vein = Math.abs(u) < half * 0.14 || Math.abs(Math.sin(v * 14)) < 0.12;
    out[i * 4] = vein ? 40 : 60 + 50 * t; out[i * 4 + 1] = vein ? 120 : 150 + 70 * t; out[i * 4 + 2] = 55; out[i * 4 + 3] = 255;
  }
  return out;
}
function foliageInstances() {
  const data = new Float32Array(400 * 6);
  for (let i = 0; i < 400; i++) {
    const o = i * 6;
    data[o] = ((i % 20) / 19 - 0.5) * 9 + (hash01(i, 1) - 0.5) * 0.6; data[o + 1] = (((i / 20) | 0) / 19 - 0.5) * 4.6 + (hash01(i, 2) - 0.5) * 0.5;
    data[o + 2] = -3 - 6 * hash01(i, 3); data[o + 3] = 0.45 + 0.35 * hash01(i, 4); data[o + 4] = 0.7 + 0.5 * hash01(i, 5); data[o + 5] = hash01(i, 6);
  }
  return data;
}
function instancedFoliageState() {
  const { doc, node } = glDocument(640, 480, { webgl2: true });
  const program = glProgram(doc, node, FOLIAGE_VS, FOLIAGE_FS);
  const quadVbo = glBuffer(doc, node), instVbo = glBuffer(doc, node), leafTex = glCreateObj(doc, node, OBJ.TEXTURE, 0);
  const setup = cmdBuf().activeTexture(GL.TEXTURE0).bindTexture(GL.TEXTURE_2D, leafTex)
    .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MIN_FILTER, GL.LINEAR_MIPMAP_LINEAR).texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MAG_FILTER, GL.LINEAR)
    .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_S, GL.CLAMP_TO_EDGE).texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_T, GL.CLAMP_TO_EDGE)
    .texImage2D(GL.TEXTURE_2D, 0, GL.RGBA8, 128, 128, leafBytes(), { format: GL.RGBA, type: GL.UNSIGNED_BYTE }).generateMipmap(GL.TEXTURE_2D)
    .bindBuffer(GL.ARRAY_BUFFER, quadVbo).bufferData(GL.ARRAY_BUFFER, FSQ_BYTES).bindBuffer(GL.ARRAY_BUFFER, instVbo)
    .bufferData(GL.ARRAY_BUFFER, floatBytes(foliageInstances())).useProgram(program);
  const corner = attribLocation(doc, node, program, "aCorner");
  setup.enableVertexAttribArray(corner).vertexAttribPointer(corner, 2, GL.FLOAT, false, 8, 0);
  for (const [name, size, offset] of [["aPos", 3, 0], ["aSize", 2, 12], ["aPhase", 1, 20]]) {
    const loc = attribLocation(doc, node, program, name);
    setup.enableVertexAttribArray(loc).vertexAttribPointer(loc, size, GL.FLOAT, false, 24, offset).vertexAttribDivisor(loc, 1);
  }
  const uTime = uniformLocation(doc, node, program, "uTime");
  setup.uniformMatrix4fv(uniformLocation(doc, node, program, "uMvp"), false, perspective(Math.PI / 4, 640 / 480, 0.1, 60)).uniform1iv(uniformLocation(doc, node, program, "uLeaf"), [0]);
  execChecked(doc, node, setup.finish());
  const frames = [0, 1].map((phase) => cmdBuf().bindFramebuffer(GL.FRAMEBUFFER, 0).viewport(0, 0, 640, 480)
    .enable(GL.DEPTH_TEST).depthFunc(GL.LESS).depthMask(true).disable(GL.BLEND).disable(GL.CULL_FACE).disable(GL.SCISSOR_TEST)
    .clearColor(0.05, 0.08, 0.12, 1).clearDepth(1).clear(GL.COLOR_BUFFER_BIT | GL.DEPTH_BUFFER_BIT)
    .useProgram(program).uniform1fv(uTime, [phase * 1.9]).activeTexture(GL.TEXTURE0).bindTexture(GL.TEXTURE_2D, leafTex)
    .drawArraysInstanced(GL.TRIANGLES, 0, 6, 400).finish());
  return frameState("instanced-foliage-cutout", doc, node, frames, (d, n) => {
    let green = 0, checksum = 0;
    for (const [x, y] of [[160, 120], [320, 240], [480, 360], [320, 120], [240, 300]]) {
      const p = pixel(d, n, x, y);
      check(p.length === 4 && p[3] === 255, `instanced-foliage-cutout sample ${p.join(",")}`);
      if (p[1] > p[0] + 20 && p[1] > p[2] + 20) green++;
      checksum = (checksum * 31 + p[0] + p[1] * 3 + p[2] * 7 + p[3] * 13) >>> 0;
    }
    check(green >= 1 && checksum !== 0, `instanced-foliage-cutout green ${green}`);
  });
}
const ATLAS_FS = `#version 300 es
precision highp float; in vec2 vUv; uniform sampler2D uAtlas; uniform sampler2D uDetail; uniform sampler2D uMap; out vec4 fragColor;
void main() {
  vec2 grid = vUv * vec2(20.0, 15.0), cell = floor(grid), local = fract(grid);
  float index = floor(texture(uMap, (cell + 0.5) / vec2(20.0, 15.0)).r * 63.0 + 0.5);
  vec2 tile = vec2(mod(index, 8.0), floor(index / 8.0)), uv = (tile + local) / 8.0;
  vec3 col = texture(uAtlas, uv).rgb; float detail = texture(uDetail, uv).r; fragColor = vec4(col * (0.65 + 0.5 * detail), 1.0);
}`;
function atlasBytes(size, channels) {
  const out = new Uint8Array(size * size * channels);
  for (let i = 0; i < out.length; i++) out[i] = channels === 4 && i % 4 === 3 ? 255 : 60 + ((i * 7) % 180);
  return out;
}
function tileBytes(phase, tile) {
  const rgba = new Uint8Array(16 * 16 * 4), r8 = new Uint8Array(16 * 16);
  for (let i = 0; i < 256; i++) {
    const stripe = (((i % 16) + ((i / 16) | 0) + tile + phase) >> 2) & 1;
    rgba[i * 4] = tile === 0 ? 255 : 70 + ((tile * 37 + phase * 19) % 150); rgba[i * 4 + 1] = tile === 0 ? 225 : 80 + ((tile * 11) % 120);
    rgba[i * 4 + 2] = tile === 0 ? 190 : stripe ? 220 : 60; rgba[i * 4 + 3] = 255; r8[i] = tile === 0 ? 255 : stripe ? 240 : 80;
  }
  return { rgba, r8 };
}
function tileMapBytes() {
  const out = new Uint8Array(20 * 15 * 4); for (let i = 0; i < 300; i++) { out[i * 4] = Math.round((((i * 13 + (i % 20) * 3) % 64) * 255) / 63); out[i * 4 + 1] = 255; out[i * 4 + 2] = 255; out[i * 4 + 3] = 255; }
  return out;
}
function atlasSubimageState() {
  const { doc, node } = glDocument(640, 480, { webgl2: true });
  const program = glProgram(doc, node, FSQ_VS, ATLAS_FS);
  fullscreenQuad(doc, node, program);
  const atlasTex = makeTexture(doc, node, 128, 128, GL.RGBA8, GL.RGBA, GL.UNSIGNED_BYTE, atlasBytes(128, 4));
  const detailTex = makeTexture(doc, node, 128, 128, R8, RED, GL.UNSIGNED_BYTE, atlasBytes(128, 1)), mapTex = makeTexture(doc, node, 20, 15, GL.RGBA8, GL.RGBA, GL.UNSIGNED_BYTE, tileMapBytes());
  execChecked(doc, node, cmdBuf().useProgram(program).uniform1iv(uniformLocation(doc, node, program, "uAtlas"), [0])
    .uniform1iv(uniformLocation(doc, node, program, "uDetail"), [1]).uniform1iv(uniformLocation(doc, node, program, "uMap"), [2]).finish());
  const frames = [0, 1].map((phase) => {
    const buf = frameBuf(640, 480, [0, 0, 0]).useProgram(program).activeTexture(GL.TEXTURE0).bindTexture(GL.TEXTURE_2D, atlasTex);
    for (let t = 0; t < 4; t++) buf.texSubImage2D(GL.TEXTURE_2D, 0, [t * 16, 0, 16, 16], tileBytes(phase, t).rgba, { format: GL.RGBA, type: GL.UNSIGNED_BYTE });
    buf.activeTexture(GL.TEXTURE1).bindTexture(GL.TEXTURE_2D, detailTex);
    for (let t = 0; t < 4; t++) buf.texSubImage2D(GL.TEXTURE_2D, 0, [t * 16, 0, 16, 16], tileBytes(phase, t).r8, { format: RED, type: GL.UNSIGNED_BYTE });
    return buf.activeTexture(GL.TEXTURE2).bindTexture(GL.TEXTURE_2D, mapTex).drawArrays(GL.TRIANGLES, 0, 6).finish();
  });
  return frameState("pbo-atlas-subimage", doc, node, frames, (d, n) => {
    checkGrid("pbo-atlas-subimage", d, n, 640, 480, { fullscreen: true }); check(sumRgb(pixel(d, n, 16, 16)) > 450, "pbo-atlas-subimage patched tile dark");
  });
}
const SCISSOR_VS = `#version 300 es
layout(location = 0) in vec2 aPos; uniform vec4 uPanel; out vec2 vLocal;
void main() {
  vec2 ext = uPanel.zw + 6.0; vLocal = aPos * ext;
  gl_Position = vec4((uPanel.xy + vLocal) / vec2(320.0, 240.0) - 1.0, 0.0, 1.0);
}`;
const SCISSOR_FS = `#version 300 es
precision highp float; in vec2 vLocal; uniform vec2 uHalf; uniform float uRadius; uniform vec4 uColor; out vec4 fragColor;
void main() {
  vec2 q = abs(vLocal) - (uHalf - vec2(uRadius));
  float d = length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - uRadius;
  float body = 1.0 - smoothstep(-1.0, 1.0, d), border = body * smoothstep(-3.5, -1.0, d);
  float shadow = (1.0 - smoothstep(0.0, 8.0, d + 2.0)) * 0.35;
  vec3 rgb = mix(vec3(0.02, 0.03, 0.06), uColor.rgb + vec3(0.35, 0.45, 0.6) * border, body);
  float a = body * uColor.a + (1.0 - body) * shadow; if (a < 0.004) discard;
  fragColor = vec4(rgb * a, a);
}`;
function scissorSdfUiState() {
  const { doc, node } = glDocument(640, 480, { webgl2: true });
  const program = glProgram(doc, node, SCISSOR_VS, SCISSOR_FS); fullscreenQuad(doc, node, program);
  const uPanel = uniformLocation(doc, node, program, "uPanel"), uRadius = uniformLocation(doc, node, program, "uRadius"), uColor = uniformLocation(doc, node, program, "uColor");
  const buf = frameBuf(640, 480, [0.06, 0.07, 0.09]).enable(GL.BLEND).blendFunc(GL.ONE, GL.ONE_MINUS_SRC_ALPHA)
    .enable(GL.SCISSOR_TEST).useProgram(program).uniform2fv(uniformLocation(doc, node, program, "uHalf"), [24, 32]);
  for (let i = 0; i < 60; i++) {
    const cx = (i % 10) * 64 + 32, cy = ((i / 10) | 0) * 80 + 40;
    buf.scissor(cx - 30, cy - 38, 60, 76).uniform4fv(uPanel, [cx, cy, 24, 32]).uniform1fv(uRadius, [4 + 6 * hash01(i, 4)])
      .uniform4fv(uColor, [0.25 + 0.65 * hash01(i, 1), 0.25 + 0.65 * hash01(i, 2), 0.3 + 0.6 * hash01(i, 3), 0.85]).drawArrays(GL.TRIANGLES, 0, 6);
  }
  const frames = [buf.disable(GL.SCISSOR_TEST).finish()];
  return frameState("scissor-sdf-ui", doc, node, frames, (d, n) => {
    const bg = pixel(d, n, 2, 2);
    let checksum = 0, lit = 0;
    for (let i = 0; i < 60; i += 7) {
      const cx = (i % 10) * 64 + 32, cy = ((i / 10) | 0) * 80 + 40;
      const p = pixel(d, n, cx, cy);
      check(p.length === 4 && p[3] === 255, `scissor-sdf-ui sample ${p.join(",")}`);
      if (sumRgb(p) > sumRgb(bg) + 30) lit++;
      checksum = (checksum * 31 + p[0] + p[1] * 3 + p[2] * 7 + p[3] * 13) >>> 0;
    }
    check(lit >= 8 && checksum !== 0, `scissor-sdf-ui only ${lit} lit panels`);
    const gap = pixel(d, n, 64, 40);
    check(gap.join(",") === bg.join(","), `scissor-sdf-ui scissor leak ${gap.join(",")}`);
  });
}
/** Registers the modern WebGL2 benchmark cases.
 * @returns {void} */
export function registerWebglCorpusModernCases({ runWebgl }) {
  for (const [name, setup] of [
    ["webgl.gaussian-splat-sort", gaussianSplatState], ["webgl.raymarch-sdf-volumetric", raymarchSdfState],
    ["webgl.hdr-taa-pingpong", hdrTaaState], ["webgl.dof-bokeh-gather", dofBokehState],
    ["webgl.fbo-null-alloc-churn", fboChurnState], ["webgl.instanced-foliage-cutout", instancedFoliageState],
    ["webgl.pbo-atlas-subimage", atlasSubimageState], ["webgl.scissor-sdf-ui", scissorSdfUiState],
  ]) runWebgl(name, runFrame, setup);
}

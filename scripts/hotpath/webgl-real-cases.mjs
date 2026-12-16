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

// WebGL 2 constant missing from the shared helper table.
const RGBA32F = 0x8814;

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

function project(mvp, x, y, z, width, height) {
  const cx = mvp[0] * x + mvp[4] * y + mvp[8] * z + mvp[12];
  const cy = mvp[1] * x + mvp[5] * y + mvp[9] * z + mvp[13];
  const cw = mvp[3] * x + mvp[7] * y + mvp[11] * z + mvp[15];
  const nx = cx / cw;
  const ny = cy / cw;
  return [
    Math.max(0, Math.min(width - 1, Math.round((nx * 0.5 + 0.5) * width))),
    Math.max(0, Math.min(height - 1, Math.round((ny * 0.5 + 0.5) * height))),
  ];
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

const QUAD_BYTES = floatBytes([-1, -1, 1, -1, -1, 1, 1, -1, 1, 1, -1, 1]);

// -- webgl.unreal-bloom ------------------------------------------------------------------

const BLOOM_SCENE_VS = `#version 300 es
precision highp float;
layout(location = 0) in vec3 aPos;
layout(location = 1) in vec3 aNormal;
uniform mat4 uMvp;
uniform mat4 uModel;
uniform mat3 uNormalMat;
out vec3 vNormal;
out vec3 vWorld;
void main() {
  vNormal = uNormalMat * aNormal;
  vWorld = (uModel * vec4(aPos, 1.0)).xyz;
  gl_Position = uMvp * vec4(aPos, 1.0);
}`;

const BLOOM_SCENE_FS = `#version 300 es
precision highp float;
in vec3 vNormal;
in vec3 vWorld;
uniform vec3 uEye;
uniform vec3 uLightPos;
uniform vec3 uBaseColor;
out vec4 fragColor;
void main() {
  vec3 N = normalize(vNormal);
  vec3 L = normalize(uLightPos - vWorld);
  vec3 V = normalize(uEye - vWorld);
  vec3 H = normalize(L + V);
  float diff = max(dot(N, L), 0.0);
  float spec = max(dot(N, H), 0.0);
  spec = spec * spec;
  spec = spec * spec;
  spec = spec * spec;
  float rim = 1.0 - max(dot(N, V), 0.0);
  vec3 col = uBaseColor * (0.15 + 0.85 * diff);
  col += vec3(1.0, 0.92, 0.8) * spec * 4.0;
  col += vec3(2.4, 1.5, 0.55) * rim * rim;
  fragColor = vec4(col, 1.0);
}`;

const BLOOM_QUAD_VS = `#version 300 es
precision highp float;
layout(location = 0) in vec2 aPos;
out vec2 vUv;
void main() {
  vUv = aPos * 0.5 + 0.5;
  gl_Position = vec4(aPos, 0.0, 1.0);
}`;

const BLOOM_HIGHPASS_FS = `#version 300 es
precision highp float;
in vec2 vUv;
uniform sampler2D uScene;
uniform float uThreshold;
out vec4 fragColor;
void main() {
  vec3 c = texture(uScene, vUv).rgb;
  float brightness = max(c.r, max(c.g, c.b));
  float contrib = max(brightness - uThreshold, 0.0) / max(brightness, 0.0001);
  fragColor = vec4(c * contrib, 1.0);
}`;

const BLOOM_BLUR_FS = `#version 300 es
precision highp float;
in vec2 vUv;
uniform sampler2D uTex;
uniform vec2 uDir;
out vec4 fragColor;
void main() {
  vec3 sum = texture(uTex, vUv).rgb * 0.1346;
  sum += (texture(uTex, vUv + uDir * 1.0).rgb + texture(uTex, vUv - uDir * 1.0).rgb) * 0.1273;
  sum += (texture(uTex, vUv + uDir * 2.0).rgb + texture(uTex, vUv - uDir * 2.0).rgb) * 0.1078;
  sum += (texture(uTex, vUv + uDir * 3.0).rgb + texture(uTex, vUv - uDir * 3.0).rgb) * 0.0816;
  sum += (texture(uTex, vUv + uDir * 4.0).rgb + texture(uTex, vUv - uDir * 4.0).rgb) * 0.0553;
  sum += (texture(uTex, vUv + uDir * 5.0).rgb + texture(uTex, vUv - uDir * 5.0).rgb) * 0.0336;
  sum += (texture(uTex, vUv + uDir * 6.0).rgb + texture(uTex, vUv - uDir * 6.0).rgb) * 0.0182;
  sum += (texture(uTex, vUv + uDir * 7.0).rgb + texture(uTex, vUv - uDir * 7.0).rgb) * 0.0088;
  fragColor = vec4(sum, 1.0);
}`;

const BLOOM_COMPOSITE_FS = `#version 300 es
precision highp float;
in vec2 vUv;
uniform sampler2D uTex;
uniform float uStrength;
out vec4 fragColor;
void main() {
  fragColor = vec4(texture(uTex, vUv).rgb * uStrength, 1.0);
}`;

const BLOOM_ACES_FS = `#version 300 es
precision highp float;
in vec2 vUv;
uniform sampler2D uTex;
out vec4 fragColor;
vec3 aces(vec3 x) {
  return clamp((x * (2.51 * x + 0.03)) / (x * (2.43 * x + 0.59) + 0.14), 0.0, 1.0);
}
void main() {
  fragColor = vec4(aces(texture(uTex, vUv).rgb), 1.0);
}`;

function unrealBloomState() {
  const { doc, node } = glDocument(800, 600, { webgl2: true });
  const sceneProgram = glProgram(doc, node, BLOOM_SCENE_VS, BLOOM_SCENE_FS);
  const highpassProgram = glProgram(doc, node, BLOOM_QUAD_VS, BLOOM_HIGHPASS_FS);
  const blurProgram = glProgram(doc, node, BLOOM_QUAD_VS, BLOOM_BLUR_FS);
  const compositeProgram = glProgram(doc, node, BLOOM_QUAD_VS, BLOOM_COMPOSITE_FS);
  const acesProgram = glProgram(doc, node, BLOOM_QUAD_VS, BLOOM_ACES_FS);

  const sphere = sphereGeometry(16, 16);
  const sphereVbo = glBuffer(doc, node);
  const sphereIbo = glBuffer(doc, node);
  const quadVbo = glBuffer(doc, node);

  const makeTarget = (width, height) => {
    const tex = glCreateObj(doc, node, OBJ.TEXTURE, 0);
    const fbo = glCreateObj(doc, node, OBJ.FRAMEBUFFER, 0);
    execChecked(
      doc,
      node,
      cmdBuf()
        .activeTexture(GL.TEXTURE0)
        .bindTexture(GL.TEXTURE_2D, tex)
        .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MIN_FILTER, GL.LINEAR)
        .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MAG_FILTER, GL.LINEAR)
        .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_S, GL.CLAMP_TO_EDGE)
        .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_T, GL.CLAMP_TO_EDGE)
        .texImage2D(GL.TEXTURE_2D, 0, GL.RGBA16F, width, height, null, {
          format: GL.RGBA,
          type: GL.HALF_FLOAT,
        })
        .bindFramebuffer(GL.FRAMEBUFFER, fbo)
        .framebufferTexture2D(GL.FRAMEBUFFER, GL.COLOR_ATTACHMENT0, GL.TEXTURE_2D, tex, 0)
        .finish(),
    );
    check(
      doc.webglCheckFramebufferStatus(node, GL.FRAMEBUFFER) === GL.FRAMEBUFFER_COMPLETE,
      `unreal-bloom fbo ${width}x${height} incomplete`,
    );
    return { tex, fbo, width, height };
  };

  const sceneTarget = makeTarget(800, 600);
  const highpassTarget = makeTarget(400, 300);
  const pingA = makeTarget(400, 300);
  const pingB = makeTarget(400, 300);
  const pingC = makeTarget(200, 150);
  const pingD = makeTarget(200, 150);
  const compositeTarget = makeTarget(800, 600);

  const sPos = attribLocation(doc, node, sceneProgram, "aPos");
  const sNormal = attribLocation(doc, node, sceneProgram, "aNormal");
  const uMvp = uniformLocation(doc, node, sceneProgram, "uMvp");
  const uModel = uniformLocation(doc, node, sceneProgram, "uModel");
  const uNormalMat = uniformLocation(doc, node, sceneProgram, "uNormalMat");
  const uEye = uniformLocation(doc, node, sceneProgram, "uEye");
  const uLightPos = uniformLocation(doc, node, sceneProgram, "uLightPos");
  const uBaseColor = uniformLocation(doc, node, sceneProgram, "uBaseColor");

  const qPos = attribLocation(doc, node, highpassProgram, "aPos");
  const uScene = uniformLocation(doc, node, highpassProgram, "uScene");
  const uThreshold = uniformLocation(doc, node, highpassProgram, "uThreshold");
  const uBlurTex = uniformLocation(doc, node, blurProgram, "uTex");
  const uDir = uniformLocation(doc, node, blurProgram, "uDir");
  const uCompTex = uniformLocation(doc, node, compositeProgram, "uTex");
  const uStrength = uniformLocation(doc, node, compositeProgram, "uStrength");
  const uAcesTex = uniformLocation(doc, node, acesProgram, "uTex");

  const model = multiplyMat4(translation(0, 0, 0), scaling(0.72, 0.72, 0.72));
  const mvp = multiplyMat4(
    perspective(Math.PI / 4, 800 / 600, 0.1, 100),
    multiplyMat4(translation(0, 0, -3), model),
  );
  execChecked(
    doc,
    node,
    cmdBuf()
      .viewport(0, 0, 800, 600)
      .disable(GL.DEPTH_TEST)
      .disable(GL.BLEND)
      .disable(GL.CULL_FACE)
      .clearColor(0.02, 0.03, 0.06, 1)
      .clearDepth(1)
      .useProgram(sceneProgram)
      .bindBuffer(GL.ARRAY_BUFFER, sphereVbo)
      .bufferData(GL.ARRAY_BUFFER, sphere.vertexBytes)
      .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, sphereIbo)
      .bufferData(GL.ELEMENT_ARRAY_BUFFER, sphere.indexBytes)
      .bindBuffer(GL.ARRAY_BUFFER, sphereVbo)
      .enableVertexAttribArray(sPos)
      .vertexAttribPointer(sPos, 3, GL.FLOAT, false, 24, 0)
      .enableVertexAttribArray(sNormal)
      .vertexAttribPointer(sNormal, 3, GL.FLOAT, false, 24, 12)
      .uniformMatrix4fv(uMvp, false, mvp)
      .uniformMatrix4fv(uModel, false, model)
      .uniformMatrix3fv(uNormalMat, false, IDENTITY3)
      .uniform3fv(uEye, [0, 0, 3])
      .uniform3fv(uLightPos, [1.2, 2.0, 2.6])
      .uniform3fv(uBaseColor, [0.18, 0.42, 0.78])
      .bindBuffer(GL.ARRAY_BUFFER, quadVbo)
      .bufferData(GL.ARRAY_BUFFER, QUAD_BYTES)
      .enableVertexAttribArray(qPos)
      .vertexAttribPointer(qPos, 2, GL.FLOAT, false, 8, 0)
      .useProgram(highpassProgram)
      .uniform1iv(uScene, [0])
      .uniform1fv(uThreshold, [0.65])
      .useProgram(blurProgram)
      .uniform1iv(uBlurTex, [0])
      .useProgram(compositeProgram)
      .uniform1iv(uCompTex, [0])
      .uniform1fv(uStrength, [1.0])
      .useProgram(acesProgram)
      .uniform1iv(uAcesTex, [0])
      .finish(),
  );

  const cmds = cmdBuf()
    // Lit scene into the RGBA16F scene target.
    .bindFramebuffer(GL.FRAMEBUFFER, sceneTarget.fbo)
    .viewport(0, 0, 800, 600)
    .disable(GL.DEPTH_TEST)
    .disable(GL.BLEND)
    .enable(GL.CULL_FACE)
    .cullFace(GL.BACK)
    .frontFace(GL.CW)
    .clearColor(0.02, 0.03, 0.06, 1)
    .clear(GL.COLOR_BUFFER_BIT)
    .useProgram(sceneProgram)
    .bindBuffer(GL.ARRAY_BUFFER, sphereVbo)
    .vertexAttribPointer(sPos, 3, GL.FLOAT, false, 24, 0)
    .vertexAttribPointer(sNormal, 3, GL.FLOAT, false, 24, 12)
    .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, sphereIbo)
    .drawElements(GL.TRIANGLES, sphere.indexCount, GL.UNSIGNED_SHORT, 0)
    // Highpass extract to RGBA16F at 400x300.
    .bindFramebuffer(GL.FRAMEBUFFER, highpassTarget.fbo)
    .viewport(0, 0, 400, 300)
    .disable(GL.CULL_FACE)
    .clearColor(0, 0, 0, 0)
    .clear(GL.COLOR_BUFFER_BIT)
    .useProgram(highpassProgram)
    .bindBuffer(GL.ARRAY_BUFFER, quadVbo)
    .vertexAttribPointer(qPos, 2, GL.FLOAT, false, 8, 0)
    .activeTexture(GL.TEXTURE0)
    .bindTexture(GL.TEXTURE_2D, sceneTarget.tex)
    .drawArrays(GL.TRIANGLES, 0, 6)
    // 15-tap separable Gaussian blur H + V at 400x300.
    .bindFramebuffer(GL.FRAMEBUFFER, pingA.fbo)
    .viewport(0, 0, 400, 300)
    .useProgram(blurProgram)
    .bindTexture(GL.TEXTURE_2D, highpassTarget.tex)
    .uniform2fv(uDir, [1 / 400, 0])
    .clear(GL.COLOR_BUFFER_BIT)
    .drawArrays(GL.TRIANGLES, 0, 6)
    .bindFramebuffer(GL.FRAMEBUFFER, pingB.fbo)
    .useProgram(blurProgram)
    .bindTexture(GL.TEXTURE_2D, pingA.tex)
    .uniform2fv(uDir, [0, 1 / 300])
    .clear(GL.COLOR_BUFFER_BIT)
    .drawArrays(GL.TRIANGLES, 0, 6)
    // Mip level 200x150 blur H + V.
    .bindFramebuffer(GL.FRAMEBUFFER, pingC.fbo)
    .viewport(0, 0, 200, 150)
    .useProgram(blurProgram)
    .bindTexture(GL.TEXTURE_2D, pingB.tex)
    .uniform2fv(uDir, [1 / 200, 0])
    .clear(GL.COLOR_BUFFER_BIT)
    .drawArrays(GL.TRIANGLES, 0, 6)
    .bindFramebuffer(GL.FRAMEBUFFER, pingD.fbo)
    .useProgram(blurProgram)
    .bindTexture(GL.TEXTURE_2D, pingC.tex)
    .uniform2fv(uDir, [0, 1 / 150])
    .clear(GL.COLOR_BUFFER_BIT)
    .drawArrays(GL.TRIANGLES, 0, 6)
    // Additive composite into the 800x600 RGBA16F target.
    .bindFramebuffer(GL.FRAMEBUFFER, compositeTarget.fbo)
    .viewport(0, 0, 800, 600)
    .enable(GL.BLEND)
    .blendFunc(GL.ONE, GL.ONE)
    .blendEquation(GL.FUNC_ADD)
    .clearColor(0, 0, 0, 0)
    .clear(GL.COLOR_BUFFER_BIT)
    .useProgram(compositeProgram)
    .uniform1fv(uStrength, [1.0])
    .bindTexture(GL.TEXTURE_2D, sceneTarget.tex)
    .drawArrays(GL.TRIANGLES, 0, 6)
    .uniform1fv(uStrength, [0.8])
    .bindTexture(GL.TEXTURE_2D, pingD.tex)
    .drawArrays(GL.TRIANGLES, 0, 6)
    // ACES tone-mapped copy to the RGBA8 default framebuffer.
    .bindFramebuffer(GL.FRAMEBUFFER, 0)
    .disable(GL.BLEND)
    .useProgram(acesProgram)
    .bindTexture(GL.TEXTURE_2D, compositeTarget.tex)
    .drawArrays(GL.TRIANGLES, 0, 6)
    .finish();

  return glState("unreal-bloom", doc, node, cmds, (d, n) => {
    const center = pixel(d, n, 400, 300);
    const bg = pixel(d, n, 5, 5);
    check(center.length === 4 && bg.length === 4, "unreal-bloom readPixels");
    check(center[3] === 255 && bg[3] === 255, "unreal-bloom alpha");
    check(!samePixel(center, bg), "unreal-bloom did not draw");
    check(sumRgb(center) > sumRgb(bg) + 80, `unreal-bloom center ${center.join(",")}`);
    check(sumRgb(center) > 60, `unreal-bloom dark ${center.join(",")}`);
  });
}

// -- webgl.skinning-pcf ----------------------------------------------------------------

const SKIN_PCF_DEPTH_VS = `#version 300 es
precision highp float;
precision highp int;
precision highp sampler2D;
layout(location = 0) in vec3 aPos;
layout(location = 1) in vec3 aNormal;
layout(location = 2) in vec4 aBoneIds;
layout(location = 3) in vec4 aWeights;
uniform sampler2D uBoneTexture;
uniform mat4 uLightViewProj;
uniform mat4 uModel;
out vec2 vUv;
mat4 getBoneMatrix(float index) {
  ivec2 size = textureSize(uBoneTexture, 0);
  int j = int(floor(index + 0.5)) * 4;
  int x = int(mod(float(j), float(size.x)));
  int y = j / size.x;
  vec4 v0 = texelFetch(uBoneTexture, ivec2(x, y), 0);
  vec4 v1 = texelFetch(uBoneTexture, ivec2(x + 1, y), 0);
  vec4 v2 = texelFetch(uBoneTexture, ivec2(x + 2, y), 0);
  vec4 v3 = texelFetch(uBoneTexture, ivec2(x + 3, y), 0);
  return mat4(v0, v1, v2, v3);
}
void main() {
  mat4 b0 = getBoneMatrix(aBoneIds.x);
  mat4 b1 = getBoneMatrix(aBoneIds.y);
  mat4 b2 = getBoneMatrix(aBoneIds.z);
  mat4 b3 = getBoneMatrix(aBoneIds.w);
  vec4 p = b0 * vec4(aPos, 1.0) * aWeights.x
         + b1 * vec4(aPos, 1.0) * aWeights.y
         + b2 * vec4(aPos, 1.0) * aWeights.z
         + b3 * vec4(aPos, 1.0) * aWeights.w;
  vUv = aPos.xy * 0.5 + 0.5;
  gl_Position = uLightViewProj * uModel * p;
}`;

const SKIN_PCF_DEPTH_FS = `#version 300 es
precision highp float;
in vec2 vUv;
uniform sampler2D uDiffuse;
out vec4 fragColor;
vec4 packDepth(float depth) {
  vec4 bitShift = vec4(1.0, 255.0, 65025.0, 16581375.0);
  vec4 bitMask = vec4(1.0 / 255.0, 1.0 / 255.0, 1.0 / 255.0, 0.0);
  vec4 rgba = fract(depth * bitShift);
  rgba -= rgba.yzww * bitMask;
  return rgba;
}
void main() {
  vec4 diffuseColor = texture2D(uDiffuse, vUv);
  fragColor = packDepth(gl_FragCoord.z);
}`;

const SKIN_PCF_GROUND_VS = `#version 300 es
precision highp float;
layout(location = 0) in vec3 aPos;
uniform mat4 uViewProj;
uniform mat4 uModel;
uniform mat4 uLightViewProj;
out vec3 vWorld;
out vec4 vShadowCoord;
void main() {
  vec4 world = uModel * vec4(aPos, 1.0);
  vWorld = world.xyz;
  vShadowCoord = uLightViewProj * world;
  gl_Position = uViewProj * world;
}`;

const SKIN_PCF_GROUND_FS = `#version 300 es
precision highp float;
in vec3 vWorld;
in vec4 vShadowCoord;
uniform sampler2D uShadowMap;
uniform vec3 uLightPos;
uniform vec3 uEye;
uniform vec3 uBaseColor;
out vec4 fragColor;
float interleavedGradientNoise(vec2 p) {
  vec3 magic = vec3(0.06711056, 0.00583715, 52.9829189);
  return fract(magic.z * fract(dot(p, magic.xy)));
}
float unpackDepth(vec4 v) {
  return dot(v, vec4(1.0, 1.0 / 255.0, 1.0 / 65025.0, 1.0 / 16581375.0));
}
float pcf5(vec3 proj, float bias, vec2 fragCoord) {
  vec2 texel = vec2(1.0 / 256.0);
  float angle = interleavedGradientNoise(fragCoord) * 6.2831853;
  float s = sin(angle);
  float c = cos(angle);
  vec2 r = vec2(c, s) * texel * 1.5;
  float sum = 0.0;
  sum += step(proj.z - bias, unpackDepth(texture(uShadowMap, proj.xy)));
  sum += step(proj.z - bias, unpackDepth(texture(uShadowMap, proj.xy + vec2(r.x, r.y))));
  sum += step(proj.z - bias, unpackDepth(texture(uShadowMap, proj.xy + vec2(-r.y, r.x))));
  sum += step(proj.z - bias, unpackDepth(texture(uShadowMap, proj.xy + vec2(-r.x, -r.y))));
  sum += step(proj.z - bias, unpackDepth(texture(uShadowMap, proj.xy + vec2(r.y, -r.x))));
  return sum * 0.2;
}
void main() {
  vec3 N = normalize(vec3(0.0, 1.0, 0.0));
  vec3 L = normalize(uLightPos - vWorld);
  vec3 V = normalize(uEye - vWorld);
  vec3 H = normalize(L + V);
  float diff = max(dot(N, L), 0.0);
  float sp = max(dot(N, H), 0.0);
  sp = sp * sp;
  sp = sp * sp;
  sp = sp * sp;
  vec3 proj = vShadowCoord.xyz / vShadowCoord.w;
  proj = proj * 0.5 + 0.5;
  float shadow = pcf5(proj, 0.003, gl_FragCoord.xy);
  vec3 col = uBaseColor * (0.15 + 0.85 * diff * shadow) + vec3(0.3, 0.32, 0.35) * sp * shadow;
  fragColor = vec4(col, 1.0);
}`;

const SKIN_PCF_CHAR_VS = `#version 300 es
precision highp float;
precision highp int;
precision highp sampler2D;
layout(location = 0) in vec3 aPos;
layout(location = 1) in vec3 aNormal;
layout(location = 2) in vec4 aBoneIds;
layout(location = 3) in vec4 aWeights;
uniform sampler2D uBoneTexture;
uniform mat4 uViewProj;
uniform mat4 uModel;
uniform mat4 uLightViewProj;
out vec3 vNormal;
out vec3 vWorld;
out vec4 vShadowCoord;
mat4 getBoneMatrix(float index) {
  ivec2 size = textureSize(uBoneTexture, 0);
  int j = int(floor(index + 0.5)) * 4;
  int x = int(mod(float(j), float(size.x)));
  int y = j / size.x;
  vec4 v0 = texelFetch(uBoneTexture, ivec2(x, y), 0);
  vec4 v1 = texelFetch(uBoneTexture, ivec2(x + 1, y), 0);
  vec4 v2 = texelFetch(uBoneTexture, ivec2(x + 2, y), 0);
  vec4 v3 = texelFetch(uBoneTexture, ivec2(x + 3, y), 0);
  return mat4(v0, v1, v2, v3);
}
void main() {
  mat4 b0 = getBoneMatrix(aBoneIds.x);
  mat4 b1 = getBoneMatrix(aBoneIds.y);
  mat4 b2 = getBoneMatrix(aBoneIds.z);
  mat4 b3 = getBoneMatrix(aBoneIds.w);
  vec4 p = b0 * vec4(aPos, 1.0) * aWeights.x
         + b1 * vec4(aPos, 1.0) * aWeights.y
         + b2 * vec4(aPos, 1.0) * aWeights.z
         + b3 * vec4(aPos, 1.0) * aWeights.w;
  vec4 n = b0 * vec4(aNormal, 0.0) * aWeights.x
         + b1 * vec4(aNormal, 0.0) * aWeights.y
         + b2 * vec4(aNormal, 0.0) * aWeights.z
         + b3 * vec4(aNormal, 0.0) * aWeights.w;
  vec4 world = uModel * p;
  vNormal = (uModel * vec4(n.xyz, 0.0)).xyz;
  vWorld = world.xyz;
  vShadowCoord = uLightViewProj * world;
  gl_Position = uViewProj * world;
}`;

const SKIN_PCF_CHAR_FS = `#version 300 es
precision highp float;
in vec3 vNormal;
in vec3 vWorld;
in vec4 vShadowCoord;
uniform sampler2D uShadowMap;
uniform bool uReceiveShadow;
uniform vec3 uLightPos;
uniform vec3 uEye;
uniform vec3 uBaseColor;
out vec4 fragColor;
float interleavedGradientNoise(vec2 p) {
  vec3 magic = vec3(0.06711056, 0.00583715, 52.9829189);
  return fract(magic.z * fract(dot(p, magic.xy)));
}
float unpackDepth(vec4 v) {
  return dot(v, vec4(1.0, 1.0 / 255.0, 1.0 / 65025.0, 1.0 / 16581375.0));
}
float pcf5(vec3 proj, float bias, vec2 fragCoord) {
  vec2 texel = vec2(1.0 / 256.0);
  float angle = interleavedGradientNoise(fragCoord) * 6.2831853;
  float s = sin(angle);
  float c = cos(angle);
  vec2 r = vec2(c, s) * texel * 1.5;
  float sum = 0.0;
  sum += step(proj.z - bias, unpackDepth(texture(uShadowMap, proj.xy)));
  sum += step(proj.z - bias, unpackDepth(texture(uShadowMap, proj.xy + vec2(r.x, r.y))));
  sum += step(proj.z - bias, unpackDepth(texture(uShadowMap, proj.xy + vec2(-r.y, r.x))));
  sum += step(proj.z - bias, unpackDepth(texture(uShadowMap, proj.xy + vec2(-r.x, -r.y))));
  sum += step(proj.z - bias, unpackDepth(texture(uShadowMap, proj.xy + vec2(r.y, -r.x))));
  return sum * 0.2;
}
void main() {
  vec3 N = normalize(vNormal);
  vec3 L = normalize(uLightPos - vWorld);
  vec3 V = normalize(uEye - vWorld);
  vec3 H = normalize(L + V);
  float diff = max(dot(N, L), 0.0);
  float sp = max(dot(N, H), 0.0);
  sp = sp * sp;
  sp = sp * sp;
  vec3 proj = vShadowCoord.xyz / vShadowCoord.w;
  proj = proj * 0.5 + 0.5;
  float shadow = uReceiveShadow ? pcf5(proj, 0.004, gl_FragCoord.xy) : 1.0;
  vec3 col = uBaseColor * (0.18 + 0.82 * diff) * (0.35 + 0.65 * shadow)
           + vec3(0.9, 0.85, 0.75) * sp * shadow;
  fragColor = vec4(col, 1.0);
}`;

function skinnedSphereGeometry(stacks, slices) {
  const base = sphereGeometry(stacks, slices);
  const src = new Float32Array(
    base.vertexBytes.buffer,
    base.vertexBytes.byteOffset,
    base.vertexBytes.byteLength / 4,
  );
  const count = src.length / 6;
  const verts = new Float32Array(count * 14);
  const centers = [0.125, 0.375, 0.625, 0.875];
  for (let i = 0; i < count; i++) {
    const px = src[i * 6];
    const py = src[i * 6 + 1];
    const pz = src[i * 6 + 2];
    const nx = src[i * 6 + 3];
    const ny = src[i * 6 + 4];
    const nz = src[i * 6 + 5];
    const t = py * 0.5 + 0.5;
    const raw = centers.map((c) => Math.max(0, 1 - Math.abs(t - c) * 4.0) + 0.01);
    const sum = raw[0] + raw[1] + raw[2] + raw[3];
    const o = i * 14;
    verts[o] = px;
    verts[o + 1] = py;
    verts[o + 2] = pz;
    verts[o + 3] = nx;
    verts[o + 4] = ny;
    verts[o + 5] = nz;
    verts[o + 6] = 0;
    verts[o + 7] = 1;
    verts[o + 8] = 2;
    verts[o + 9] = 3;
    verts[o + 10] = raw[0] / sum;
    verts[o + 11] = raw[1] / sum;
    verts[o + 12] = raw[2] / sum;
    verts[o + 13] = raw[3] / sum;
  }
  return {
    vertexBytes: floatBytes(verts),
    indexBytes: base.indexBytes,
    indexCount: base.indexCount,
    stride: 56,
  };
}

function skinningPcfState() {
  const { doc, node } = glDocument(800, 600, { webgl2: true });
  const depthProgram = glProgram(doc, node, SKIN_PCF_DEPTH_VS, SKIN_PCF_DEPTH_FS);
  const groundProgram = glProgram(doc, node, SKIN_PCF_GROUND_VS, SKIN_PCF_GROUND_FS);
  const charProgram = glProgram(doc, node, SKIN_PCF_CHAR_VS, SKIN_PCF_CHAR_FS);

  const floor = planeGridGeometry(8, 8);
  const character = skinnedSphereGeometry(16, 16);
  const floorVbo = glBuffer(doc, node);
  const floorIbo = glBuffer(doc, node);
  const charVbo = glBuffer(doc, node);
  const charIbo = glBuffer(doc, node);
  const boneTex = glCreateObj(doc, node, OBJ.TEXTURE, 0);
  const diffuseTex = glCreateObj(doc, node, OBJ.TEXTURE, 0);
  const shadowTex = glCreateObj(doc, node, OBJ.TEXTURE, 0);
  const shadowRb = glCreateObj(doc, node, OBJ.RENDERBUFFER, 0);
  const shadowFbo = glCreateObj(doc, node, OBJ.FRAMEBUFFER, 0);

  const boneMats = [
    new Float32Array([1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1]),
    multiplyMat4(translation(0.04, 0.02, 0.02), rotationY(0.25)),
    multiplyMat4(translation(-0.03, 0.04, -0.02), rotationX(0.2)),
    multiplyMat4(translation(0.02, -0.03, 0.03), rotationY(-0.2)),
  ];
  const boneData = new Float32Array(4 * 16 * 4);
  for (let bone = 0; bone < 4; bone++) {
    for (let x = 0; x < 4; x++) {
      const dst = (bone * 4 + x) * 4;
      const src = x * 4;
      boneData[dst] = boneMats[bone][src];
      boneData[dst + 1] = boneMats[bone][src + 1];
      boneData[dst + 2] = boneMats[bone][src + 2];
      boneData[dst + 3] = boneMats[bone][src + 3];
    }
  }
  const diffuseData = cubeFaceTexels(16, [210, 190, 170, 255]);

  const dPos = attribLocation(doc, node, depthProgram, "aPos");
  const dNormal = attribLocation(doc, node, depthProgram, "aNormal");
  const dBoneIds = attribLocation(doc, node, depthProgram, "aBoneIds");
  const dWeights = attribLocation(doc, node, depthProgram, "aWeights");
  const dBoneTex = uniformLocation(doc, node, depthProgram, "uBoneTexture");
  const dDiffuse = uniformLocation(doc, node, depthProgram, "uDiffuse");
  const dLight = uniformLocation(doc, node, depthProgram, "uLightViewProj");
  const dModel = uniformLocation(doc, node, depthProgram, "uModel");

  const gPos = attribLocation(doc, node, groundProgram, "aPos");
  const gView = uniformLocation(doc, node, groundProgram, "uViewProj");
  const gModel = uniformLocation(doc, node, groundProgram, "uModel");
  const gLight = uniformLocation(doc, node, groundProgram, "uLightViewProj");
  const gShadow = uniformLocation(doc, node, groundProgram, "uShadowMap");
  const gLightPos = uniformLocation(doc, node, groundProgram, "uLightPos");
  const gEye = uniformLocation(doc, node, groundProgram, "uEye");
  const gBase = uniformLocation(doc, node, groundProgram, "uBaseColor");

  const cPos = attribLocation(doc, node, charProgram, "aPos");
  const cNormal = attribLocation(doc, node, charProgram, "aNormal");
  const cBoneIds = attribLocation(doc, node, charProgram, "aBoneIds");
  const cWeights = attribLocation(doc, node, charProgram, "aWeights");
  const cBoneTex = uniformLocation(doc, node, charProgram, "uBoneTexture");
  const cView = uniformLocation(doc, node, charProgram, "uViewProj");
  const cModel = uniformLocation(doc, node, charProgram, "uModel");
  const cLight = uniformLocation(doc, node, charProgram, "uLightViewProj");
  const cShadow = uniformLocation(doc, node, charProgram, "uShadowMap");
  const cReceive = uniformLocation(doc, node, charProgram, "uReceiveShadow");
  const cLightPos = uniformLocation(doc, node, charProgram, "uLightPos");
  const cEye = uniformLocation(doc, node, charProgram, "uEye");
  const cBase = uniformLocation(doc, node, charProgram, "uBaseColor");

  const viewProj = multiplyMat4(
    perspective(Math.PI / 4, 800 / 600, 0.1, 100),
    multiplyMat4(rotationX(Math.atan(0.4)), translation(0, -1.2, -3)),
  );
  const lightViewProj = multiplyMat4(
    perspective(Math.PI / 3, 1, 0.5, 20),
    multiplyMat4(rotationX(Math.PI / 2), translation(0, -4, 0)),
  );
  const floorModel = multiplyMat4(
    translation(0, -0.8, 0),
    multiplyMat4(rotationX(-Math.PI / 2), scaling(2.0, 2.0, 1)),
  );
  const charModel = multiplyMat4(translation(0, 0.1, 0), scaling(0.6, 0.6, 0.6));
  const eye = [0, 0, 3];
  const lightPos = [1.5, 2.5, 2.5];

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
      .colorMask(true, true, true, true)
      .depthMask(false)
      .clearColor(0.03, 0.04, 0.07, 1)
      .clearDepth(1)
      .activeTexture(GL.TEXTURE0)
      .bindTexture(GL.TEXTURE_2D, boneTex)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MIN_FILTER, GL.NEAREST)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MAG_FILTER, GL.NEAREST)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_S, GL.CLAMP_TO_EDGE)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_T, GL.CLAMP_TO_EDGE)
      .texImage2D(GL.TEXTURE_2D, 0, RGBA32F, 4, 16, floatBytes(boneData), {
        format: GL.RGBA,
        type: GL.FLOAT,
      })
      .activeTexture(GL.TEXTURE1)
      .bindTexture(GL.TEXTURE_2D, diffuseTex)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MIN_FILTER, GL.NEAREST)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MAG_FILTER, GL.NEAREST)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_S, GL.CLAMP_TO_EDGE)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_T, GL.CLAMP_TO_EDGE)
      .texImage2D(GL.TEXTURE_2D, 0, GL.RGBA8, 16, 16, diffuseData, {
        format: GL.RGBA,
        type: GL.UNSIGNED_BYTE,
      })
      .bindTexture(GL.TEXTURE_2D, shadowTex)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MIN_FILTER, GL.NEAREST)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MAG_FILTER, GL.NEAREST)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_S, GL.CLAMP_TO_EDGE)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_T, GL.CLAMP_TO_EDGE)
      .texImage2D(GL.TEXTURE_2D, 0, GL.RGBA8, 256, 256, null, {
        format: GL.RGBA,
        type: GL.UNSIGNED_BYTE,
      })
      .bindRenderbuffer(GL.RENDERBUFFER, shadowRb)
      .renderbufferStorage(GL.RENDERBUFFER, GL.DEPTH_COMPONENT24, 256, 256)
      .bindFramebuffer(GL.FRAMEBUFFER, shadowFbo)
      .framebufferTexture2D(GL.FRAMEBUFFER, GL.COLOR_ATTACHMENT0, GL.TEXTURE_2D, shadowTex, 0)
      .framebufferRenderbuffer(GL.FRAMEBUFFER, GL.DEPTH_ATTACHMENT, GL.RENDERBUFFER, shadowRb)
      .finish(),
  );
  check(
    doc.webglCheckFramebufferStatus(node, GL.FRAMEBUFFER) === GL.FRAMEBUFFER_COMPLETE,
    "skinning-pcf shadow framebuffer incomplete",
  );
  execChecked(
    doc,
    node,
    cmdBuf()
      .bindFramebuffer(GL.FRAMEBUFFER, 0)
      .bindBuffer(GL.ARRAY_BUFFER, floorVbo)
      .bufferData(GL.ARRAY_BUFFER, floor.vertexBytes)
      .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, floorIbo)
      .bufferData(GL.ELEMENT_ARRAY_BUFFER, floor.indexBytes)
      .bindBuffer(GL.ARRAY_BUFFER, charVbo)
      .bufferData(GL.ARRAY_BUFFER, character.vertexBytes)
      .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, charIbo)
      .bufferData(GL.ELEMENT_ARRAY_BUFFER, character.indexBytes)
      .bindBuffer(GL.ARRAY_BUFFER, charVbo)
      .enableVertexAttribArray(dPos)
      .vertexAttribPointer(dPos, 3, GL.FLOAT, false, 56, 0)
      .enableVertexAttribArray(dNormal)
      .vertexAttribPointer(dNormal, 3, GL.FLOAT, false, 56, 12)
      .enableVertexAttribArray(dBoneIds)
      .vertexAttribPointer(dBoneIds, 4, GL.FLOAT, false, 56, 24)
      .enableVertexAttribArray(dWeights)
      .vertexAttribPointer(dWeights, 4, GL.FLOAT, false, 56, 40)
      .enableVertexAttribArray(cPos)
      .enableVertexAttribArray(cNormal)
      .enableVertexAttribArray(cBoneIds)
      .enableVertexAttribArray(cWeights)
      .enableVertexAttribArray(gPos)
      .useProgram(depthProgram)
      .uniform1iv(dBoneTex, [0])
      .uniform1iv(dDiffuse, [1])
      .uniformMatrix4fv(dLight, false, lightViewProj)
      .uniformMatrix4fv(dModel, false, charModel)
      .useProgram(groundProgram)
      .uniformMatrix4fv(gView, false, viewProj)
      .uniformMatrix4fv(gModel, false, floorModel)
      .uniformMatrix4fv(gLight, false, lightViewProj)
      .uniform1iv(gShadow, [1])
      .uniform3fv(gLightPos, lightPos)
      .uniform3fv(gEye, eye)
      .uniform3fv(gBase, [0.55, 0.6, 0.7])
      .useProgram(charProgram)
      .uniform1iv(cBoneTex, [0])
      .uniform1iv(cShadow, [1])
      .uniform1iv(cReceive, [0])
      .uniformMatrix4fv(cView, false, viewProj)
      .uniformMatrix4fv(cModel, false, charModel)
      .uniformMatrix4fv(cLight, false, lightViewProj)
      .uniform3fv(cLightPos, lightPos)
      .uniform3fv(cEye, eye)
      .uniform3fv(cBase, [0.9, 0.5, 0.2])
      .finish(),
  );

  const cmds = cmdBuf()
    // Shadow depth pass: skinned character packs depth into a 256x256 RGBA8 map.
    .bindFramebuffer(GL.FRAMEBUFFER, shadowFbo)
    .viewport(0, 0, 256, 256)
    .colorMask(true, true, true, true)
    .depthMask(true)
    .enable(GL.DEPTH_TEST)
    .depthFunc(GL.LESS)
    .disable(GL.BLEND)
    .disable(GL.CULL_FACE)
    .clearColor(1, 1, 1, 1)
    .clearDepth(1)
    .clear(GL.COLOR_BUFFER_BIT | GL.DEPTH_BUFFER_BIT)
    .activeTexture(GL.TEXTURE0)
    .bindTexture(GL.TEXTURE_2D, boneTex)
    .activeTexture(GL.TEXTURE1)
    .bindTexture(GL.TEXTURE_2D, diffuseTex)
    .useProgram(depthProgram)
    .bindBuffer(GL.ARRAY_BUFFER, charVbo)
    .vertexAttribPointer(dPos, 3, GL.FLOAT, false, 56, 0)
    .vertexAttribPointer(dNormal, 3, GL.FLOAT, false, 56, 12)
    .vertexAttribPointer(dBoneIds, 4, GL.FLOAT, false, 56, 24)
    .vertexAttribPointer(dWeights, 4, GL.FLOAT, false, 56, 40)
    .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, charIbo)
    .drawElements(GL.TRIANGLES, character.indexCount, GL.UNSIGNED_SHORT, 0)
    // Main pass: ground with Phong + 5-tap PCF shadow, then character standard material.
    .bindFramebuffer(GL.FRAMEBUFFER, 0)
    .viewport(0, 0, 800, 600)
    .colorMask(true, true, true, true)
    .disable(GL.DEPTH_TEST)
    .depthMask(false)
    .clearColor(0.03, 0.04, 0.07, 1)
    .clear(GL.COLOR_BUFFER_BIT)
    .activeTexture(GL.TEXTURE0)
    .bindTexture(GL.TEXTURE_2D, boneTex)
    .activeTexture(GL.TEXTURE1)
    .bindTexture(GL.TEXTURE_2D, shadowTex)
    .useProgram(groundProgram)
    .bindBuffer(GL.ARRAY_BUFFER, floorVbo)
    .vertexAttribPointer(gPos, 3, GL.FLOAT, false, 20, 0)
    .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, floorIbo)
    .drawElements(GL.TRIANGLES, floor.indexCount, GL.UNSIGNED_SHORT, 0)
    .useProgram(charProgram)
    .enable(GL.CULL_FACE)
    .cullFace(GL.BACK)
    .frontFace(GL.CW)
    .bindBuffer(GL.ARRAY_BUFFER, charVbo)
    .vertexAttribPointer(cPos, 3, GL.FLOAT, false, 56, 0)
    .vertexAttribPointer(cNormal, 3, GL.FLOAT, false, 56, 12)
    .vertexAttribPointer(cBoneIds, 4, GL.FLOAT, false, 56, 24)
    .vertexAttribPointer(cWeights, 4, GL.FLOAT, false, 56, 40)
    .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, charIbo)
    .drawElements(GL.TRIANGLES, character.indexCount, GL.UNSIGNED_SHORT, 0)
    .disable(GL.CULL_FACE)
    .finish();

  return glState("skinning-pcf", doc, node, cmds, (d, n) => {
    const center = pixel(d, n, 400, 300);
    const bg = pixel(d, n, 5, 5);
    check(center.length === 4 && bg.length === 4, "skinning-pcf readPixels");
    check(center[3] === 255 && bg[3] === 255, "skinning-pcf alpha");
    check(!samePixel(center, bg), "skinning-pcf did not draw");
    check(sumRgb(center) > 40, `skinning-pcf center ${center.join(",")}`);
    const [sx, sy] = project(viewProj, 0, -0.8, 0, 800, 600);
    const [lx, ly] = project(viewProj, 1.4, -0.8, 0, 800, 600);
    const shadow = pixel(d, n, sx, sy);
    const lit = pixel(d, n, lx, ly);
    check(shadow.length === 4 && lit.length === 4, "skinning-pcf shadow readPixels");
    check(
      sumRgb(lit) > sumRgb(shadow) + 20,
      `skinning-pcf lit ${lit.join(",")} shadow ${shadow.join(",")}`,
    );
  });
}

// -- webgl.ocean-hdr --------------------------------------------------------------------

const OCEAN_QUAD_VS = `#version 300 es
precision highp float;
layout(location = 0) in vec2 aPos;
out vec2 vUv;
void main() {
  vUv = aPos * 0.5 + 0.5;
  gl_Position = vec4(aPos, 0.0, 1.0);
}`;

const OCEAN_SKY_VS = `#version 300 es
precision highp float;
layout(location = 0) in vec3 aPos;
uniform vec3 uSunDir;
out vec3 vColor;
void main() {
  vec2 ndc = vec2(aPos.x, -0.7 + (aPos.y * 0.5 + 0.5) * 1.7);
  gl_Position = vec4(ndc, 0.0, 1.0);
  vec3 dir = normalize(vec3(ndc.x * 0.9, ndc.y * 0.6 + 0.12, 1.0));
  float cosTheta = dot(dir, uSunDir);
  float rPhase = 0.75 * (1.0 + cosTheta * cosTheta);
  float g = 0.76;
  float d = 1.0 + g * g - 2.0 * g * cosTheta;
  float mPhase = (1.0 - g * g) / (4.0 * 3.14159265 * d * d);
  vec3 betaR = vec3(0.07, 0.16, 0.40);
  vec3 betaM = vec3(0.17);
  float h = clamp(dir.y, 0.0, 1.0);
  vec3 col = (betaR * rPhase + betaM * mPhase) * (1.0 - 0.35 * h);
  col += vec3(0.25, 0.35, 0.55) * (1.0 - h) * 0.35;
  float c = max(cosTheta, 0.0);
  c = c * c;
  c = c * c;
  c = c * c;
  c = c * c;
  c = c * c;
  c = c * c;
  col += vec3(1.0, 0.82, 0.55) * c;
  vColor = col * 2.0;
}`;

const OCEAN_SKY_FS = `#version 300 es
precision highp float;
in vec3 vColor;
out vec4 fragColor;
void main() {
  fragColor = vec4(vColor, 1.0);
}`;

const OCEAN_WATER_VS = `#version 300 es
precision highp float;
layout(location = 0) in vec3 aPos;
uniform mat4 uViewProj;
uniform vec3 uEye;
uniform float uTime;
out vec3 vNormal;
out vec3 vView;
float waveHeight(vec2 p) {
  float h = 0.22 * sin(p.x * 0.8 + uTime * 0.7);
  h += 0.14 * sin(p.y * 1.1 - uTime * 0.5 + p.x * 0.3);
  h += 0.08 * sin((p.x + p.y) * 1.9 + uTime * 1.1);
  h += 0.04 * cos(p.x * 2.7 - p.y * 2.1 + uTime * 0.9);
  return h;
}
void main() {
  vec2 xz = vec2(aPos.x * 12.0, aPos.y * 14.0 - 8.0);
  float h = waveHeight(xz);
  float e = 0.05;
  float hx = waveHeight(xz + vec2(e, 0.0));
  float hz = waveHeight(xz + vec2(0.0, e));
  vNormal = normalize(vec3(-(hx - h) / e, 1.0, -(hz - h) / e));
  vec3 world = vec3(xz.x, h, xz.y);
  vView = normalize(uEye - world);
  gl_Position = uViewProj * vec4(world, 1.0);
}`;

const OCEAN_WATER_FS = `#version 300 es
precision highp float;
in vec3 vNormal;
in vec3 vView;
uniform vec3 uSunDir;
out vec4 fragColor;
void main() {
  vec3 N = normalize(vNormal);
  vec3 V = vView;
  float ndv = max(dot(N, V), 0.0);
  float f = 1.0 - ndv;
  float fresnel = 0.02 + 0.98 * f * f * f * f * f;
  vec3 R = reflect(-V, N);
  float sunDot = max(dot(R, uSunDir), 0.0);
  vec3 skyRefl = mix(
    vec3(0.06, 0.14, 0.30),
    vec3(0.52, 0.70, 0.95),
    clamp(R.y * 0.5 + 0.5, 0.0, 1.0)
  );
  skyRefl += vec3(1.0, 0.85, 0.65) * sunDot * sunDot * sunDot * sunDot;
  vec3 col = mix(vec3(0.01, 0.05, 0.09), skyRefl * 1.4, fresnel);
  vec3 H = normalize(uSunDir + V);
  float sp = max(dot(N, H), 0.0);
  sp = sp * sp;
  sp = sp * sp;
  sp = sp * sp;
  sp = sp * sp;
  col += vec3(1.0, 0.9, 0.75) * sp * 2.0;
  fragColor = vec4(col, 1.0);
}`;

const OCEAN_COPY_FS = `#version 300 es
precision highp float;
in vec2 vUv;
uniform sampler2D uHdr;
out vec4 fragColor;
vec3 aces(vec3 x) {
  return clamp((x * (2.51 * x + 0.03)) / (x * (2.43 * x + 0.59) + 0.14), 0.0, 1.0);
}
void main() {
  fragColor = vec4(aces(texture(uHdr, vUv).rgb), 1.0);
}`;

function oceanHdrState() {
  const { doc, node } = glDocument(800, 600, { webgl2: true });
  const skyProgram = glProgram(doc, node, OCEAN_SKY_VS, OCEAN_SKY_FS);
  const waterProgram = glProgram(doc, node, OCEAN_WATER_VS, OCEAN_WATER_FS);
  const copyProgram = glProgram(doc, node, OCEAN_QUAD_VS, OCEAN_COPY_FS);

  const sky = planeGridGeometry(6, 3);
  const water = planeGridGeometry(10, 8);
  const quadVbo = glBuffer(doc, node);
  const skyVbo = glBuffer(doc, node);
  const skyIbo = glBuffer(doc, node);
  const waterVbo = glBuffer(doc, node);
  const waterIbo = glBuffer(doc, node);
  const hdrTex = glCreateObj(doc, node, OBJ.TEXTURE, 0);
  const hdrFbo = glCreateObj(doc, node, OBJ.FRAMEBUFFER, 0);

  const sPos = attribLocation(doc, node, skyProgram, "aPos");
  const uSunDir = uniformLocation(doc, node, skyProgram, "uSunDir");
  const wPos = attribLocation(doc, node, waterProgram, "aPos");
  const wView = uniformLocation(doc, node, waterProgram, "uViewProj");
  const wTime = uniformLocation(doc, node, waterProgram, "uTime");
  const wEye = uniformLocation(doc, node, waterProgram, "uEye");
  const wSun = uniformLocation(doc, node, waterProgram, "uSunDir");
  const qPos = attribLocation(doc, node, copyProgram, "aPos");
  const uHdr = uniformLocation(doc, node, copyProgram, "uHdr");

  const sunLen = Math.hypot(0.45, 0.55, -0.7);
  const sunDir = [0.45 / sunLen, 0.55 / sunLen, -0.7 / sunLen];
  const viewProj = multiplyMat4(
    perspective(Math.PI / 3, 800 / 600, 0.1, 100),
    multiplyMat4(rotationX(-0.32), translation(0, -1.2, -4)),
  );

  execChecked(
    doc,
    node,
    cmdBuf()
      .viewport(0, 0, 800, 600)
      .disable(GL.DEPTH_TEST)
      .disable(GL.BLEND)
      .disable(GL.CULL_FACE)
      .depthMask(false)
      .activeTexture(GL.TEXTURE0)
      .bindTexture(GL.TEXTURE_2D, hdrTex)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MIN_FILTER, GL.LINEAR)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MAG_FILTER, GL.LINEAR)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_S, GL.CLAMP_TO_EDGE)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_T, GL.CLAMP_TO_EDGE)
      .texImage2D(GL.TEXTURE_2D, 0, GL.RGBA16F, 800, 600, null, {
        format: GL.RGBA,
        type: GL.HALF_FLOAT,
      })
      .bindFramebuffer(GL.FRAMEBUFFER, hdrFbo)
      .framebufferTexture2D(GL.FRAMEBUFFER, GL.COLOR_ATTACHMENT0, GL.TEXTURE_2D, hdrTex, 0)
      .finish(),
  );
  check(
    doc.webglCheckFramebufferStatus(node, GL.FRAMEBUFFER) === GL.FRAMEBUFFER_COMPLETE,
    "ocean-hdr framebuffer incomplete",
  );
  execChecked(
    doc,
    node,
    cmdBuf()
      .bindFramebuffer(GL.FRAMEBUFFER, 0)
      .bindBuffer(GL.ARRAY_BUFFER, quadVbo)
      .bufferData(GL.ARRAY_BUFFER, QUAD_BYTES)
      .bindBuffer(GL.ARRAY_BUFFER, skyVbo)
      .bufferData(GL.ARRAY_BUFFER, sky.vertexBytes)
      .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, skyIbo)
      .bufferData(GL.ELEMENT_ARRAY_BUFFER, sky.indexBytes)
      .bindBuffer(GL.ARRAY_BUFFER, waterVbo)
      .bufferData(GL.ARRAY_BUFFER, water.vertexBytes)
      .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, waterIbo)
      .bufferData(GL.ELEMENT_ARRAY_BUFFER, water.indexBytes)
      .bindBuffer(GL.ARRAY_BUFFER, waterVbo)
      .enableVertexAttribArray(sPos)
      .enableVertexAttribArray(wPos)
      .enableVertexAttribArray(qPos)
      .useProgram(skyProgram)
      .uniform3fv(uSunDir, sunDir)
      .useProgram(waterProgram)
      .uniformMatrix4fv(wView, false, viewProj)
      .uniform1fv(wTime, [1.3])
      .uniform3fv(wEye, [0, 1.2, 4])
      .uniform3fv(wSun, sunDir)
      .useProgram(copyProgram)
      .uniform1iv(uHdr, [0])
      .finish(),
  );

  const cmds = cmdBuf()
    .bindFramebuffer(GL.FRAMEBUFFER, hdrFbo)
    .viewport(0, 0, 800, 600)
    .disable(GL.DEPTH_TEST)
    .disable(GL.BLEND)
    .disable(GL.CULL_FACE)
    .clearColor(0.02, 0.05, 0.12, 1)
    .clear(GL.COLOR_BUFFER_BIT)
    // Procedural Rayleigh/Mie sky dome.
    .useProgram(skyProgram)
    .bindBuffer(GL.ARRAY_BUFFER, skyVbo)
    .vertexAttribPointer(sPos, 3, GL.FLOAT, false, 20, 0)
    .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, skyIbo)
    .drawElements(GL.TRIANGLES, sky.indexCount, GL.UNSIGNED_SHORT, 0)
    // Procedural multi-wave Fresnel water surface.
    .useProgram(waterProgram)
    .bindBuffer(GL.ARRAY_BUFFER, waterVbo)
    .vertexAttribPointer(wPos, 3, GL.FLOAT, false, 20, 0)
    .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, waterIbo)
    .drawElements(GL.TRIANGLES, water.indexCount, GL.UNSIGNED_SHORT, 0)
    // 1-tap RGBA16F -> RGBA8 tone-mapped fullscreen copy.
    .bindFramebuffer(GL.FRAMEBUFFER, 0)
    .viewport(0, 0, 800, 600)
    .useProgram(copyProgram)
    .bindBuffer(GL.ARRAY_BUFFER, quadVbo)
    .vertexAttribPointer(qPos, 2, GL.FLOAT, false, 8, 0)
    .activeTexture(GL.TEXTURE0)
    .bindTexture(GL.TEXTURE_2D, hdrTex)
    .drawArrays(GL.TRIANGLES, 0, 6)
    .finish();

  return glState("ocean-hdr", doc, node, cmds, (d, n) => {
    const sky = pixel(d, n, 400, 540);
    const water = pixel(d, n, 400, 60);
    const bg = pixel(d, n, 5, 5);
    check(sky.length === 4 && water.length === 4 && bg.length === 4, "ocean-hdr readPixels");
    check(sky[3] === 255 && water[3] === 255, "ocean-hdr alpha");
    check(!samePixel(sky, water), "ocean-hdr sky and water identical");
    check(sumRgb(sky) > 50, `ocean-hdr dark sky ${sky.join(",")}`);
    check(sumRgb(water) > 20, `ocean-hdr dark water ${water.join(",")}`);
    check(!samePixel(sky, bg) || !samePixel(water, bg), "ocean-hdr matches clear color");
  });
}

// -- webgl.points-waves -----------------------------------------------------------------

const POINTS_WAVES_VS = `#version 300 es
precision highp float;
layout(location = 0) in vec2 aGrid;
uniform mat4 uMvp;
uniform float uTime;
out vec3 vColor;
void main() {
  float x = aGrid.x;
  float y = aGrid.y;
  float wave = sin(x * 4.0 + uTime) * 0.12
             + cos(y * 3.0 - uTime * 0.7) * 0.10
             + sin((x + y) * 2.0) * 0.06;
  vec3 pos = vec3(x * 1.05, y * 0.8 + wave, wave * 0.8);
  gl_Position = uMvp * vec4(pos, 1.0);
  float sizeT = 0.5 + 0.5 * sin(x * 5.0 + y * 3.0 + uTime * 1.3);
  gl_PointSize = mix(3.0, 10.0, sizeT);
  vColor = mix(vec3(0.15, 0.45, 0.95), vec3(0.95, 0.55, 0.25), 0.5 + 0.5 * y);
}`;

const POINTS_WAVES_FS = `#version 300 es
precision highp float;
in vec3 vColor;
out vec4 fragColor;
void main() {
  vec2 p = gl_PointCoord - vec2(0.5);
  float r = length(p);
  if (r > 0.475) discard;
  float alpha = (1.0 - r * 2.0) * 0.85;
  fragColor = vec4(vColor * (0.6 + 0.4 * (1.0 - r * 2.0)), alpha);
}`;

function pointsWavesState() {
  const { doc, node } = glDocument(800, 600, { webgl2: true });
  const program = glProgram(doc, node, POINTS_WAVES_VS, POINTS_WAVES_FS);
  const vbo = glBuffer(doc, node);
  const aGrid = attribLocation(doc, node, program, "aGrid");
  const uMvp = uniformLocation(doc, node, program, "uMvp");
  const uTime = uniformLocation(doc, node, program, "uTime");
  const side = 50;
  const grid = new Float32Array(side * side * 2);
  for (let iy = 0; iy < side; iy++) {
    for (let ix = 0; ix < side; ix++) {
      const o = (iy * side + ix) * 2;
      grid[o] = (ix / (side - 1)) * 2 - 1;
      grid[o + 1] = (iy / (side - 1)) * 2 - 1;
    }
  }
  const mvp = multiplyMat4(
    perspective(Math.PI / 4, 800 / 600, 0.1, 100),
    translation(0, 0, -3),
  );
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
      .clearColor(0.02, 0.03, 0.08, 1)
      .useProgram(program)
      .bindBuffer(GL.ARRAY_BUFFER, vbo)
      .bufferData(GL.ARRAY_BUFFER, floatBytes(grid))
      .enableVertexAttribArray(aGrid)
      .vertexAttribPointer(aGrid, 2, GL.FLOAT, false, 8, 0)
      .uniformMatrix4fv(uMvp, false, mvp)
      .uniform1fv(uTime, [1.2])
      .finish(),
  );
  const cmds = cmdBuf()
    .disable(GL.DEPTH_TEST)
    .depthMask(false)
    .clear(GL.COLOR_BUFFER_BIT)
    .enable(GL.BLEND)
    .blendFunc(GL.SRC_ALPHA, GL.ONE_MINUS_SRC_ALPHA)
    .blendEquation(GL.FUNC_ADD)
    .useProgram(program)
    .bindBuffer(GL.ARRAY_BUFFER, vbo)
    .vertexAttribPointer(aGrid, 2, GL.FLOAT, false, 8, 0)
    .drawArrays(GL.POINTS, 0, side * side)
    .disable(GL.BLEND)
    .finish();

  return glState("points-waves", doc, node, cmds, (d, n) => {
    const bg = pixel(d, n, 5, 5);
    check(bg.length === 4 && bg[3] === 255, "points-waves background");
    let drawn = 0;
    let bright = 0;
    const samples = [
      [8, 8],
      [15, 12],
      [22, 18],
      [28, 25],
      [34, 31],
      [40, 37],
      [12, 44],
      [25, 40],
      [37, 8],
      [45, 44],
    ];
    for (const [ix, iy] of samples) {
      const x = (ix / (side - 1)) * 2 - 1;
      const y = (iy / (side - 1)) * 2 - 1;
      const wave =
        Math.sin(x * 4.0 + 1.2) * 0.12 +
        Math.cos(y * 3.0 - 1.2 * 0.7) * 0.1 +
        Math.sin((x + y) * 2.0) * 0.06;
      const [px, py] = project(mvp, x * 1.05, y * 0.8 + wave, wave * 0.8, 800, 600);
      const p = pixel(d, n, px, py);
      check(p.length === 4, "points-waves readPixels");
      if (!samePixel(p, bg)) drawn++;
      if (sumRgb(p) > sumRgb(bg) + 30) bright++;
    }
    check(drawn >= 4, `points-waves only ${drawn} non-background samples`);
    check(bright >= 3, `points-waves only ${bright} bright samples`);
  });
}

// -- webgl.instancing-pbr ---------------------------------------------------------------

const INSTANCING_PBR_VS = `#version 300 es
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
  vNormal = (instanceMatrix * vec4(aNormal, 0.0)).xyz;
  vColor = instanceColor;
  gl_Position = uViewProj * world;
}`;

const INSTANCING_PBR_FS = `#version 300 es
precision highp float;
in vec3 vNormal;
in vec3 vWorld;
in vec3 vColor;
uniform samplerCube uEnvCube;
uniform vec3 uEye;
uniform vec3 uLightDir;
out vec4 fragColor;
void main() {
  vec3 n = normalize(vNormal);
  vec3 dn = dFdx(vNormal) + dFdy(vNormal);
  vec3 screenN = normalize(cross(dFdx(vWorld), dFdy(vWorld)));
  n = normalize(n + 0.15 * dn + 0.1 * screenN);
  vec3 V = normalize(uEye - vWorld);
  vec3 L = normalize(uLightDir);
  vec3 H = normalize(L + V);
  vec3 R = reflect(-V, n);
  float ndl = max(dot(n, L), 0.0);
  float ndh = max(dot(n, H), 0.0);
  float spec = ndh * ndh;
  spec = spec * spec;
  spec = spec * spec;
  vec3 envLow = textureLod(uEnvCube, R, 1.0).rgb;
  vec3 envHigh = textureLod(uEnvCube, R, 4.0).rgb;
  vec3 env = mix(envLow, envHigh, 0.35);
  vec3 col = vColor * (0.18 + 0.82 * ndl)
           + env * (0.35 + 0.4 * spec)
           + vec3(1.0, 0.96, 0.9) * spec * 0.8;
  fragColor = vec4(col, 1.0);
}`;

function instancingPbrState() {
  const { doc, node } = glDocument(800, 600, { webgl2: true });
  const program = glProgram(doc, node, INSTANCING_PBR_VS, INSTANCING_PBR_FS);
  const sphere = sphereGeometry(2, 4);
  const vbo = glBuffer(doc, node);
  const ibo = glBuffer(doc, node);
  const instanceVbo = glBuffer(doc, node);
  const colorVbo = glBuffer(doc, node);
  const envTex = glCreateObj(doc, node, OBJ.TEXTURE, 0);

  const aPos = attribLocation(doc, node, program, "aPos");
  const aNormal = attribLocation(doc, node, program, "aNormal");
  const instanceMatrix = attribLocation(doc, node, program, "instanceMatrix");
  const instanceColor = attribLocation(doc, node, program, "instanceColor");
  const uViewProj = uniformLocation(doc, node, program, "uViewProj");
  const uEnvCube = uniformLocation(doc, node, program, "uEnvCube");
  const uEye = uniformLocation(doc, node, program, "uEye");
  const uLightDir = uniformLocation(doc, node, program, "uLightDir");

  const instances = 400;
  const matrices = new Float32Array(instances * 16);
  const colors = new Float32Array(instances * 3);
  const gridX = 20;
  const gridY = 20;
  const spacing = 0.14;
  for (let i = 0; i < instances; i++) {
    const ix = i % gridX;
    const iy = Math.floor(i / gridX);
    const x = (ix - (gridX - 1) * 0.5) * spacing;
    const y = (iy - (gridY - 1) * 0.5) * spacing;
    const z = -4.0 + 0.08 * Math.sin(ix * 0.7 + iy * 0.5);
    const scale = 0.04 + 0.004 * Math.sin(ix * 0.9 + iy * 1.1);
    const m = i * 16;
    matrices[m] = scale;
    matrices[m + 5] = scale;
    matrices[m + 10] = scale;
    matrices[m + 12] = x;
    matrices[m + 13] = y;
    matrices[m + 14] = z;
    matrices[m + 15] = 1;
    const c = i * 3;
    colors[c] = 0.25 + 0.75 * (ix / (gridX - 1));
    colors[c + 1] = 0.3 + 0.6 * (iy / (gridY - 1));
    colors[c + 2] = 0.35 + 0.55 * Math.sin((ix + iy) * 0.25) ** 2;
  }

  const faces = [
    GL.TEXTURE_CUBE_MAP_POSITIVE_X,
    GL.TEXTURE_CUBE_MAP_NEGATIVE_X,
    GL.TEXTURE_CUBE_MAP_POSITIVE_Y,
    GL.TEXTURE_CUBE_MAP_NEGATIVE_Y,
    GL.TEXTURE_CUBE_MAP_POSITIVE_Z,
    GL.TEXTURE_CUBE_MAP_NEGATIVE_Z,
  ];
  const faceColors = [
    [210, 90, 70, 255],
    [70, 190, 120, 255],
    [110, 160, 235, 255],
    [45, 50, 70, 255],
    [220, 190, 80, 255],
    [150, 100, 210, 255],
  ];
  const viewProj = multiplyMat4(
    perspective(Math.PI / 4, 800 / 600, 0.1, 100),
    translation(0, 0, 0),
  );
  const setup = cmdBuf()
    .viewport(0, 0, 800, 600)
    .disable(GL.DEPTH_TEST)
    .disable(GL.BLEND)
    .depthMask(false)
    .clearColor(0.02, 0.03, 0.06, 1)
    .activeTexture(GL.TEXTURE0)
    .bindTexture(GL.TEXTURE_CUBE_MAP, envTex)
    .texParameteri(GL.TEXTURE_CUBE_MAP, GL.TEXTURE_MIN_FILTER, GL.LINEAR_MIPMAP_LINEAR)
    .texParameteri(GL.TEXTURE_CUBE_MAP, GL.TEXTURE_MAG_FILTER, GL.LINEAR)
    .texParameteri(GL.TEXTURE_CUBE_MAP, GL.TEXTURE_WRAP_S, GL.CLAMP_TO_EDGE)
    .texParameteri(GL.TEXTURE_CUBE_MAP, GL.TEXTURE_WRAP_T, GL.CLAMP_TO_EDGE);
  for (let i = 0; i < faces.length; i++) {
    setup.texImage2D(faces[i], 0, GL.RGBA8, 32, 32, cubeFaceTexels(32, faceColors[i]), {
      format: GL.RGBA,
      type: GL.UNSIGNED_BYTE,
    });
  }
  setup
    .generateMipmap(GL.TEXTURE_CUBE_MAP)
    .useProgram(program)
    .bindBuffer(GL.ARRAY_BUFFER, vbo)
    .bufferData(GL.ARRAY_BUFFER, sphere.vertexBytes)
    .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, ibo)
    .bufferData(GL.ELEMENT_ARRAY_BUFFER, sphere.indexBytes)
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
    .uniformMatrix4fv(uViewProj, false, viewProj)
    .uniform1iv(uEnvCube, [0])
    .uniform3fv(uEye, [0, 0, 0])
    .uniform3fv(uLightDir, [0.4, 0.8, 0.6]);
  execChecked(doc, node, setup.finish());

  const matrixBytes = floatBytes(matrices);
  const cmds = cmdBuf()
    .disable(GL.DEPTH_TEST)
    .depthMask(false)
    .clear(GL.COLOR_BUFFER_BIT)
    .enable(GL.CULL_FACE)
    .cullFace(GL.BACK)
    .frontFace(GL.CW)
    .useProgram(program)
    .bindBuffer(GL.ARRAY_BUFFER, instanceVbo)
    .bufferSubData(GL.ARRAY_BUFFER, 0, matrixBytes)
    .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, ibo)
    .drawElementsInstanced(GL.TRIANGLES, sphere.indexCount, GL.UNSIGNED_SHORT, 0, instances)
    .disable(GL.CULL_FACE)
    .finish();

  return glState("instancing-pbr", doc, node, cmds, (d, n) => {
    const bg = pixel(d, n, 5, 5);
    const ix = 9;
    const iy = 9;
    const x = (ix - 9.5) * 0.14;
    const y = (iy - 9.5) * 0.14;
    const z = -4.0 + 0.08 * Math.sin(ix * 0.7 + iy * 0.5);
    const [px, py] = project(viewProj, x, y, z, 800, 600);
    const center = pixel(d, n, px, py);
    check(center.length === 4 && bg.length === 4, "instancing-pbr readPixels");
    check(center[3] === 255 && bg[3] === 255, "instancing-pbr alpha");
    check(!samePixel(center, bg), `instancing-pbr matches background ${center.join(",")}`);
    check(sumRgb(center) > 30, `instancing-pbr center ${center.join(",")}`);
  });
}

// -- webgl.maplibre-ubo ----------------------------------------------------------------

const MAPLIBRE_LAYER_VS = `#version 300 es
precision highp float;
layout(std140) uniform ProjectionUBO {
  mat4 u_projection_matrix;
  vec4 u_projection_params;
};
layout(std140) uniform FrameUBO {
  vec4 u_framebuffer_size;
  vec4 u_frame_tint;
};
layout(location = 0) in vec2 aPos;
uniform mat4 u_matrix;
void main() {
  gl_Position = u_matrix * vec4(aPos, 0.0, 1.0);
}`;

const MAPLIBRE_LAYER_FS = `#version 300 es
precision highp float;
layout(std140) uniform ProjectionUBO {
  mat4 u_projection_matrix;
  vec4 u_projection_params;
};
layout(std140) uniform FrameUBO {
  vec4 u_framebuffer_size;
  vec4 u_frame_tint;
};
uniform vec4 u_color;
uniform float u_opacity;
out vec4 fragColor;
void main() {
  fragColor = u_color * u_opacity;
}`;

const MAPLIBRE_SKY_VS = `#version 300 es
precision highp float;
layout(std140) uniform ProjectionUBO {
  mat4 u_projection_matrix;
  vec4 u_projection_params;
};
layout(std140) uniform FrameUBO {
  vec4 u_framebuffer_size;
  vec4 u_frame_tint;
};
layout(location = 0) in vec2 aPos;
out vec2 vUv;
void main() {
  vUv = vec2(aPos.x * 0.5 + 0.5, (aPos.y - 0.45) / 0.55);
  gl_Position = vec4(aPos, 0.0, 1.0);
}`;

const MAPLIBRE_SKY_FS = `#version 300 es
precision highp float;
layout(std140) uniform ProjectionUBO {
  mat4 u_projection_matrix;
  vec4 u_projection_params;
};
layout(std140) uniform FrameUBO {
  vec4 u_framebuffer_size;
  vec4 u_frame_tint;
};
in vec2 vUv;
uniform vec3 u_horizon;
uniform vec3 u_zenith;
uniform vec3 u_sun;
out vec4 fragColor;
void main() {
  float t = clamp(vUv.y, 0.0, 1.0);
  vec3 col = mix(u_horizon, u_zenith, t);
  vec2 p = vUv * 2.0 - 1.0;
  float sun = max(0.0, 1.0 - length(p - vec2(0.45, 0.7)) * 1.6);
  col += u_sun * sun * sun;
  fragColor = vec4(col, 1.0);
}`;

function maplibreUboState() {
  const { doc, node } = glDocument(800, 600, { webgl2: true });
  const layerProgram = glProgram(doc, node, MAPLIBRE_LAYER_VS, MAPLIBRE_LAYER_FS);
  const skyProgram = glProgram(doc, node, MAPLIBRE_SKY_VS, MAPLIBRE_SKY_FS);

  const projBlock = doc.webglGetUniformBlockIndex(node, layerProgram, "ProjectionUBO");
  const frameBlock = doc.webglGetUniformBlockIndex(node, layerProgram, "FrameUBO");
  check(projBlock !== 0xffffffff, "maplibre-ubo missing ProjectionUBO block");
  check(frameBlock !== 0xffffffff, "maplibre-ubo missing FrameUBO block");
  const skyProjBlock = doc.webglGetUniformBlockIndex(node, skyProgram, "ProjectionUBO");
  const skyFrameBlock = doc.webglGetUniformBlockIndex(node, skyProgram, "FrameUBO");
  check(skyProjBlock !== 0xffffffff, "maplibre-ubo sky missing ProjectionUBO block");
  check(skyFrameBlock !== 0xffffffff, "maplibre-ubo sky missing FrameUBO block");

  const quadVbo = glBuffer(doc, node);
  const layerVbo = glBuffer(doc, node);
  const projUbo = glBuffer(doc, node);
  const frameUbo = glBuffer(doc, node);

  const lPos = attribLocation(doc, node, layerProgram, "aPos");
  const lMatrix = uniformLocation(doc, node, layerProgram, "u_matrix");
  const lColor = uniformLocation(doc, node, layerProgram, "u_color");
  const lOpacity = uniformLocation(doc, node, layerProgram, "u_opacity");
  const sPos = attribLocation(doc, node, skyProgram, "aPos");
  const sHorizon = uniformLocation(doc, node, skyProgram, "u_horizon");
  const sZenith = uniformLocation(doc, node, skyProgram, "u_zenith");
  const sSun = uniformLocation(doc, node, skyProgram, "u_sun");

  const mapTop = 0.45;
  const skyQuad = floatBytes([-1, mapTop, 1, mapTop, -1, 1, 1, mapTop, 1, 1, -1, 1]);
  const cols = 5;
  const rows = 4;
  const tileW = 2 / cols;
  const tileH = (mapTop + 1) / rows;
  const layerVerts = [];
  const layerUniforms = [];
  const pushQuad = (ax, ay, bx, by, cx, cy, dx, dy) => {
    layerVerts.push(ax, ay, bx, by, cx, cy, ax, ay, cx, cy, dx, dy);
  };
  const fillColors = [
    [0.16, 0.3, 0.22],
    [0.2, 0.36, 0.26],
    [0.24, 0.4, 0.3],
    [0.18, 0.33, 0.25],
    [0.22, 0.38, 0.28],
  ];
  for (let row = 0; row < rows; row++) {
    for (let col = 0; col < cols; col++) {
      const x0 = -1 + col * tileW;
      const y0 = -1 + row * tileH;
      const x1 = x0 + tileW;
      const y1 = y0 + tileH;
      pushQuad(x0, y0, x1, y0, x1, y1, x0, y1);
      const base = fillColors[(col + row * 2) % fillColors.length];
      const shade = 0.88 + 0.12 * Math.sin(col * 1.7 + row * 2.3);
      layerUniforms.push({
        color: [base[0] * shade, base[1] * shade, base[2] * shade, 1],
        opacity: 1.0,
      });
    }
  }
  for (let road = 0; road < 20; road++) {
    const col = road % cols;
    const row = Math.floor(road / cols);
    const x0 = -1 + col * tileW;
    const y0 = -1 + row * tileH;
    const x1 = x0 + tileW;
    const y1 = y0 + tileH;
    const horizontal = road % 2 === 0;
    const t = 0.035;
    if (horizontal) {
      const yc = y0 + tileH * (0.3 + 0.4 * ((road * 7) % 5) / 4);
      pushQuad(x0, yc - t, x1, yc - t * 0.6, x1, yc + t * 0.6, x0, yc + t);
    } else {
      const xc = x0 + tileW * (0.3 + 0.4 * ((road * 3) % 5) / 4);
      pushQuad(xc - t, y0, xc + t * 0.6, y0, xc + t, y1, xc - t * 0.6, y1);
    }
    const gray = 0.72 + 0.08 * Math.sin(road * 1.3);
    layerUniforms.push({ color: [gray, gray * 0.96, gray * 0.86, 1], opacity: 0.85 });
  }
  check(layerUniforms.length === 40, `maplibre-ubo layer count ${layerUniforms.length}`);

  const projData = new Float32Array(20);
  projData.set([1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1], 0);
  projData[16] = 800;
  projData[17] = 600;
  projData[18] = 1;
  projData[19] = 0;
  const frameData = new Float32Array(8);
  frameData[0] = 800;
  frameData[1] = 600;
  frameData[2] = 1;
  frameData[3] = 0;
  frameData[4] = 0.9;
  frameData[5] = 0.95;
  frameData[6] = 1.0;
  frameData[7] = 1.0;
  const projBytes = floatBytes(projData);
  const frameBytes = floatBytes(frameData);

  execChecked(
    doc,
    node,
    cmdBuf()
      .viewport(0, 0, 800, 600)
      .disable(GL.DEPTH_TEST)
      .disable(GL.BLEND)
      .disable(GL.CULL_FACE)
      .depthMask(false)
      .bindBuffer(GL.ARRAY_BUFFER, quadVbo)
      .bufferData(GL.ARRAY_BUFFER, skyQuad)
      .bindBuffer(GL.ARRAY_BUFFER, layerVbo)
      .bufferData(GL.ARRAY_BUFFER, floatBytes(layerVerts))
      .bindBuffer(GL.UNIFORM_BUFFER, projUbo)
      .bufferData(GL.UNIFORM_BUFFER, projBytes)
      .bindBuffer(GL.UNIFORM_BUFFER, frameUbo)
      .bufferData(GL.UNIFORM_BUFFER, frameBytes)
      .bindBufferBase(GL.UNIFORM_BUFFER, 0, projUbo)
      .bindBufferBase(GL.UNIFORM_BUFFER, 1, frameUbo)
      .uniformBlockBinding(layerProgram, projBlock, 0)
      .uniformBlockBinding(layerProgram, frameBlock, 1)
      .uniformBlockBinding(skyProgram, skyProjBlock, 0)
      .uniformBlockBinding(skyProgram, skyFrameBlock, 1)
      .enableVertexAttribArray(lPos)
      .enableVertexAttribArray(sPos)
      .useProgram(layerProgram)
      .uniformMatrix4fv(
        lMatrix,
        false,
        new Float32Array([1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1]),
      )
      .useProgram(skyProgram)
      .uniform3fv(sHorizon, [0.62, 0.7, 0.8])
      .uniform3fv(sZenith, [0.16, 0.32, 0.62])
      .uniform3fv(sSun, [1.0, 0.8, 0.5])
      .finish(),
  );

  const cmds = cmdBuf()
    .bindFramebuffer(GL.FRAMEBUFFER, 0)
    .viewport(0, 0, 800, 600)
    .disable(GL.DEPTH_TEST)
    .disable(GL.BLEND)
    .disable(GL.CULL_FACE)
    .depthMask(false)
    .bindBuffer(GL.UNIFORM_BUFFER, projUbo)
    .bufferSubData(GL.UNIFORM_BUFFER, 0, projBytes)
    .bindBuffer(GL.UNIFORM_BUFFER, frameUbo)
    .bufferSubData(GL.UNIFORM_BUFFER, 0, frameBytes)
    .clearColor(0.62, 0.7, 0.8, 1)
    .clear(GL.COLOR_BUFFER_BIT)
    .useProgram(skyProgram)
    .bindBuffer(GL.ARRAY_BUFFER, quadVbo)
    .vertexAttribPointer(sPos, 2, GL.FLOAT, false, 8, 0)
    .drawArrays(GL.TRIANGLES, 0, 6)
    .useProgram(layerProgram)
    .bindBuffer(GL.ARRAY_BUFFER, layerVbo)
    .vertexAttribPointer(lPos, 2, GL.FLOAT, false, 8, 0);
  for (let i = 0; i < layerUniforms.length; i++) {
    const { color, opacity } = layerUniforms[i];
    cmds
      .uniform4fv(lColor, color)
      .uniform1fv(lOpacity, [opacity])
      .drawArrays(GL.TRIANGLES, i * 6, 6);
  }
  const finished = cmds.finish();

  return glState("maplibre-ubo", doc, node, finished, (d, n) => {
    const sky = pixel(d, n, 400, 560);
    const map = pixel(d, n, 400, 200);
    const map2 = pixel(d, n, 120, 80);
    check(sky.length === 4 && map.length === 4 && map2.length === 4, "maplibre-ubo readPixels");
    check(sky[3] === 255 && map[3] === 255, "maplibre-ubo alpha");
    check(!samePixel(sky, map), "maplibre-ubo sky and map identical");
    check(sumRgb(sky) > 80, `maplibre-ubo dark sky ${sky.join(",")}`);
    check(sumRgb(map) > 20, `maplibre-ubo dark map ${map.join(",")}`);
    check(!samePixel(map, map2), "maplibre-ubo tiles flat");
  });
}

/** Creates the six real-site-derived WebGL proxy cases.
 * @returns {object[]} */
export function createRealWebglCases() {
  const entries = [
    { name: "webgl.unreal-bloom", setup: unrealBloomState },
    { name: "webgl.skinning-pcf", setup: skinningPcfState },
    { name: "webgl.ocean-hdr", setup: oceanHdrState },
    { name: "webgl.points-waves", setup: pointsWavesState },
    { name: "webgl.instancing-pbr", setup: instancingPbrState },
    { name: "webgl.maplibre-ubo", setup: maplibreUboState },
  ];
  return entries.map(({ name, setup, batch = 1, timing }) => ({
    name,
    fn: (state) => {
      state.rc = state.doc.webglExec(state.node, state.cmds);
      return state.rc;
    },
    setup,
    batch,
    timing,
  }));
}

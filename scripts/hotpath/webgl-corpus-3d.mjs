// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import {
  GL,
  OBJ,
  attribLocation,
  check,
  cmdBuf,
  cubeGeometry,
  execChecked,
  floatBytes,
  glBuffer,
  glCreateObj,
  glDocument,
  glProgram,
  multiplyMat4,
  normalMat3,
  normalMapTexels,
  perspective,
  planeGridGeometry,
  rotationX,
  rotationY,
  sphereGeometry,
  translation,
  uniformLocation,
} from "./webgl-helpers.mjs";

// WebGL 2 constants missing from the shared helper table.
const RGBA32F = 0x8814;
const RG16F = 0x822f;
const R8 = 0x8229;
const RED = 0x1903;
const RG = 0x8227;
const GREATER = 0x0204;
const TEXTURE3 = 0x84c3;
const TEXTURE4 = 0x84c4;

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

function lookAt(eye, target, up) {
  let zx = eye[0] - target[0];
  let zy = eye[1] - target[1];
  let zz = eye[2] - target[2];
  let len = Math.hypot(zx, zy, zz) || 1;
  zx /= len;
  zy /= len;
  zz /= len;
  let xx = up[1] * zz - up[2] * zy;
  let xy = up[2] * zx - up[0] * zz;
  let xz = up[0] * zy - up[1] * zx;
  len = Math.hypot(xx, xy, xz) || 1;
  xx /= len;
  xy /= len;
  xz /= len;
  const yx = zy * xz - zz * xy;
  const yy = zz * xx - zx * xz;
  const yz = zx * xy - zy * xx;
  return new Float32Array([
    xx, yx, zx, 0,
    xy, yy, zy, 0,
    xz, yz, zz, 0,
    -(xx * eye[0] + xy * eye[1] + xz * eye[2]),
    -(yx * eye[0] + yy * eye[1] + yz * eye[2]),
    -(zx * eye[0] + zy * eye[1] + zz * eye[2]),
    1,
  ]);
}

function transformPoint(m, p) {
  return [
    m[0] * p[0] + m[4] * p[1] + m[8] * p[2] + m[12],
    m[1] * p[0] + m[5] * p[1] + m[9] * p[2] + m[13],
    m[2] * p[0] + m[6] * p[1] + m[10] * p[2] + m[14],
  ];
}

function transformDir(m, p) {
  return [
    m[0] * p[0] + m[4] * p[1] + m[8] * p[2],
    m[1] * p[0] + m[5] * p[1] + m[9] * p[2],
    m[2] * p[0] + m[6] * p[1] + m[10] * p[2],
  ];
}

function normalize3(v) {
  const len = Math.hypot(v[0], v[1], v[2]) || 1;
  return [v[0] / len, v[1] / len, v[2] / len];
}

const QUAD_BYTES = floatBytes([-1, -1, 1, -1, -1, 1, 1, -1, 1, 1, -1, 1]);

function proceduralAlbedoTexels(size) {
  const texels = new Uint8Array(size * size * 4);
  for (let y = 0; y < size; y++) {
    for (let x = 0; x < size; x++) {
      const o = (y * size + x) * 4;
      const stripe = ((x >> 2) + (y >> 2)) & 1;
      const wave = 0.5 + 0.5 * Math.sin(x * 0.45) * Math.cos(y * 0.35);
      texels[o] = stripe ? 205 : 85 + 70 * wave;
      texels[o + 1] = stripe ? 95 + 60 * wave : 145;
      texels[o + 2] = stripe ? 65 : 120 + 85 * wave;
      texels[o + 3] = 255;
    }
  }
  return texels;
}

function metallicRoughnessTexels(size) {
  const texels = new Uint8Array(size * size * 4);
  for (let y = 0; y < size; y++) {
    for (let x = 0; x < size; x++) {
      const o = (y * size + x) * 4;
      const fx = x / (size - 1);
      const fy = y / (size - 1);
      texels[o] = Math.round(255 * (0.15 + 0.8 * fx));
      texels[o + 1] = Math.round(255 * (0.12 + 0.75 * (0.5 + 0.5 * Math.sin(fy * 7.0))));
      texels[o + 2] = Math.round(255 * (0.65 + 0.35 * fy));
      texels[o + 3] = 255;
    }
  }
  return texels;
}

function dfgLutData(size) {
  const data = new Float32Array(size * size * 2);
  for (let y = 0; y < size; y++) {
    for (let x = 0; x < size; x++) {
      const ndv = (x + 0.5) / size;
      const rough = (y + 0.5) / size;
      const o = (y * size + x) * 2;
      data[o] = (1.0 - 0.55 * rough) * ndv / (ndv * (1.0 - rough) + rough + 0.05);
      data[o + 1] = 0.08 * (1.0 - rough) * (0.5 + 0.5 * ndv);
    }
  }
  return data;
}

function equirectEnvTexels(width, height) {
  const texels = new Uint8Array(width * height * 4);
  const sun = normalize3([0.45, 0.55, -0.7]);
  for (let y = 0; y < height; y++) {
    const v = (y + 0.5) / height;
    const phi = v * Math.PI;
    for (let x = 0; x < width; x++) {
      const u = (x + 0.5) / width;
      const theta = u * Math.PI * 2;
      const dx = Math.sin(phi) * Math.cos(theta);
      const dy = Math.cos(phi);
      const dz = Math.sin(phi) * Math.sin(theta);
      let r;
      let g;
      let b;
      if (dy >= 0) {
        const t = dy;
        r = 55 + 95 * (1 - t);
        g = 105 + 90 * (1 - t);
        b = 185 + 55 * (1 - t);
      } else {
        const t = -dy;
        r = 125 * (1 - t) + 45 * t;
        g = 105 * (1 - t) + 38 * t;
        b = 85 * (1 - t) + 32 * t;
      }
      const sdot = Math.max(0, dx * sun[0] + dy * sun[1] + dz * sun[2]);
      const glow = Math.pow(sdot, 12) * 255;
      r += glow;
      g += glow * 0.9;
      b += glow * 0.7;
      const o = (y * width + x) * 4;
      texels[o] = Math.min(255, Math.round(r));
      texels[o + 1] = Math.min(255, Math.round(g));
      texels[o + 2] = Math.min(255, Math.round(b));
      texels[o + 3] = 255;
    }
  }
  return texels;
}

function heightmapData(size) {
  const data = new Uint8Array(size * size);
  for (let y = 0; y < size; y++) {
    for (let x = 0; x < size; x++) {
      const fx = (x / size) * Math.PI * 2;
      const fy = (y / size) * Math.PI * 2;
      let h = 0.5 + 0.22 * Math.sin(fx * 3.0) * Math.cos(fy * 2.0);
      h += 0.16 * Math.sin((fx + fy) * 2.0) + 0.08 * Math.cos(fx * 5.0 - fy * 3.0);
      data[y * size + x] = Math.max(0, Math.min(255, Math.round(h * 255)));
    }
  }
  return data;
}

function normalMapFromHeight(size) {
  const height = heightmapData(size);
  const texels = new Uint8Array(size * size * 4);
  const at = (x, y) => height[((y + size) % size) * size + ((x + size) % size)] / 255;
  for (let y = 0; y < size; y++) {
    for (let x = 0; x < size; x++) {
      const dx = (at(x + 1, y) - at(x - 1, y)) * 4.0;
      const dy = (at(x, y + 1) - at(x, y - 1)) * 4.0;
      let nx = -dx;
      let ny = -dy;
      let nz = 1.0;
      const len = Math.hypot(nx, ny, nz) || 1;
      nx /= len;
      ny /= len;
      nz /= len;
      const o = (y * size + x) * 4;
      texels[o] = Math.round((nx * 0.5 + 0.5) * 255);
      texels[o + 1] = Math.round((ny * 0.5 + 0.5) * 255);
      texels[o + 2] = Math.round((nz * 0.5 + 0.5) * 255);
      texels[o + 3] = 255;
    }
  }
  return texels;
}

function envCubeFaceTexels(face, size) {
  const palettes = [
    [210, 80, 60],
    [60, 180, 120],
    [90, 140, 225],
    [45, 55, 85],
    [220, 185, 80],
    [150, 95, 205],
  ];
  const base = palettes[face % palettes.length];
  const texels = new Uint8Array(size * size * 4);
  for (let y = 0; y < size; y++) {
    const fy = y / (size - 1);
    for (let x = 0; x < size; x++) {
      const fx = x / (size - 1);
      const band = 0.5 + 0.5 * Math.sin(fx * 9.0 + face * 1.3) * Math.cos(fy * 7.0);
      const spot = Math.max(0, 1 - Math.hypot(fx - 0.32 - 0.08 * face, fy - 0.65) * 2.4);
      const o = (y * size + x) * 4;
      texels[o] = Math.min(255, Math.round(base[0] * (0.45 + 0.55 * band) + spot * 180));
      texels[o + 1] = Math.min(255, Math.round(base[1] * (0.45 + 0.55 * band) + spot * 160));
      texels[o + 2] = Math.min(255, Math.round(base[2] * (0.45 + 0.55 * band) + spot * 120));
      texels[o + 3] = 255;
    }
  }
  return texels;
}

// -- webgl.gltf-cubeuv-pbr ---------------------------------------------------------------

const GLTF_PBR_VS = `#version 300 es
precision highp float;
layout(location = 0) in vec3 aPos;
layout(location = 1) in vec3 aNormal;
layout(location = 2) in vec2 aUv;
uniform mat4 uMvp;
uniform mat4 uModel;
uniform mat3 uNormalMat;
out vec3 vWorld;
out vec3 vNormal;
out vec2 vUv;
void main() {
  vec4 world = uModel * vec4(aPos, 1.0);
  vWorld = world.xyz;
  vNormal = uNormalMat * aNormal;
  vUv = aUv;
  gl_Position = uMvp * vec4(aPos, 1.0);
}`;

const GLTF_PBR_FS = `#version 300 es
precision highp float;
in vec3 vWorld;
in vec3 vNormal;
in vec2 vUv;
uniform sampler2D uAlbedo;
uniform sampler2D uNormal;
uniform sampler2D uMr;
uniform sampler2D uDfg;
uniform sampler2D uEnv;
uniform vec3 uEye;
uniform vec3 uLightPos;
uniform vec3 uLightColor;
out vec4 fragColor;
const float PI = 3.14159265;
vec2 dirToEquirect(vec3 d) {
  float u = atan(d.z, d.x) / (2.0 * PI) + 0.5;
  float v = acos(clamp(d.y, -1.0, 1.0)) / PI;
  return vec2(u, v);
}
vec3 distributionGGX(float ndh, float rough) {
  float a = rough * rough;
  float a2 = a * a;
  float d = ndh * ndh * (a2 - 1.0) + 1.0;
  return vec3(a2 / (PI * d * d));
}
float geometrySmith(float ndv, float ndl, float rough) {
  float r = rough + 1.0;
  float k = (r * r) / 8.0;
  float gv = ndv / (ndv * (1.0 - k) + k);
  float gl = ndl / (ndl * (1.0 - k) + k);
  return gv * gl;
}
vec3 fresnelSchlick(float cosTheta, vec3 f0) {
  float f = 1.0 - cosTheta;
  float f2 = f * f;
  return f0 + (1.0 - f0) * (f2 * f2 * f);
}
vec3 aces(vec3 x) {
  return clamp((x * (2.51 * x + 0.03)) / (x * (2.43 * x + 0.59) + 0.14), 0.0, 1.0);
}
void main() {
  vec3 albedo = texture(uAlbedo, vUv).rgb;
  vec4 mr = texture(uMr, vUv);
  float metallic = mr.r;
  float roughness = clamp(mr.g, 0.05, 1.0);
  vec3 N = normalize(vNormal);
  vec3 dp1 = dFdx(vWorld);
  vec3 dp2 = dFdy(vWorld);
  vec2 duv1 = dFdx(vUv);
  vec2 duv2 = dFdy(vUv);
  vec3 dp2perp = cross(dp2, N);
  vec3 dp1perp = cross(N, dp1);
  vec3 T = dp2perp * duv1.x + dp1perp * duv2.x;
  vec3 B = dp2perp * duv1.y + dp1perp * duv2.y;
  float invmax = inversesqrt(max(dot(T, T), dot(B, B)) + 1e-8);
  T *= invmax;
  B *= invmax;
  vec3 nmap = texture(uNormal, vUv).xyz * 2.0 - 1.0;
  N = normalize(T * nmap.x + B * nmap.y + N * nmap.z);
  vec3 V = normalize(uEye - vWorld);
  vec3 L = normalize(uLightPos - vWorld);
  vec3 H = normalize(V + L);
  float ndv = max(dot(N, V), 0.001);
  float ndl = max(dot(N, L), 0.0);
  float ndh = max(dot(N, H), 0.0);
  float vdh = max(dot(V, H), 0.0);
  vec3 f0 = mix(vec3(0.04), albedo, metallic);
  vec3 F = fresnelSchlick(vdh, f0);
  vec3 D = distributionGGX(ndh, roughness);
  float G = geometrySmith(ndv, ndl, roughness);
  vec3 specular = (D * G * F) / (4.0 * ndv * max(ndl, 0.001));
  vec3 kd = (vec3(1.0) - F) * (1.0 - metallic);
  vec3 direct = (kd * albedo / PI + specular) * uLightColor * ndl;
  vec3 R = reflect(-V, N);
  float envLod = roughness * 5.0;
  vec3 envSpec = textureLod(uEnv, dirToEquirect(R), envLod).rgb;
  vec3 envDiff = textureLod(uEnv, dirToEquirect(N), 4.0).rgb;
  vec2 dfg = texture(uDfg, vec2(ndv, roughness)).rg;
  vec3 iblSpec = envSpec * (f0 * dfg.x + vec3(dfg.y));
  vec3 iblDiff = envDiff * albedo * (1.0 - metallic) * 0.8;
  vec3 col = direct + iblSpec * 0.9 + iblDiff;
  col = aces(col * 1.1);
  col = pow(col, vec3(1.0 / 2.2));
  fragColor = vec4(col, 1.0);
}`;

function gltfCubeuvPbrState() {
  const { doc, node } = glDocument(640, 480, { webgl2: true });
  const program = glProgram(doc, node, GLTF_PBR_VS, GLTF_PBR_FS);
  const sphere = sphereGeometry(20, 24, { uv: true });
  const vbo = glBuffer(doc, node);
  const ibo = glBuffer(doc, node);
  const albedoTex = glCreateObj(doc, node, OBJ.TEXTURE, 0);
  const normalTex = glCreateObj(doc, node, OBJ.TEXTURE, 0);
  const mrTex = glCreateObj(doc, node, OBJ.TEXTURE, 0);
  const dfgTex = glCreateObj(doc, node, OBJ.TEXTURE, 0);
  const envTex = glCreateObj(doc, node, OBJ.TEXTURE, 0);

  const aPos = attribLocation(doc, node, program, "aPos");
  const aNormal = attribLocation(doc, node, program, "aNormal");
  const aUv = attribLocation(doc, node, program, "aUv");
  const uMvp = uniformLocation(doc, node, program, "uMvp");
  const uModel = uniformLocation(doc, node, program, "uModel");
  const uNormalMat = uniformLocation(doc, node, program, "uNormalMat");
  const uAlbedo = uniformLocation(doc, node, program, "uAlbedo");
  const uNormal = uniformLocation(doc, node, program, "uNormal");
  const uMr = uniformLocation(doc, node, program, "uMr");
  const uDfg = uniformLocation(doc, node, program, "uDfg");
  const uEnv = uniformLocation(doc, node, program, "uEnv");
  const uEye = uniformLocation(doc, node, program, "uEye");
  const uLightPos = uniformLocation(doc, node, program, "uLightPos");
  const uLightColor = uniformLocation(doc, node, program, "uLightColor");

  const model = multiplyMat4(rotationY(0.55), scaling(0.78, 0.78, 0.78));
  const view = translation(0, 0, -2.8);
  const proj = perspective(Math.PI / 4, 640 / 480, 0.1, 100);
  const mvp = multiplyMat4(proj, multiplyMat4(view, model));

  execChecked(
    doc,
    node,
    cmdBuf()
      .viewport(0, 0, 640, 480)
      .disable(GL.DEPTH_TEST)
      .disable(GL.BLEND)
      .disable(GL.CULL_FACE)
      .depthMask(false)
      .activeTexture(GL.TEXTURE0)
      .bindTexture(GL.TEXTURE_2D, albedoTex)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MIN_FILTER, GL.LINEAR)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MAG_FILTER, GL.LINEAR)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_S, GL.REPEAT)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_T, GL.REPEAT)
      .texImage2D(GL.TEXTURE_2D, 0, GL.SRGB8_ALPHA8, 32, 32, proceduralAlbedoTexels(32), {
        format: GL.RGBA,
        type: GL.UNSIGNED_BYTE,
      })
      .activeTexture(GL.TEXTURE1)
      .bindTexture(GL.TEXTURE_2D, normalTex)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MIN_FILTER, GL.LINEAR)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MAG_FILTER, GL.LINEAR)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_S, GL.REPEAT)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_T, GL.REPEAT)
      .texImage2D(GL.TEXTURE_2D, 0, GL.RGBA8, 32, 32, normalMapTexels(32), {
        format: GL.RGBA,
        type: GL.UNSIGNED_BYTE,
      })
      .activeTexture(GL.TEXTURE2)
      .bindTexture(GL.TEXTURE_2D, mrTex)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MIN_FILTER, GL.LINEAR)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MAG_FILTER, GL.LINEAR)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_S, GL.REPEAT)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_T, GL.REPEAT)
      .texImage2D(GL.TEXTURE_2D, 0, GL.RGBA8, 32, 32, metallicRoughnessTexels(32), {
        format: GL.RGBA,
        type: GL.UNSIGNED_BYTE,
      })
      .activeTexture(TEXTURE3)
      .bindTexture(GL.TEXTURE_2D, dfgTex)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MIN_FILTER, GL.LINEAR)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MAG_FILTER, GL.LINEAR)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_S, GL.CLAMP_TO_EDGE)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_T, GL.CLAMP_TO_EDGE)
      .texImage2D(GL.TEXTURE_2D, 0, RG16F, 32, 32, floatBytes(dfgLutData(32)), {
        format: RG,
        type: GL.FLOAT,
      })
      .activeTexture(TEXTURE4)
      .bindTexture(GL.TEXTURE_2D, envTex)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MIN_FILTER, GL.LINEAR_MIPMAP_LINEAR)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MAG_FILTER, GL.LINEAR)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_S, GL.REPEAT)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_T, GL.CLAMP_TO_EDGE)
      .texImage2D(GL.TEXTURE_2D, 0, GL.RGBA8, 64, 32, equirectEnvTexels(64, 32), {
        format: GL.RGBA,
        type: GL.UNSIGNED_BYTE,
      })
      .generateMipmap(GL.TEXTURE_2D)
      .bindBuffer(GL.ARRAY_BUFFER, vbo)
      .bufferData(GL.ARRAY_BUFFER, sphere.vertexBytes)
      .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, ibo)
      .bufferData(GL.ELEMENT_ARRAY_BUFFER, sphere.indexBytes)
      .bindBuffer(GL.ARRAY_BUFFER, vbo)
      .enableVertexAttribArray(aPos)
      .enableVertexAttribArray(aNormal)
      .enableVertexAttribArray(aUv)
      .useProgram(program)
      .uniformMatrix4fv(uMvp, false, mvp)
      .uniformMatrix4fv(uModel, false, model)
      .uniformMatrix3fv(uNormalMat, false, normalMat3(model))
      .uniform1iv(uAlbedo, [0])
      .uniform1iv(uNormal, [1])
      .uniform1iv(uMr, [2])
      .uniform1iv(uDfg, [3])
      .uniform1iv(uEnv, [4])
      .uniform3fv(uEye, [0, 0, 2.8])
      .uniform3fv(uLightPos, [2.0, 2.4, 1.8])
      .uniform3fv(uLightColor, [3.2, 3.0, 2.7])
      .finish(),
  );

  const cmds = cmdBuf()
    .bindFramebuffer(GL.FRAMEBUFFER, 0)
    .viewport(0, 0, 640, 480)
    .enable(GL.DEPTH_TEST)
    .depthFunc(GL.LESS)
    .depthMask(true)
    .disable(GL.BLEND)
    .disable(GL.CULL_FACE)
    .clearColor(0.025, 0.035, 0.06, 1)
    .clearDepth(1)
    .clear(GL.COLOR_BUFFER_BIT | GL.DEPTH_BUFFER_BIT)
    .activeTexture(GL.TEXTURE0)
    .bindTexture(GL.TEXTURE_2D, albedoTex)
    .activeTexture(GL.TEXTURE1)
    .bindTexture(GL.TEXTURE_2D, normalTex)
    .activeTexture(GL.TEXTURE2)
    .bindTexture(GL.TEXTURE_2D, mrTex)
    .activeTexture(TEXTURE3)
    .bindTexture(GL.TEXTURE_2D, dfgTex)
    .activeTexture(TEXTURE4)
    .bindTexture(GL.TEXTURE_2D, envTex)
    .useProgram(program)
    .bindBuffer(GL.ARRAY_BUFFER, vbo)
    .vertexAttribPointer(aPos, 3, GL.FLOAT, false, 32, 0)
    .vertexAttribPointer(aNormal, 3, GL.FLOAT, false, 32, 12)
    .vertexAttribPointer(aUv, 2, GL.FLOAT, false, 32, 24)
    .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, ibo)
    .drawElements(GL.TRIANGLES, sphere.indexCount, GL.UNSIGNED_SHORT, 0)
    .finish();

  return glState("gltf-cubeuv-pbr", doc, node, cmds, (d, n) => {
    const center = pixel(d, n, 320, 240);
    const bg = pixel(d, n, 5, 5);
    check(center.length === 4 && bg.length === 4, "gltf-cubeuv-pbr readPixels");
    check(center[3] === 255 && bg[3] === 255, "gltf-cubeuv-pbr alpha");
    check(!samePixel(center, bg), "gltf-cubeuv-pbr did not draw");
    check(sumRgb(center) > 60, `gltf-cubeuv-pbr dark center ${center.join(",")}`);
  });
}

// -- webgl.clearcoat-sheen-pbr ------------------------------------------------------------

const CLEARCOAT_VS = `#version 300 es
precision highp float;
layout(location = 0) in vec3 aPos;
layout(location = 1) in vec3 aNormal;
uniform mat4 uMvp;
uniform mat4 uModel;
uniform mat3 uNormalMat;
out vec3 vWorld;
out vec3 vNormal;
void main() {
  vec4 world = uModel * vec4(aPos, 1.0);
  vWorld = world.xyz;
  vNormal = uNormalMat * aNormal;
  gl_Position = uMvp * vec4(aPos, 1.0);
}`;

const CLEARCOAT_FS = `#version 300 es
precision highp float;
in vec3 vWorld;
in vec3 vNormal;
uniform vec3 uEye;
uniform vec3 uLightDir;
uniform vec3 uLightColor;
uniform vec3 uBaseColor;
uniform float uRoughness;
uniform float uClearcoat;
uniform float uClearcoatRoughness;
uniform float uIor;
uniform vec3 uSheenColor;
out vec4 fragColor;
const float PI = 3.14159265;
float ggxD(float ndh, float rough) {
  float a = rough * rough;
  float a2 = a * a;
  float d = ndh * ndh * (a2 - 1.0) + 1.0;
  return a2 / (PI * d * d);
}
float ggxV(float ndv, float ndl, float rough) {
  float a = rough * rough;
  float a2 = a * a;
  float gv = ndl * sqrt(ndv * ndv * (1.0 - a2) + a2);
  float gl = ndv * sqrt(ndl * ndl * (1.0 - a2) + a2);
  return 0.5 / max(gv + gl, 0.0001);
}
vec3 fresnel(float cosTheta, vec3 f0) {
  float f = 1.0 - cosTheta;
  float f2 = f * f;
  return f0 + (1.0 - f0) * (f2 * f2 * f);
}
vec3 shadeLight(vec3 N, vec3 V, vec3 L, vec3 albedo, vec3 f0, vec3 sheenColor,
                float rough, float coat, float coatRough) {
  vec3 H = normalize(V + L);
  float ndl = max(dot(N, L), 0.0);
  float ndv = max(dot(N, V), 0.001);
  float ndh = max(dot(N, H), 0.0);
  float vdh = max(dot(V, H), 0.0);
  vec3 F = fresnel(vdh, f0);
  float D = ggxD(ndh, rough);
  float Vg = ggxV(ndv, ndl, rough);
  vec3 baseSpec = F * (D * Vg);
  vec3 diffuse = albedo * (1.0 - F) / PI;
  float coatF = 0.04 + 0.96 * pow(1.0 - vdh, 5.0);
  coatF *= coat;
  float Dc = ggxD(ndh, coatRough);
  float Vc = ggxV(ndv, ndl, coatRough);
  vec3 coatSpec = vec3(coatF * Dc * Vc);
  float sheenD = pow(max(1.0 - ndh, 0.0), 3.0) * (1.0 - rough);
  vec3 sheen = sheenColor * (sheenD * 0.5 + pow(1.0 - ndv, 4.0) * 0.35);
  vec3 outCol = (diffuse * (1.0 - coatF) + baseSpec * (1.0 - coatF) + coatSpec) * ndl;
  outCol += sheen * ndl;
  return outCol;
}
vec3 aces(vec3 x) {
  return clamp((x * (2.51 * x + 0.03)) / (x * (2.43 * x + 0.59) + 0.14), 0.0, 1.0);
}
void main() {
  vec3 N = normalize(vNormal);
  vec3 V = normalize(uEye - vWorld);
  vec3 albedo = pow(uBaseColor, vec3(2.2));
  float f0s = (uIor - 1.0) / (uIor + 1.0);
  float f0 = f0s * f0s;
  vec3 f0v = vec3(f0);
  vec3 L1 = normalize(uLightDir);
  vec3 L2 = normalize(vec3(-uLightDir.x, uLightDir.y * 0.6, -uLightDir.z));
  vec3 col = shadeLight(N, V, L1, albedo, f0v, uSheenColor, uRoughness, uClearcoat, uClearcoatRoughness);
  col += shadeLight(N, V, L2, albedo, f0v, uSheenColor, uRoughness, uClearcoat, uClearcoatRoughness) * 0.55;
  col *= uLightColor;
  float ndv = max(dot(N, V), 0.0);
  float envF = f0 + (1.0 - f0) * pow(1.0 - ndv, 5.0);
  vec3 R = reflect(-V, N);
  vec3 env = mix(vec3(0.05, 0.07, 0.12), vec3(0.35, 0.48, 0.72), clamp(R.y * 0.5 + 0.5, 0.0, 1.0));
  col += env * envF * (0.35 + 0.65 * uClearcoat);
  col += uSheenColor * pow(1.0 - ndv, 3.0) * 0.12;
  col = aces(col * 1.15);
  col = pow(col, vec3(1.0 / 2.2));
  fragColor = vec4(col, 1.0);
}`;

function clearcoatSheenPbrState() {
  const { doc, node } = glDocument(640, 480, { webgl2: true });
  const program = glProgram(doc, node, CLEARCOAT_VS, CLEARCOAT_FS);
  const sphere = sphereGeometry(24, 24);
  const vbo = glBuffer(doc, node);
  const ibo = glBuffer(doc, node);

  const aPos = attribLocation(doc, node, program, "aPos");
  const aNormal = attribLocation(doc, node, program, "aNormal");
  const uMvp = uniformLocation(doc, node, program, "uMvp");
  const uModel = uniformLocation(doc, node, program, "uModel");
  const uNormalMat = uniformLocation(doc, node, program, "uNormalMat");
  const uEye = uniformLocation(doc, node, program, "uEye");
  const uLightDir = uniformLocation(doc, node, program, "uLightDir");
  const uLightColor = uniformLocation(doc, node, program, "uLightColor");
  const uBaseColor = uniformLocation(doc, node, program, "uBaseColor");
  const uRoughness = uniformLocation(doc, node, program, "uRoughness");
  const uClearcoat = uniformLocation(doc, node, program, "uClearcoat");
  const uClearcoatRoughness = uniformLocation(doc, node, program, "uClearcoatRoughness");
  const uIor = uniformLocation(doc, node, program, "uIor");
  const uSheenColor = uniformLocation(doc, node, program, "uSheenColor");

  const model = multiplyMat4(rotationY(-0.4), scaling(0.95, 0.95, 0.95));
  const view = translation(0, 0, -2.7);
  const proj = perspective(Math.PI / 4, 640 / 480, 0.1, 100);
  const mvp = multiplyMat4(proj, multiplyMat4(view, model));

  execChecked(
    doc,
    node,
    cmdBuf()
      .viewport(0, 0, 640, 480)
      .disable(GL.DEPTH_TEST)
      .disable(GL.BLEND)
      .disable(GL.CULL_FACE)
      .depthMask(false)
      .bindBuffer(GL.ARRAY_BUFFER, vbo)
      .bufferData(GL.ARRAY_BUFFER, sphere.vertexBytes)
      .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, ibo)
      .bufferData(GL.ELEMENT_ARRAY_BUFFER, sphere.indexBytes)
      .bindBuffer(GL.ARRAY_BUFFER, vbo)
      .enableVertexAttribArray(aPos)
      .enableVertexAttribArray(aNormal)
      .useProgram(program)
      .uniformMatrix4fv(uMvp, false, mvp)
      .uniformMatrix4fv(uModel, false, model)
      .uniformMatrix3fv(uNormalMat, false, normalMat3(model))
      .uniform3fv(uEye, [0, 0, 2.7])
      .uniform3fv(uLightDir, normalize3([1.4, 2.0, 1.6]))
      .uniform3fv(uLightColor, [3.4, 3.25, 3.0])
      .uniform3fv(uBaseColor, [0.72, 0.16, 0.12])
      .uniform1fv(uRoughness, [0.42])
      .uniform1fv(uClearcoat, [1.0])
      .uniform1fv(uClearcoatRoughness, [0.12])
      .uniform1fv(uIor, [1.5])
      .uniform3fv(uSheenColor, [0.55, 0.35, 0.85])
      .finish(),
  );

  const cmds = cmdBuf()
    .bindFramebuffer(GL.FRAMEBUFFER, 0)
    .viewport(0, 0, 640, 480)
    .enable(GL.DEPTH_TEST)
    .depthFunc(GL.LESS)
    .depthMask(true)
    .disable(GL.BLEND)
    .disable(GL.CULL_FACE)
    .clearColor(0.02, 0.025, 0.045, 1)
    .clearDepth(1)
    .clear(GL.COLOR_BUFFER_BIT | GL.DEPTH_BUFFER_BIT)
    .useProgram(program)
    .bindBuffer(GL.ARRAY_BUFFER, vbo)
    .vertexAttribPointer(aPos, 3, GL.FLOAT, false, 24, 0)
    .vertexAttribPointer(aNormal, 3, GL.FLOAT, false, 24, 12)
    .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, ibo)
    .drawElements(GL.TRIANGLES, sphere.indexCount, GL.UNSIGNED_SHORT, 0)
    .finish();

  return glState("clearcoat-sheen-pbr", doc, node, cmds, (d, n) => {
    const center = pixel(d, n, 320, 240);
    const bg = pixel(d, n, 5, 5);
    check(center.length === 4 && bg.length === 4, "clearcoat-sheen-pbr readPixels");
    check(center[3] === 255 && bg[3] === 255, "clearcoat-sheen-pbr alpha");
    check(!samePixel(center, bg), "clearcoat-sheen-pbr did not draw");
    check(sumRgb(center) > 40, `clearcoat-sheen-pbr dark center ${center.join(",")}`);
  });
}

// -- webgl.ssao-depth-read ----------------------------------------------------------------

const SSAO_KERNEL = [
  [0.5381, 0.1856, 0.4319, 0.72],
  [-0.437, 0.2119, 0.382, 0.62],
  [0.1476, -0.6214, 0.4189, 0.55],
  [-0.3719, -0.3121, 0.5113, 0.48],
  [0.3142, 0.5147, 0.4268, 0.42],
  [-0.6132, 0.0904, 0.2965, 0.36],
  [0.2145, -0.3497, 0.3576, 0.3],
  [-0.1217, 0.6211, 0.2934, 0.25],
];

const SSAO_SCENE_VS = `#version 300 es
precision highp float;
layout(location = 0) in vec3 aPos;
layout(location = 1) in vec3 aNormal;
uniform mat4 uMvp;
uniform mat4 uModel;
uniform mat3 uNormalMat;
out vec3 vWorld;
out vec3 vNormal;
void main() {
  vec4 world = uModel * vec4(aPos, 1.0);
  vWorld = world.xyz;
  vNormal = uNormalMat * aNormal;
  gl_Position = uMvp * world;
}`;

const SSAO_SCENE_FS = `#version 300 es
precision highp float;
in vec3 vWorld;
in vec3 vNormal;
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
  float spec = pow(max(dot(N, H), 0.0), 32.0);
  vec3 col = uBaseColor * (0.2 + 0.8 * diff) + vec3(0.9, 0.85, 0.78) * spec * 0.5;
  fragColor = vec4(col, 1.0);
}`;

const SSAO_QUAD_VS = `#version 300 es
precision highp float;
layout(location = 0) in vec2 aPos;
out vec2 vUv;
void main() {
  vUv = aPos * 0.5 + 0.5;
  gl_Position = vec4(aPos, 0.0, 1.0);
}`;

function ssaoFragmentSource() {
  const taps = SSAO_KERNEL.map(([kx, ky, kz, sc], i) => `  {
    float rx${i} = (${kx} * cs - ${ky} * sn) * uRadius * ${sc};
    float ry${i} = (${kx} * sn + ${ky} * cs) * uRadius * ${sc};
    vec3 s${i} = p + vec3(rx${i}, ry${i}, ${kz} * uRadius * ${sc});
    float invz${i} = max(-s${i}.z, 0.05);
    vec2 uv${i} = (s${i}.xy * uProjScale / invz${i}) * 0.5 + 0.5;
    float sd${i} = texture(uDepth, uv${i}).r;
    float sz${i} = -uLin.x / (uLin.y - sd${i} * uLin.z);
    float rc${i} = clamp(uRadius / max(abs(p.z - sz${i}), 0.0001), 0.0, 1.0);
    occ += step(s${i}.z + uBias, sz${i}) * rc${i};
  }`).join("\n");
  return `#version 300 es
precision highp float;
in vec2 vUv;
uniform sampler2D uDepth;
uniform vec2 uProjScale;
uniform vec3 uLin;
uniform float uRadius;
uniform float uBias;
out vec4 fragColor;
void main() {
  float d = texture(uDepth, vUv).r;
  if (d >= 0.9999) {
    fragColor = vec4(1.0);
    return;
  }
  float dist = uLin.x / (uLin.y - d * uLin.z);
  vec2 ndc = vUv * 2.0 - 1.0;
  vec3 p = vec3(ndc.x * dist / uProjScale.x, ndc.y * dist / uProjScale.y, -dist);
  vec3 N = normalize(cross(dFdx(p), dFdy(p)));
  if (dot(N, -p) < 0.0) {
    N = -N;
  }
  float ang = fract(52.9829189 * fract(dot(gl_FragCoord.xy, vec2(0.06711056, 0.00583715)))) * 6.2831853;
  float cs = cos(ang);
  float sn = sin(ang);
  float occ = 0.0;
${taps}
  occ /= 8.0;
  float ao = clamp(1.0 - occ * 1.35, 0.0, 1.0);
  fragColor = vec4(vec3(ao), 1.0);
}`;
}

const SSAO_BLUR_FS = `#version 300 es
precision highp float;
in vec2 vUv;
uniform sampler2D uAO;
uniform sampler2D uDepth;
uniform vec2 uTexel;
out vec4 fragColor;
void main() {
  float dc = texture(uDepth, vUv).r;
  float sum = texture(uAO, vUv).r;
  float wsum = 1.0;
  float w0 = 0.5 / (1.0 + abs(texture(uDepth, vUv + vec2(uTexel.x, 0.0)).r - dc) * 900.0);
  sum += texture(uAO, vUv + vec2(uTexel.x, 0.0)).r * w0;
  wsum += w0;
  float w1 = 0.5 / (1.0 + abs(texture(uDepth, vUv - vec2(uTexel.x, 0.0)).r - dc) * 900.0);
  sum += texture(uAO, vUv - vec2(uTexel.x, 0.0)).r * w1;
  wsum += w1;
  float w2 = 0.5 / (1.0 + abs(texture(uDepth, vUv + vec2(0.0, uTexel.y)).r - dc) * 900.0);
  sum += texture(uAO, vUv + vec2(0.0, uTexel.y)).r * w2;
  wsum += w2;
  float w3 = 0.5 / (1.0 + abs(texture(uDepth, vUv - vec2(0.0, uTexel.y)).r - dc) * 900.0);
  sum += texture(uAO, vUv - vec2(0.0, uTexel.y)).r * w3;
  wsum += w3;
  fragColor = vec4(vec3(sum / wsum), 1.0);
}`;

const SSAO_COMPOSITE_FS = `#version 300 es
precision highp float;
in vec2 vUv;
uniform sampler2D uColor;
uniform sampler2D uAO;
out vec4 fragColor;
void main() {
  vec3 c = texture(uColor, vUv).rgb * texture(uAO, vUv).r;
  fragColor = vec4(c, 1.0);
}`;

function ssaoDepthReadState() {
  const { doc, node } = glDocument(640, 480, { webgl2: true });
  const sceneProgram = glProgram(doc, node, SSAO_SCENE_VS, SSAO_SCENE_FS);
  const ssaoProgram = glProgram(doc, node, SSAO_QUAD_VS, ssaoFragmentSource());
  const blurProgram = glProgram(doc, node, SSAO_QUAD_VS, SSAO_BLUR_FS);
  const compositeProgram = glProgram(doc, node, SSAO_QUAD_VS, SSAO_COMPOSITE_FS);

  const floor = planeGridGeometry(8, 8);
  const sphere = sphereGeometry(16, 16);
  const floorVbo = glBuffer(doc, node);
  const floorIbo = glBuffer(doc, node);
  const sphereVbo = glBuffer(doc, node);
  const sphereIbo = glBuffer(doc, node);
  const quadVbo = glBuffer(doc, node);
  const sceneColor = glCreateObj(doc, node, OBJ.TEXTURE, 0);
  const sceneDepth = glCreateObj(doc, node, OBJ.TEXTURE, 0);
  const ssaoColor = glCreateObj(doc, node, OBJ.TEXTURE, 0);
  const blurColor = glCreateObj(doc, node, OBJ.TEXTURE, 0);
  const sceneFbo = glCreateObj(doc, node, OBJ.FRAMEBUFFER, 0);
  const ssaoFbo = glCreateObj(doc, node, OBJ.FRAMEBUFFER, 0);
  const blurFbo = glCreateObj(doc, node, OBJ.FRAMEBUFFER, 0);

  const sPos = attribLocation(doc, node, sceneProgram, "aPos");
  const sNormal = attribLocation(doc, node, sceneProgram, "aNormal");
  const sMvp = uniformLocation(doc, node, sceneProgram, "uMvp");
  const sModel = uniformLocation(doc, node, sceneProgram, "uModel");
  const sNormalMat = uniformLocation(doc, node, sceneProgram, "uNormalMat");
  const sEye = uniformLocation(doc, node, sceneProgram, "uEye");
  const sLightPos = uniformLocation(doc, node, sceneProgram, "uLightPos");
  const sBase = uniformLocation(doc, node, sceneProgram, "uBaseColor");

  const qPos = attribLocation(doc, node, ssaoProgram, "aPos");
  const aDepth = uniformLocation(doc, node, ssaoProgram, "uDepth");
  const aProjScale = uniformLocation(doc, node, ssaoProgram, "uProjScale");
  const aLin = uniformLocation(doc, node, ssaoProgram, "uLin");
  const aRadius = uniformLocation(doc, node, ssaoProgram, "uRadius");
  const aBias = uniformLocation(doc, node, ssaoProgram, "uBias");

  const bAO = uniformLocation(doc, node, blurProgram, "uAO");
  const bDepth = uniformLocation(doc, node, blurProgram, "uDepth");
  const bTexel = uniformLocation(doc, node, blurProgram, "uTexel");

  const cColor = uniformLocation(doc, node, compositeProgram, "uColor");
  const cAO = uniformLocation(doc, node, compositeProgram, "uAO");

  const proj = perspective(Math.PI / 4, 640 / 480, 0.1, 50);
  const viewProj = multiplyMat4(
    proj,
    multiplyMat4(rotationX(Math.atan(0.4)), translation(0, -1.2, -3)),
  );
  const floorModel = multiplyMat4(
    translation(0, -0.8, 0),
    multiplyMat4(rotationX(-Math.PI / 2), scaling(2.5, 2.5, 1)),
  );
  const sphereModel = multiplyMat4(translation(0, 0.1, 0), scaling(0.65, 0.65, 0.65));
  const sphere2Model = multiplyMat4(translation(1.1, -0.15, 0.2), scaling(0.45, 0.45, 0.45));
  const eye = [0, 1.2, 3];
  const lightPos = [1.8, 2.6, 2.4];

  execChecked(
    doc,
    node,
    cmdBuf()
      .viewport(0, 0, 640, 480)
      .disable(GL.DEPTH_TEST)
      .disable(GL.BLEND)
      .disable(GL.CULL_FACE)
      .depthMask(false)
      .activeTexture(GL.TEXTURE0)
      .bindTexture(GL.TEXTURE_2D, sceneColor)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MIN_FILTER, GL.NEAREST)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MAG_FILTER, GL.NEAREST)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_S, GL.CLAMP_TO_EDGE)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_T, GL.CLAMP_TO_EDGE)
      .texImage2D(GL.TEXTURE_2D, 0, GL.RGBA8, 640, 480, null, {
        format: GL.RGBA,
        type: GL.UNSIGNED_BYTE,
      })
      .bindTexture(GL.TEXTURE_2D, sceneDepth)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MIN_FILTER, GL.NEAREST)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MAG_FILTER, GL.NEAREST)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_S, GL.CLAMP_TO_EDGE)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_T, GL.CLAMP_TO_EDGE)
      .texImage2D(GL.TEXTURE_2D, 0, GL.DEPTH_COMPONENT24, 640, 480, null, {
        format: GL.DEPTH_COMPONENT,
        type: GL.UNSIGNED_INT,
      })
      .bindTexture(GL.TEXTURE_2D, ssaoColor)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MIN_FILTER, GL.NEAREST)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MAG_FILTER, GL.NEAREST)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_S, GL.CLAMP_TO_EDGE)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_T, GL.CLAMP_TO_EDGE)
      .texImage2D(GL.TEXTURE_2D, 0, GL.RGBA8, 320, 240, null, {
        format: GL.RGBA,
        type: GL.UNSIGNED_BYTE,
      })
      .bindTexture(GL.TEXTURE_2D, blurColor)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MIN_FILTER, GL.LINEAR)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MAG_FILTER, GL.LINEAR)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_S, GL.CLAMP_TO_EDGE)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_T, GL.CLAMP_TO_EDGE)
      .texImage2D(GL.TEXTURE_2D, 0, GL.RGBA8, 320, 240, null, {
        format: GL.RGBA,
        type: GL.UNSIGNED_BYTE,
      })
      .bindFramebuffer(GL.FRAMEBUFFER, sceneFbo)
      .framebufferTexture2D(GL.FRAMEBUFFER, GL.COLOR_ATTACHMENT0, GL.TEXTURE_2D, sceneColor, 0)
      .framebufferTexture2D(GL.FRAMEBUFFER, GL.DEPTH_ATTACHMENT, GL.TEXTURE_2D, sceneDepth, 0)
      .bindFramebuffer(GL.FRAMEBUFFER, ssaoFbo)
      .framebufferTexture2D(GL.FRAMEBUFFER, GL.COLOR_ATTACHMENT0, GL.TEXTURE_2D, ssaoColor, 0)
      .bindFramebuffer(GL.FRAMEBUFFER, blurFbo)
      .framebufferTexture2D(GL.FRAMEBUFFER, GL.COLOR_ATTACHMENT0, GL.TEXTURE_2D, blurColor, 0)
      .finish(),
  );
  for (const [fbo, name] of [
    [sceneFbo, "ssao scene"],
    [ssaoFbo, "ssao ao"],
    [blurFbo, "ssao blur"],
  ]) {
    execChecked(doc, node, cmdBuf().bindFramebuffer(GL.FRAMEBUFFER, fbo).finish());
    check(
      doc.webglCheckFramebufferStatus(node, GL.FRAMEBUFFER) === GL.FRAMEBUFFER_COMPLETE,
      `${name} framebuffer incomplete`,
    );
  }
  execChecked(
    doc,
    node,
    cmdBuf()
      .bindFramebuffer(GL.FRAMEBUFFER, 0)
      .bindBuffer(GL.ARRAY_BUFFER, floorVbo)
      .bufferData(GL.ARRAY_BUFFER, floor.vertexBytes)
      .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, floorIbo)
      .bufferData(GL.ELEMENT_ARRAY_BUFFER, floor.indexBytes)
      .bindBuffer(GL.ARRAY_BUFFER, sphereVbo)
      .bufferData(GL.ARRAY_BUFFER, sphere.vertexBytes)
      .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, sphereIbo)
      .bufferData(GL.ELEMENT_ARRAY_BUFFER, sphere.indexBytes)
      .bindBuffer(GL.ARRAY_BUFFER, quadVbo)
      .bufferData(GL.ARRAY_BUFFER, QUAD_BYTES)
      .enableVertexAttribArray(sPos)
      .enableVertexAttribArray(sNormal)
      .enableVertexAttribArray(qPos)
      .useProgram(sceneProgram)
      .uniformMatrix4fv(sMvp, false, viewProj)
      .uniformMatrix4fv(sModel, false, floorModel)
      .uniformMatrix3fv(sNormalMat, false, normalMat3(floorModel))
      .uniform3fv(sEye, eye)
      .uniform3fv(sLightPos, lightPos)
      .useProgram(ssaoProgram)
      .uniform1iv(aDepth, [0])
      .uniform2fv(aProjScale, [proj[0], proj[5]])
      .uniform3fv(aLin, [0.1 * 50, 50, 49.9])
      .uniform1fv(aRadius, [0.55])
      .uniform1fv(aBias, [0.035])
      .useProgram(blurProgram)
      .uniform1iv(bAO, [0])
      .uniform1iv(bDepth, [1])
      .uniform2fv(bTexel, [1 / 320, 1 / 240])
      .useProgram(compositeProgram)
      .uniform1iv(cColor, [0])
      .uniform1iv(cAO, [1])
      .finish(),
  );

  const cmds = cmdBuf()
    // Scene into RGBA8 color + DEPTH_COMPONENT24 depth texture.
    .bindFramebuffer(GL.FRAMEBUFFER, sceneFbo)
    .viewport(0, 0, 640, 480)
    .colorMask(true, true, true, true)
    .depthMask(true)
    .enable(GL.DEPTH_TEST)
    .depthFunc(GL.LESS)
    .disable(GL.BLEND)
    .disable(GL.CULL_FACE)
    .clearColor(0.03, 0.04, 0.07, 1)
    .clearDepth(1)
    .clear(GL.COLOR_BUFFER_BIT | GL.DEPTH_BUFFER_BIT)
    .useProgram(sceneProgram)
    .bindBuffer(GL.ARRAY_BUFFER, floorVbo)
    .vertexAttribPointer(sPos, 3, GL.FLOAT, false, 20, 0)
    .vertexAttribPointer(sNormal, 3, GL.FLOAT, false, 20, 0)
    .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, floorIbo)
    .uniformMatrix4fv(sModel, false, floorModel)
    .uniformMatrix3fv(sNormalMat, false, normalMat3(floorModel))
    .uniform3fv(sBase, [0.55, 0.58, 0.66])
    .drawElements(GL.TRIANGLES, floor.indexCount, GL.UNSIGNED_SHORT, 0)
    .bindBuffer(GL.ARRAY_BUFFER, sphereVbo)
    .vertexAttribPointer(sPos, 3, GL.FLOAT, false, 24, 0)
    .vertexAttribPointer(sNormal, 3, GL.FLOAT, false, 24, 12)
    .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, sphereIbo)
    .uniformMatrix4fv(sModel, false, sphereModel)
    .uniformMatrix3fv(sNormalMat, false, normalMat3(sphereModel))
    .uniform3fv(sBase, [0.85, 0.45, 0.2])
    .drawElements(GL.TRIANGLES, sphere.indexCount, GL.UNSIGNED_SHORT, 0)
    .uniformMatrix4fv(sModel, false, sphere2Model)
    .uniformMatrix3fv(sNormalMat, false, normalMat3(sphere2Model))
    .uniform3fv(sBase, [0.25, 0.6, 0.85])
    .drawElements(GL.TRIANGLES, sphere.indexCount, GL.UNSIGNED_SHORT, 0)
    // 8-tap hemisphere SSAO reading raw depth through sampler2D at half resolution.
    .bindFramebuffer(GL.FRAMEBUFFER, ssaoFbo)
    .viewport(0, 0, 320, 240)
    .disable(GL.DEPTH_TEST)
    .depthMask(false)
    .activeTexture(GL.TEXTURE0)
    .bindTexture(GL.TEXTURE_2D, sceneDepth)
    .useProgram(ssaoProgram)
    .bindBuffer(GL.ARRAY_BUFFER, quadVbo)
    .vertexAttribPointer(qPos, 2, GL.FLOAT, false, 8, 0)
    .clearColor(1, 1, 1, 1)
    .clear(GL.COLOR_BUFFER_BIT)
    .drawArrays(GL.TRIANGLES, 0, 6)
    // Bilateral blur at half resolution.
    .bindFramebuffer(GL.FRAMEBUFFER, blurFbo)
    .viewport(0, 0, 320, 240)
    .activeTexture(GL.TEXTURE0)
    .bindTexture(GL.TEXTURE_2D, ssaoColor)
    .activeTexture(GL.TEXTURE1)
    .bindTexture(GL.TEXTURE_2D, sceneDepth)
    .useProgram(blurProgram)
    .clear(GL.COLOR_BUFFER_BIT)
    .drawArrays(GL.TRIANGLES, 0, 6)
    // Composite AO over scene into the default framebuffer.
    .bindFramebuffer(GL.FRAMEBUFFER, 0)
    .viewport(0, 0, 640, 480)
    .activeTexture(GL.TEXTURE0)
    .bindTexture(GL.TEXTURE_2D, sceneColor)
    .activeTexture(GL.TEXTURE1)
    .bindTexture(GL.TEXTURE_2D, blurColor)
    .useProgram(compositeProgram)
    .clear(GL.COLOR_BUFFER_BIT)
    .drawArrays(GL.TRIANGLES, 0, 6)
    .finish();

  return glState("ssao-depth-read", doc, node, cmds, (d, n) => {
    const center = pixel(d, n, 320, 240);
    const bg = pixel(d, n, 5, 5);
    check(center.length === 4 && bg.length === 4, "ssao-depth-read readPixels");
    check(center[3] === 255 && bg[3] === 255, "ssao-depth-read alpha");
    check(!samePixel(center, bg), "ssao-depth-read did not draw");
  });
}

// -- webgl.fxaa-tonemap -------------------------------------------------------------------

const FXAA_SCENE_VS = `#version 300 es
precision highp float;
layout(location = 0) in vec3 aPos;
layout(location = 1) in vec3 aNormal;
uniform mat4 uMvp;
uniform mat4 uModel;
uniform mat3 uNormalMat;
out vec3 vWorld;
out vec3 vNormal;
void main() {
  vec4 world = uModel * vec4(aPos, 1.0);
  vWorld = world.xyz;
  vNormal = uNormalMat * aNormal;
  gl_Position = uMvp * world;
}`;

const FXAA_SCENE_FS = `#version 300 es
precision highp float;
in vec3 vWorld;
in vec3 vNormal;
uniform vec3 uEye;
uniform vec3 uLightDir;
uniform vec3 uBaseColor;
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
  float spec = sp * sp * sp;
  vec3 col = uBaseColor * (0.2 + 0.85 * diff) + vec3(1.0, 0.96, 0.9) * spec * 0.9;
  fragColor = vec4(col, 1.0);
}`;

const FXAA_FS = `#version 300 es
precision highp float;
in vec2 vUv;
uniform sampler2D uScene;
uniform vec2 uTexel;
out vec4 fragColor;
float luma(vec3 c) {
  return dot(c, vec3(0.299, 0.587, 0.114));
}
vec3 aces(vec3 x) {
  return clamp((x * (2.51 * x + 0.03)) / (x * (2.43 * x + 0.59) + 0.14), 0.0, 1.0);
}
void main() {
  vec2 t = uTexel;
  vec3 rgbM = texture(uScene, vUv).rgb;
  vec3 rgbNW = texture(uScene, vUv + vec2(-t.x, -t.y)).rgb;
  vec3 rgbNE = texture(uScene, vUv + vec2(t.x, -t.y)).rgb;
  vec3 rgbSW = texture(uScene, vUv + vec2(-t.x, t.y)).rgb;
  vec3 rgbSE = texture(uScene, vUv + vec2(t.x, t.y)).rgb;
  float lM = luma(rgbM);
  float lNW = luma(rgbNW);
  float lNE = luma(rgbNE);
  float lSW = luma(rgbSW);
  float lSE = luma(rgbSE);
  float lMin = min(lM, min(min(lNW, lNE), min(lSW, lSE)));
  float lMax = max(lM, max(max(lNW, lNE), max(lSW, lSE)));
  float range = lMax - lMin;
  vec3 col = rgbM;
  if (range >= max(0.0312, lMax * 0.125)) {
    float edgeH = abs(lNW + lNE - 2.0 * lM) + abs(lNW - lNE) * 0.5;
    float edgeV = abs(lNW + lSW - 2.0 * lM) + abs(lNW - lSW) * 0.5;
    vec2 dir;
    if (edgeH > edgeV) {
      dir = vec2(0.0, 1.0);
    } else {
      dir = vec2(1.0, 0.0);
    }
    float l1 = luma(texture(uScene, vUv + dir * t * 1.5).rgb);
    float l2 = luma(texture(uScene, vUv - dir * t * 1.5).rgb);
    float toward = l1 - l2;
    float offset = clamp(toward / (abs(toward) + range + 0.0001), -1.0, 1.0) * 1.5;
    vec3 rgbA = texture(uScene, vUv + dir * t * offset).rgb;
    float edgeBlend = smoothstep(0.0, 0.25, range);
    col = mix(rgbM, rgbA, 0.75 * edgeBlend);
  }
  col = aces(col * 1.25);
  col = pow(col, vec3(1.0 / 2.2));
  fragColor = vec4(col, 1.0);
}`;

function fxaaTonemapState() {
  const { doc, node } = glDocument(800, 600, { webgl2: true });
  const sceneProgram = glProgram(doc, node, FXAA_SCENE_VS, FXAA_SCENE_FS);
  const fxaaProgram = glProgram(doc, node, SSAO_QUAD_VS, FXAA_FS);
  const sphere = sphereGeometry(16, 16);
  const sphereVbo = glBuffer(doc, node);
  const sphereIbo = glBuffer(doc, node);
  const quadVbo = glBuffer(doc, node);
  const sceneTex = glCreateObj(doc, node, OBJ.TEXTURE, 0);
  const sceneRb = glCreateObj(doc, node, OBJ.RENDERBUFFER, 0);
  const sceneFbo = glCreateObj(doc, node, OBJ.FRAMEBUFFER, 0);

  const sPos = attribLocation(doc, node, sceneProgram, "aPos");
  const sNormal = attribLocation(doc, node, sceneProgram, "aNormal");
  const sMvp = uniformLocation(doc, node, sceneProgram, "uMvp");
  const sModel = uniformLocation(doc, node, sceneProgram, "uModel");
  const sNormalMat = uniformLocation(doc, node, sceneProgram, "uNormalMat");
  const sEye = uniformLocation(doc, node, sceneProgram, "uEye");
  const sLightDir = uniformLocation(doc, node, sceneProgram, "uLightDir");
  const sBase = uniformLocation(doc, node, sceneProgram, "uBaseColor");

  const fPos = attribLocation(doc, node, fxaaProgram, "aPos");
  const fScene = uniformLocation(doc, node, fxaaProgram, "uScene");
  const fTexel = uniformLocation(doc, node, fxaaProgram, "uTexel");

  const proj = perspective(Math.PI / 4, 800 / 600, 0.1, 100);
  const viewProj = multiplyMat4(proj, translation(0, 0, -3.4));
  const models = [
    [sphere, sphereVbo, sphereIbo, multiplyMat4(translation(-1.0, 0.25, 0.2), scaling(0.82, 0.82, 0.82)), [0.92, 0.18, 0.14]],
    [sphere, sphereVbo, sphereIbo, multiplyMat4(translation(0.85, -0.2, 0.0), scaling(0.7, 0.7, 0.7)), [0.15, 0.78, 0.32]],
    [sphere, sphereVbo, sphereIbo, multiplyMat4(translation(0.05, 0.55, -0.7), scaling(0.55, 0.55, 0.55)), [0.2, 0.38, 0.95]],
  ];
  const eye = [0, 0, 3.4];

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
      .bindTexture(GL.TEXTURE_2D, sceneTex)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MIN_FILTER, GL.NEAREST)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MAG_FILTER, GL.NEAREST)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_S, GL.CLAMP_TO_EDGE)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_T, GL.CLAMP_TO_EDGE)
      .texImage2D(GL.TEXTURE_2D, 0, GL.RGBA8, 800, 600, null, {
        format: GL.RGBA,
        type: GL.UNSIGNED_BYTE,
      })
      .bindRenderbuffer(GL.RENDERBUFFER, sceneRb)
      .renderbufferStorage(GL.RENDERBUFFER, GL.DEPTH_COMPONENT24, 800, 600)
      .bindFramebuffer(GL.FRAMEBUFFER, sceneFbo)
      .framebufferTexture2D(GL.FRAMEBUFFER, GL.COLOR_ATTACHMENT0, GL.TEXTURE_2D, sceneTex, 0)
      .framebufferRenderbuffer(GL.FRAMEBUFFER, GL.DEPTH_ATTACHMENT, GL.RENDERBUFFER, sceneRb)
      .finish(),
  );
  check(
    doc.webglCheckFramebufferStatus(node, GL.FRAMEBUFFER) === GL.FRAMEBUFFER_COMPLETE,
    "fxaa scene framebuffer incomplete",
  );
  execChecked(
    doc,
    node,
    cmdBuf()
      .bindFramebuffer(GL.FRAMEBUFFER, 0)
      .bindBuffer(GL.ARRAY_BUFFER, sphereVbo)
      .bufferData(GL.ARRAY_BUFFER, sphere.vertexBytes)
      .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, sphereIbo)
      .bufferData(GL.ELEMENT_ARRAY_BUFFER, sphere.indexBytes)
      .bindBuffer(GL.ARRAY_BUFFER, quadVbo)
      .bufferData(GL.ARRAY_BUFFER, QUAD_BYTES)
      .enableVertexAttribArray(sPos)
      .enableVertexAttribArray(sNormal)
      .enableVertexAttribArray(fPos)
      .useProgram(sceneProgram)
      .uniformMatrix4fv(sMvp, false, viewProj)
      .uniform3fv(sEye, eye)
      .uniform3fv(sLightDir, normalize3([1.2, 2.2, 1.8]))
      .useProgram(fxaaProgram)
      .uniform1iv(fScene, [0])
      .uniform2fv(fTexel, [1 / 800, 1 / 600])
      .finish(),
  );

  const cmds = cmdBuf()
    .bindFramebuffer(GL.FRAMEBUFFER, sceneFbo)
    .viewport(0, 0, 800, 600)
    .colorMask(true, true, true, true)
    .depthMask(true)
    .enable(GL.DEPTH_TEST)
    .depthFunc(GL.LESS)
    .disable(GL.BLEND)
    .disable(GL.CULL_FACE)
    .clearColor(0.015, 0.02, 0.04, 1)
    .clearDepth(1)
    .clear(GL.COLOR_BUFFER_BIT | GL.DEPTH_BUFFER_BIT)
    .useProgram(sceneProgram);
  for (let i = 0; i < models.length; i++) {
    const [geom, vbo, ibo, model, color] = models[i];
    cmds
      .bindBuffer(GL.ARRAY_BUFFER, vbo)
      .vertexAttribPointer(sPos, 3, GL.FLOAT, false, geom.stride, 0)
      .vertexAttribPointer(sNormal, 3, GL.FLOAT, false, geom.stride, 12)
      .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, ibo)
      .uniformMatrix4fv(sModel, false, model)
      .uniformMatrix3fv(sNormalMat, false, normalMat3(model))
      .uniform3fv(sBase, color)
      .drawElements(GL.TRIANGLES, geom.indexCount, GL.UNSIGNED_SHORT, 0);
  }
  cmds
    .bindFramebuffer(GL.FRAMEBUFFER, 0)
    .viewport(0, 0, 800, 600)
    .disable(GL.DEPTH_TEST)
    .depthMask(false)
    .activeTexture(GL.TEXTURE0)
    .bindTexture(GL.TEXTURE_2D, sceneTex)
    .useProgram(fxaaProgram)
    .bindBuffer(GL.ARRAY_BUFFER, quadVbo)
    .vertexAttribPointer(fPos, 2, GL.FLOAT, false, 8, 0)
    .clearColor(0, 0, 0, 1)
    .clear(GL.COLOR_BUFFER_BIT)
    .drawArrays(GL.TRIANGLES, 0, 6);
  const finished = cmds.finish();

  return glState("fxaa-tonemap", doc, node, finished, (d, n) => {
    const spherePx = pixel(d, n, 200, 350);
    const corner = pixel(d, n, 5, 5);
    check(spherePx.length === 4 && corner.length === 4, "fxaa-tonemap readPixels");
    check(spherePx[3] === 255 && corner[3] === 255, "fxaa-tonemap alpha");
    check(!samePixel(spherePx, corner), "fxaa-tonemap did not draw");
  });
}

// -- webgl.ssr-raymarch -------------------------------------------------------------------

const SSR_SCENE_VS = `#version 300 es
precision highp float;
layout(location = 0) in vec3 aPos;
layout(location = 1) in vec3 aNormal;
uniform mat4 uMvp;
uniform mat4 uModel;
uniform mat3 uNormalMat;
out vec3 vWorld;
out vec3 vNormal;
void main() {
  vec4 world = uModel * vec4(aPos, 1.0);
  vWorld = world.xyz;
  vNormal = uNormalMat * aNormal;
  gl_Position = uMvp * world;
}`;

const SSR_SCENE_FS = `#version 300 es
precision highp float;
in vec3 vWorld;
in vec3 vNormal;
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
  float sp = max(dot(N, H), 0.0);
  sp = sp * sp;
  sp = sp * sp;
  sp = sp * sp;
  sp = sp * sp;
  vec3 col = uBaseColor * (0.25 + 1.05 * diff) + vec3(1.0, 0.95, 0.85) * sp * 0.8;
  fragColor = vec4(col, 1.0);
}`;

const SSR_FS = `#version 300 es
precision highp float;
in vec2 vUv;
uniform sampler2D uColor;
uniform sampler2D uDepth;
uniform vec2 uProjScale;
uniform vec2 uProjHalf;
uniform vec2 uDepthCoef;
uniform float uNear;
out vec4 fragColor;
vec3 aces(vec3 x) {
  return clamp((x * (2.51 * x + 0.03)) / (x * (2.43 * x + 0.59) + 0.14), 0.0, 1.0);
}
void main() {
  float d0 = textureLod(uDepth, vUv, 0.0).r;
  if (d0 >= 0.9999) {
    vec3 sky = mix(vec3(0.03, 0.05, 0.1), vec3(0.16, 0.24, 0.4), clamp(vUv.y, 0.0, 1.0));
    fragColor = vec4(sky, 1.0);
    return;
  }
  vec3 base = texture(uColor, vUv).rgb;
  float dist = uDepthCoef.y / (d0 - uDepthCoef.x);
  vec2 ndc = vUv * 2.0 - 1.0;
  vec3 p = vec3(ndc.x * dist / uProjScale.x, ndc.y * dist / uProjScale.y, -dist);
  vec3 N = normalize(cross(dFdx(p), dFdy(p)));
  if (dot(N, -p) < 0.0) {
    N = -N;
  }
  vec3 V = normalize(p);
  vec3 R = reflect(V, N);
  float jitter = fract(52.9829189 * fract(dot(gl_FragCoord.xy, vec2(0.06711056, 0.00583715))));
  float stepLen = 0.09 + 0.06 * jitter;
  vec3 rayPos = p + N * 0.03;
  vec2 hitUv = vec2(0.0);
  float hit = 0.0;
  for (int i = 0; i < 16; i++) {
    rayPos += R * stepLen;
    stepLen *= 1.13;
    if (rayPos.z > -uNear) {
      break;
    }
    float invW = 1.0 / (-rayPos.z);
    vec2 uv = rayPos.xy * uProjHalf * invW + 0.5;
    if (uv.x < 0.0 || uv.x > 1.0 || uv.y < 0.0 || uv.y > 1.0) {
      break;
    }
    float rayDepth = uDepthCoef.x + uDepthCoef.y * invW;
    float sceneD = textureLod(uDepth, uv, 0.0).r;
    if (rayDepth > sceneD + 0.0008 && rayDepth < sceneD + 0.01) {
      hit = 1.0;
      hitUv = uv;
      break;
    }
  }
  vec3 refl;
  if (hit > 0.5) {
    refl = texture(uColor, hitUv).rgb;
  } else {
    refl = mix(vec3(0.04, 0.07, 0.13), vec3(0.42, 0.56, 0.82), clamp(R.y * 0.5 + 0.5, 0.0, 1.0));
  }
  float ndv = max(dot(N, normalize(-p)), 0.0);
  float f = 1.0 - ndv;
  float f2 = f * f;
  float fresnel = 0.04 + 0.96 * (f2 * f2 * f);
  vec3 col = mix(base, refl, clamp(fresnel * 1.3 + 0.18, 0.0, 1.0));
  fragColor = vec4(aces(col), 1.0);
}`;

function ssrRaymarchState() {
  const { doc, node } = glDocument(640, 480, { webgl2: true });
  const sceneProgram = glProgram(doc, node, SSR_SCENE_VS, SSR_SCENE_FS);
  const ssrProgram = glProgram(doc, node, SSAO_QUAD_VS, SSR_FS);
  const floor = cubeGeometry();
  const sphere = sphereGeometry(12, 12);
  const floorVbo = glBuffer(doc, node);
  const floorIbo = glBuffer(doc, node);
  const sphereVbo = glBuffer(doc, node);
  const sphereIbo = glBuffer(doc, node);
  const quadVbo = glBuffer(doc, node);
  const sceneTex = glCreateObj(doc, node, OBJ.TEXTURE, 0);
  const depthTex = glCreateObj(doc, node, OBJ.TEXTURE, 0);
  const sceneFbo = glCreateObj(doc, node, OBJ.FRAMEBUFFER, 0);

  const sPos = attribLocation(doc, node, sceneProgram, "aPos");
  const sNormal = attribLocation(doc, node, sceneProgram, "aNormal");
  const sMvp = uniformLocation(doc, node, sceneProgram, "uMvp");
  const sModel = uniformLocation(doc, node, sceneProgram, "uModel");
  const sNormalMat = uniformLocation(doc, node, sceneProgram, "uNormalMat");
  const sEye = uniformLocation(doc, node, sceneProgram, "uEye");
  const sLightPos = uniformLocation(doc, node, sceneProgram, "uLightPos");
  const sBase = uniformLocation(doc, node, sceneProgram, "uBaseColor");

  const qPos = attribLocation(doc, node, ssrProgram, "aPos");
  const rColor = uniformLocation(doc, node, ssrProgram, "uColor");
  const rDepth = uniformLocation(doc, node, ssrProgram, "uDepth");
  const rProjScale = uniformLocation(doc, node, ssrProgram, "uProjScale");
  const rProjHalf = uniformLocation(doc, node, ssrProgram, "uProjHalf");
  const rDepthCoef = uniformLocation(doc, node, ssrProgram, "uDepthCoef");
  const rNear = uniformLocation(doc, node, ssrProgram, "uNear");

  const near = 0.5;
  const far = 30;
  const proj = perspective(Math.PI / 4, 640 / 480, near, far);
  const view = lookAt([0, 1.0, 3.2], [0, -0.25, -1.4], [0, 1, 0]);
  const viewProj = multiplyMat4(proj, view);
  const eye = [0, 1.0, 3.2];
  const lightPos = [2.2, 3.0, 0.8];
  const depthA = (far + near) / (near - far);
  const depthB = (2 * far * near) / (near - far);
  const depthCoef = [-0.5 * depthA + 0.5, 0.5 * depthB];
  const models = [
    [
      floor,
      floorVbo,
      floorIbo,
      multiplyMat4(translation(0, -0.85, -2.4), scaling(1.6, 0.05, 1.8)),
      [0.32, 0.35, 0.42],
    ],
    [
      sphere,
      sphereVbo,
      sphereIbo,
      multiplyMat4(translation(-0.35, -0.1, -2.2), scaling(0.26, 0.26, 0.26)),
      [1.35, 0.45, 0.18],
    ],
    [
      sphere,
      sphereVbo,
      sphereIbo,
      multiplyMat4(translation(0.32, -0.2, -2.55), scaling(0.22, 0.22, 0.22)),
      [0.2, 0.95, 1.25],
    ],
    [
      sphere,
      sphereVbo,
      sphereIbo,
      multiplyMat4(translation(0.04, 0.08, -2.85), scaling(0.2, 0.2, 0.2)),
      [0.4, 1.1, 0.35],
    ],
  ];

  execChecked(
    doc,
    node,
    cmdBuf()
      .viewport(0, 0, 640, 480)
      .disable(GL.DEPTH_TEST)
      .disable(GL.BLEND)
      .disable(GL.CULL_FACE)
      .depthMask(false)
      .activeTexture(GL.TEXTURE0)
      .bindTexture(GL.TEXTURE_2D, sceneTex)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MIN_FILTER, GL.NEAREST)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MAG_FILTER, GL.NEAREST)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_S, GL.CLAMP_TO_EDGE)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_T, GL.CLAMP_TO_EDGE)
      .texImage2D(GL.TEXTURE_2D, 0, GL.RGBA16F, 640, 480, null, {
        format: GL.RGBA,
        type: GL.HALF_FLOAT,
      })
      .activeTexture(GL.TEXTURE1)
      .bindTexture(GL.TEXTURE_2D, depthTex)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MIN_FILTER, GL.NEAREST)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MAG_FILTER, GL.NEAREST)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_S, GL.CLAMP_TO_EDGE)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_T, GL.CLAMP_TO_EDGE)
      .texImage2D(GL.TEXTURE_2D, 0, GL.DEPTH_COMPONENT24, 640, 480, null, {
        format: GL.DEPTH_COMPONENT,
        type: GL.UNSIGNED_INT,
      })
      .bindFramebuffer(GL.FRAMEBUFFER, sceneFbo)
      .framebufferTexture2D(GL.FRAMEBUFFER, GL.COLOR_ATTACHMENT0, GL.TEXTURE_2D, sceneTex, 0)
      .framebufferTexture2D(GL.FRAMEBUFFER, GL.DEPTH_ATTACHMENT, GL.TEXTURE_2D, depthTex, 0)
      .finish(),
  );
  check(
    doc.webglCheckFramebufferStatus(node, GL.FRAMEBUFFER) === GL.FRAMEBUFFER_COMPLETE,
    "ssr framebuffer incomplete",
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
      .bindBuffer(GL.ARRAY_BUFFER, sphereVbo)
      .bufferData(GL.ARRAY_BUFFER, sphere.vertexBytes)
      .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, sphereIbo)
      .bufferData(GL.ELEMENT_ARRAY_BUFFER, sphere.indexBytes)
      .bindBuffer(GL.ARRAY_BUFFER, quadVbo)
      .bufferData(GL.ARRAY_BUFFER, QUAD_BYTES)
      .enableVertexAttribArray(sPos)
      .enableVertexAttribArray(sNormal)
      .enableVertexAttribArray(qPos)
      .useProgram(sceneProgram)
      .uniformMatrix4fv(sMvp, false, viewProj)
      .uniform3fv(sEye, eye)
      .uniform3fv(sLightPos, lightPos)
      .useProgram(ssrProgram)
      .uniform1iv(rColor, [0])
      .uniform1iv(rDepth, [1])
      .uniform2fv(rProjScale, [proj[0], proj[5]])
      .uniform2fv(rProjHalf, [proj[0] * 0.5, proj[5] * 0.5])
      .uniform2fv(rDepthCoef, depthCoef)
      .uniform1fv(rNear, [near])
      .finish(),
  );

  const cmds = cmdBuf()
    .bindFramebuffer(GL.FRAMEBUFFER, sceneFbo)
    .viewport(0, 0, 640, 480)
    .colorMask(true, true, true, true)
    .depthMask(true)
    .enable(GL.DEPTH_TEST)
    .depthFunc(GL.LESS)
    .disable(GL.BLEND)
    .disable(GL.CULL_FACE)
    .clearColor(0.02, 0.04, 0.08, 1)
    .clearDepth(1)
    .clear(GL.COLOR_BUFFER_BIT | GL.DEPTH_BUFFER_BIT)
    .useProgram(sceneProgram);
  for (let i = 0; i < models.length; i++) {
    const [geom, vbo, ibo, model, color] = models[i];
    cmds
      .bindBuffer(GL.ARRAY_BUFFER, vbo)
      .vertexAttribPointer(sPos, 3, GL.FLOAT, false, geom.stride, 0)
      .vertexAttribPointer(sNormal, 3, GL.FLOAT, false, geom.stride, 12)
      .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, ibo)
      .uniformMatrix4fv(sModel, false, model)
      .uniformMatrix3fv(sNormalMat, false, normalMat3(model))
      .uniform3fv(sBase, color)
      .drawElements(GL.TRIANGLES, geom.indexCount, GL.UNSIGNED_SHORT, 0);
  }
  cmds
    .bindFramebuffer(GL.FRAMEBUFFER, 0)
    .viewport(0, 0, 640, 480)
    .disable(GL.DEPTH_TEST)
    .depthMask(false)
    .activeTexture(GL.TEXTURE0)
    .bindTexture(GL.TEXTURE_2D, sceneTex)
    .activeTexture(GL.TEXTURE1)
    .bindTexture(GL.TEXTURE_2D, depthTex)
    .useProgram(ssrProgram)
    .bindBuffer(GL.ARRAY_BUFFER, quadVbo)
    .vertexAttribPointer(qPos, 2, GL.FLOAT, false, 8, 0)
    .clearColor(0, 0, 0, 1)
    .clear(GL.COLOR_BUFFER_BIT)
    .drawArrays(GL.TRIANGLES, 0, 6);
  const finished = cmds.finish();

  return glState("ssr-raymarch", doc, node, finished, (d, n) => {
    const center = pixel(d, n, 320, 240);
    const corner = pixel(d, n, 5, 5);
    check(center.length === 4 && corner.length === 4, "ssr-raymarch readPixels");
    check(center[3] === 255 && corner[3] === 255, "ssr-raymarch alpha");
    check(!samePixel(center, corner), "ssr-raymarch did not draw");
  });
}

// -- webgl.csm-3cascade-shadow ------------------------------------------------------------

const CSM_DEPTH_VS = `#version 300 es
precision highp float;
layout(location = 0) in vec3 aPos;
uniform mat4 uLightVP;
uniform mat4 uModel;
void main() {
  gl_Position = uLightVP * uModel * vec4(aPos, 1.0);
}`;

const CSM_DEPTH_FS = `#version 300 es
precision highp float;
out vec4 fragColor;
void main() {
  fragColor = vec4(1.0);
}`;

const CSM_MAIN_VS = `#version 300 es
precision highp float;
layout(location = 0) in vec3 aPos;
layout(location = 1) in vec3 aNormal;
uniform mat4 uViewProj;
uniform mat4 uView;
uniform mat4 uModel;
uniform mat3 uNormalMat;
uniform mat4 uLightVP0;
uniform mat4 uLightVP1;
uniform mat4 uLightVP2;
out vec3 vWorld;
out vec3 vNormal;
out float vViewDepth;
out vec4 vShadow0;
out vec4 vShadow1;
out vec4 vShadow2;
void main() {
  vec4 world = uModel * vec4(aPos, 1.0);
  vWorld = world.xyz;
  vNormal = uNormalMat * aNormal;
  vViewDepth = -(uView * world).z;
  vShadow0 = uLightVP0 * world;
  vShadow1 = uLightVP1 * world;
  vShadow2 = uLightVP2 * world;
  gl_Position = uViewProj * world;
}`;

function buildPcf9(name, sampler) {
  return `float ${name}(vec3 proj, float bias, vec2 fragCoord) {
  vec2 texel = vec2(1.0 / 256.0);
  float ang = fract(52.9829189 * fract(dot(fragCoord, vec2(0.06711056, 0.00583715)))) * 6.2831853;
  float c = cos(ang);
  float s = sin(ang);
  vec2 rx = vec2(c, s) * texel * 1.35;
  vec2 ry = vec2(-s, c) * texel * 1.35;
  vec2 p = proj.xy;
  float z = clamp(proj.z - bias, 0.001, 0.999);
  float sum = texture(${sampler}, vec3(clamp(p, 0.001, 0.999), z));
  sum += texture(${sampler}, vec3(clamp(p + rx, 0.001, 0.999), z));
  sum += texture(${sampler}, vec3(clamp(p - rx, 0.001, 0.999), z));
  sum += texture(${sampler}, vec3(clamp(p + ry, 0.001, 0.999), z));
  sum += texture(${sampler}, vec3(clamp(p - ry, 0.001, 0.999), z));
  sum += texture(${sampler}, vec3(clamp(p + rx + ry, 0.001, 0.999), z));
  sum += texture(${sampler}, vec3(clamp(p - rx - ry, 0.001, 0.999), z));
  sum += texture(${sampler}, vec3(clamp(p + rx - ry, 0.001, 0.999), z));
  sum += texture(${sampler}, vec3(clamp(p - rx + ry, 0.001, 0.999), z));
  return sum / 9.0;
}`;
}

function csmMainFragmentSource() {
  return `#version 300 es
precision highp float;
precision highp sampler2DShadow;
in vec3 vWorld;
in vec3 vNormal;
in float vViewDepth;
in vec4 vShadow0;
in vec4 vShadow1;
in vec4 vShadow2;
uniform sampler2DShadow uShadow0;
uniform sampler2DShadow uShadow1;
uniform sampler2DShadow uShadow2;
uniform float uSplit1;
uniform float uSplit2;
uniform vec3 uLightPos;
uniform vec3 uEye;
uniform vec3 uBaseColor;
uniform vec3 uLightColor;
out vec4 fragColor;
${buildPcf9("pcf9_0", "uShadow0")}
${buildPcf9("pcf9_1", "uShadow1")}
${buildPcf9("pcf9_2", "uShadow2")}
float insideMask(vec3 p) {
  return step(0.0, p.x) * step(p.x, 1.0) * step(0.0, p.y) * step(p.y, 1.0)
       * step(0.0, p.z) * step(p.z, 1.0);
}
void main() {
  vec3 proj0 = vShadow0.xyz / vShadow0.w;
  proj0 = proj0 * 0.5 + 0.5;
  vec3 proj1 = vShadow1.xyz / vShadow1.w;
  proj1 = proj1 * 0.5 + 0.5;
  vec3 proj2 = vShadow2.xyz / vShadow2.w;
  proj2 = proj2 * 0.5 + 0.5;
  float shadow = 1.0;
  if (vViewDepth < uSplit1) {
    float m = insideMask(proj0);
    shadow = mix(1.0, pcf9_0(vec3(proj0.xy, clamp(proj0.z, 0.0, 1.0)), 0.0025, gl_FragCoord.xy), m);
  } else if (vViewDepth < uSplit2) {
    float m = insideMask(proj1);
    shadow = mix(1.0, pcf9_1(vec3(proj1.xy, clamp(proj1.z, 0.0, 1.0)), 0.0035, gl_FragCoord.xy), m);
  } else {
    float m = insideMask(proj2);
    shadow = mix(1.0, pcf9_2(vec3(proj2.xy, clamp(proj2.z, 0.0, 1.0)), 0.0045, gl_FragCoord.xy), m);
  }
  vec3 N = normalize(vNormal);
  vec3 L = normalize(uLightPos - vWorld);
  vec3 V = normalize(uEye - vWorld);
  vec3 H = normalize(L + V);
  float diff = max(dot(N, L), 0.0);
  float sp = max(dot(N, H), 0.0);
  sp = sp * sp;
  sp = sp * sp;
  sp = sp * sp;
  sp = sp * sp;
  vec3 col = uBaseColor * (0.18 + 0.82 * diff * shadow) + uLightColor * sp * shadow * 0.5;
  fragColor = vec4(col, 1.0);
}`;
}

function csm3CascadeShadowState() {
  const { doc, node } = glDocument(640, 480, { webgl2: true });
  const depthProgram = glProgram(doc, node, CSM_DEPTH_VS, CSM_DEPTH_FS);
  const mainProgram = glProgram(doc, node, CSM_MAIN_VS, csmMainFragmentSource());
  const floor = planeGridGeometry(6, 6);
  const sphere = sphereGeometry(12, 12);
  const floorVbo = glBuffer(doc, node);
  const floorIbo = glBuffer(doc, node);
  const sphereVbo = glBuffer(doc, node);
  const sphereIbo = glBuffer(doc, node);
  const shadowTex = [0, 1, 2].map(() => glCreateObj(doc, node, OBJ.TEXTURE, 0));
  const shadowFbo = [0, 1, 2].map(() => glCreateObj(doc, node, OBJ.FRAMEBUFFER, 0));

  const dPos = attribLocation(doc, node, depthProgram, "aPos");
  const dLightVP = uniformLocation(doc, node, depthProgram, "uLightVP");
  const dModel = uniformLocation(doc, node, depthProgram, "uModel");

  const mPos = attribLocation(doc, node, mainProgram, "aPos");
  const mNormal = attribLocation(doc, node, mainProgram, "aNormal");
  const mViewProj = uniformLocation(doc, node, mainProgram, "uViewProj");
  const mView = uniformLocation(doc, node, mainProgram, "uView");
  const mModel = uniformLocation(doc, node, mainProgram, "uModel");
  const mNormalMat = uniformLocation(doc, node, mainProgram, "uNormalMat");
  const mLightVP0 = uniformLocation(doc, node, mainProgram, "uLightVP0");
  const mLightVP1 = uniformLocation(doc, node, mainProgram, "uLightVP1");
  const mLightVP2 = uniformLocation(doc, node, mainProgram, "uLightVP2");
  const mShadow0 = uniformLocation(doc, node, mainProgram, "uShadow0");
  const mShadow1 = uniformLocation(doc, node, mainProgram, "uShadow1");
  const mShadow2 = uniformLocation(doc, node, mainProgram, "uShadow2");
  const mSplit1 = uniformLocation(doc, node, mainProgram, "uSplit1");
  const mSplit2 = uniformLocation(doc, node, mainProgram, "uSplit2");
  const mLightPos = uniformLocation(doc, node, mainProgram, "uLightPos");
  const mEye = uniformLocation(doc, node, mainProgram, "uEye");
  const mBase = uniformLocation(doc, node, mainProgram, "uBaseColor");
  const mLightColor = uniformLocation(doc, node, mainProgram, "uLightColor");

  const proj = perspective(Math.PI / 4, 640 / 480, 0.1, 100);
  const view = multiplyMat4(rotationX(Math.atan(0.4)), translation(0, -1.2, -3));
  const viewProj = multiplyMat4(proj, view);
  const lightRot = multiplyMat4(rotationX(Math.PI / 2), translation(0, -4, 2.2));
  const lightVPs = [
    multiplyMat4(perspective(0.7, 1, 0.5, 40), lightRot),
    multiplyMat4(perspective(1.0, 1, 0.5, 40), lightRot),
    multiplyMat4(perspective(1.4, 1, 0.5, 40), lightRot),
  ];
  const eye = [0, 1.2, 3];
  const lightPos = [0, 4, 2.2];
  const floorModel = multiplyMat4(
    translation(0, -0.8, -1.8),
    multiplyMat4(rotationX(-Math.PI / 2), scaling(1.9, 1.9, 1)),
  );
  const objects = [
    [floor, floorVbo, floorIbo, floorModel, [0.5, 0.54, 0.62]],
    [sphere, sphereVbo, sphereIbo, multiplyMat4(translation(-0.8, 0.0, -1.3), scaling(0.45, 0.45, 0.45)), [0.88, 0.45, 0.2]],
    [sphere, sphereVbo, sphereIbo, multiplyMat4(translation(0.65, -0.1, -2.1), scaling(0.45, 0.45, 0.45)), [0.25, 0.62, 0.88]],
    [sphere, sphereVbo, sphereIbo, multiplyMat4(translation(-0.2, 0.05, -2.9), scaling(0.35, 0.35, 0.35)), [0.55, 0.78, 0.32]],
  ];

  const setup = cmdBuf()
    .viewport(0, 0, 640, 480)
    .disable(GL.DEPTH_TEST)
    .disable(GL.BLEND)
    .disable(GL.CULL_FACE)
    .depthMask(false);
  for (let c = 0; c < 3; c++) {
    setup
      .activeTexture(GL.TEXTURE0)
      .bindTexture(GL.TEXTURE_2D, shadowTex[c])
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MIN_FILTER, GL.NEAREST)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MAG_FILTER, GL.NEAREST)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_S, GL.CLAMP_TO_EDGE)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_T, GL.CLAMP_TO_EDGE)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_COMPARE_MODE, GL.COMPARE_REF_TO_TEXTURE)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_COMPARE_FUNC, GL.LEQUAL)
      .texImage2D(GL.TEXTURE_2D, 0, GL.DEPTH_COMPONENT24, 256, 256, null, {
        format: GL.DEPTH_COMPONENT,
        type: GL.UNSIGNED_INT,
      })
      .bindFramebuffer(GL.FRAMEBUFFER, shadowFbo[c])
      .framebufferTexture2D(GL.FRAMEBUFFER, GL.DEPTH_ATTACHMENT, GL.TEXTURE_2D, shadowTex[c], 0);
  }
  execChecked(doc, node, setup.finish());
  for (let c = 0; c < 3; c++) {
    execChecked(doc, node, cmdBuf().bindFramebuffer(GL.FRAMEBUFFER, shadowFbo[c]).finish());
    check(
      doc.webglCheckFramebufferStatus(node, GL.FRAMEBUFFER) === GL.FRAMEBUFFER_COMPLETE,
      `csm cascade ${c} framebuffer incomplete`,
    );
  }
  execChecked(
    doc,
    node,
    cmdBuf()
      .bindFramebuffer(GL.FRAMEBUFFER, 0)
      .bindBuffer(GL.ARRAY_BUFFER, floorVbo)
      .bufferData(GL.ARRAY_BUFFER, floor.vertexBytes)
      .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, floorIbo)
      .bufferData(GL.ELEMENT_ARRAY_BUFFER, floor.indexBytes)
      .bindBuffer(GL.ARRAY_BUFFER, sphereVbo)
      .bufferData(GL.ARRAY_BUFFER, sphere.vertexBytes)
      .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, sphereIbo)
      .bufferData(GL.ELEMENT_ARRAY_BUFFER, sphere.indexBytes)
      .enableVertexAttribArray(dPos)
      .enableVertexAttribArray(mPos)
      .enableVertexAttribArray(mNormal)
      .vertexAttribPointer(mNormal, 3, GL.FLOAT, false, sphere.stride, 12)
      .useProgram(depthProgram)
      .useProgram(mainProgram)
      .uniformMatrix4fv(mViewProj, false, viewProj)
      .uniformMatrix4fv(mView, false, view)
      .uniformMatrix4fv(mLightVP0, false, lightVPs[0])
      .uniformMatrix4fv(mLightVP1, false, lightVPs[1])
      .uniformMatrix4fv(mLightVP2, false, lightVPs[2])
      .uniform1iv(mShadow0, [0])
      .uniform1iv(mShadow1, [1])
      .uniform1iv(mShadow2, [2])
      .uniform1fv(mSplit1, [4.7])
      .uniform1fv(mSplit2, [5.6])
      .uniform3fv(mLightPos, lightPos)
      .uniform3fv(mEye, eye)
      .uniform3fv(mLightColor, [0.85, 0.82, 0.75])
      .finish(),
  );

  const cmds = cmdBuf();
  for (let c = 0; c < 3; c++) {
    cmds
      .bindFramebuffer(GL.FRAMEBUFFER, shadowFbo[c])
      .viewport(0, 0, 256, 256)
      .colorMask(false, false, false, false)
      .depthMask(true)
      .enable(GL.DEPTH_TEST)
      .depthFunc(GL.LESS)
      .disable(GL.BLEND)
      .disable(GL.CULL_FACE)
      .clearDepth(1)
      .clear(GL.DEPTH_BUFFER_BIT)
      .useProgram(depthProgram)
      .uniformMatrix4fv(dLightVP, false, lightVPs[c]);
    for (let i = 0; i < objects.length; i++) {
      const [geom, vbo, ibo, model] = objects[i];
      cmds
        .bindBuffer(GL.ARRAY_BUFFER, vbo)
        .vertexAttribPointer(dPos, 3, GL.FLOAT, false, geom.stride, 0)
        .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, ibo)
        .uniformMatrix4fv(dModel, false, model)
        .drawElements(GL.TRIANGLES, geom.indexCount, GL.UNSIGNED_SHORT, 0);
    }
  }
  cmds
    .bindFramebuffer(GL.FRAMEBUFFER, 0)
    .viewport(0, 0, 640, 480)
    .colorMask(true, true, true, true)
    .depthMask(true)
    .enable(GL.DEPTH_TEST)
    .depthFunc(GL.LESS)
    .disable(GL.BLEND)
    .disable(GL.CULL_FACE)
    .clearColor(0.03, 0.04, 0.07, 1)
    .clearDepth(1)
    .clear(GL.COLOR_BUFFER_BIT | GL.DEPTH_BUFFER_BIT)
    .activeTexture(GL.TEXTURE0)
    .bindTexture(GL.TEXTURE_2D, shadowTex[0])
    .activeTexture(GL.TEXTURE1)
    .bindTexture(GL.TEXTURE_2D, shadowTex[1])
    .activeTexture(GL.TEXTURE2)
    .bindTexture(GL.TEXTURE_2D, shadowTex[2])
    .useProgram(mainProgram);
  for (let i = 0; i < objects.length; i++) {
    const [geom, vbo, ibo, model, color] = objects[i];
    cmds
      .bindBuffer(GL.ARRAY_BUFFER, vbo)
      .vertexAttribPointer(mPos, 3, GL.FLOAT, false, geom.stride, 0)
      .vertexAttribPointer(mNormal, 3, GL.FLOAT, false, geom.stride, geom.stride >= 24 ? 12 : 0)
      .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, ibo)
      .uniformMatrix4fv(mModel, false, model)
      .uniformMatrix3fv(mNormalMat, false, normalMat3(model))
      .uniform3fv(mBase, color)
      .drawElements(GL.TRIANGLES, geom.indexCount, GL.UNSIGNED_SHORT, 0);
  }
  const finished = cmds.finish();

  return glState("csm-3cascade-shadow", doc, node, finished, (d, n) => {
    const center = pixel(d, n, 320, 240);
    const bg = pixel(d, n, 5, 5);
    check(center.length === 4 && bg.length === 4, "csm-3cascade-shadow readPixels");
    check(center[3] === 255 && bg[3] === 255, "csm-3cascade-shadow alpha");
    check(!samePixel(center, bg), "csm-3cascade-shadow did not draw");
  });
}

// -- webgl.point-light-cubeshadow ---------------------------------------------------------

const CUBESHADOW_DEPTH_VS = `#version 300 es
precision highp float;
layout(location = 0) in vec3 aPos;
uniform mat4 uLightVP;
uniform mat4 uModel;
out vec3 vWorld;
void main() {
  vec4 world = uModel * vec4(aPos, 1.0);
  vWorld = world.xyz;
  gl_Position = uLightVP * world;
}`;

const CUBESHADOW_DEPTH_FS = `#version 300 es
precision highp float;
in vec3 vWorld;
uniform vec3 uLightPos;
uniform float uFarDist;
out vec4 fragColor;
void main() {
  float d = clamp(length(vWorld - uLightPos) / uFarDist, 0.0, 1.0);
  fragColor = vec4(d, d, d, 1.0);
}`;

const CUBESHADOW_MAIN_VS = `#version 300 es
precision highp float;
layout(location = 0) in vec3 aPos;
layout(location = 1) in vec3 aNormal;
uniform mat4 uViewProj;
uniform mat4 uModel;
uniform mat3 uNormalMat;
out vec3 vWorld;
out vec3 vNormal;
void main() {
  vec4 world = uModel * vec4(aPos, 1.0);
  vWorld = world.xyz;
  vNormal = uNormalMat * aNormal;
  gl_Position = uViewProj * world;
}`;

const CUBESHADOW_MAIN_FS = `#version 300 es
precision highp float;
in vec3 vWorld;
in vec3 vNormal;
uniform samplerCube uShadowCube;
uniform vec3 uEye;
uniform vec3 uLightPos;
uniform vec3 uBaseColor;
uniform vec3 uLightColor;
uniform float uFarDist;
uniform float uBias;
out vec4 fragColor;
void main() {
  vec3 toFrag = vWorld - uLightPos;
  float actual = clamp(length(toFrag) / uFarDist, 0.0, 1.0);
  float stored = texture(uShadowCube, normalize(toFrag)).r;
  float shadow = 1.0;
  if (stored + uBias < actual) {
    shadow = 0.0;
  }
  vec3 N = normalize(vNormal);
  vec3 L = normalize(uLightPos - vWorld);
  vec3 V = normalize(uEye - vWorld);
  vec3 H = normalize(L + V);
  float diff = max(dot(N, L), 0.0);
  float spec = pow(max(dot(N, H), 0.0), 42.0);
  vec3 col = uBaseColor * (0.14 + 0.86 * diff * (0.25 + 0.75 * shadow));
  col += uLightColor * spec * shadow * 0.55;
  col += vec3(0.04, 0.05, 0.08) * uBaseColor;
  fragColor = vec4(pow(clamp(col, 0.0, 1.0), vec3(1.0 / 2.2)), 1.0);
}`;

const CUBE_FACE_TARGETS = [
  { dir: [1, 0, 0], up: [0, -1, 0] },
  { dir: [-1, 0, 0], up: [0, -1, 0] },
  { dir: [0, 1, 0], up: [0, 0, 1] },
  { dir: [0, -1, 0], up: [0, 0, -1] },
  { dir: [0, 0, 1], up: [0, -1, 0] },
  { dir: [0, 0, -1], up: [0, -1, 0] },
];

function pointLightCubeshadowState() {
  const { doc, node } = glDocument(640, 480, { webgl2: true });
  const depthProgram = glProgram(doc, node, CUBESHADOW_DEPTH_VS, CUBESHADOW_DEPTH_FS);
  const mainProgram = glProgram(doc, node, CUBESHADOW_MAIN_VS, CUBESHADOW_MAIN_FS);
  const floor = cubeGeometry();
  const sphere = sphereGeometry(16, 16);
  const floorVbo = glBuffer(doc, node);
  const floorIbo = glBuffer(doc, node);
  const sphereVbo = glBuffer(doc, node);
  const sphereIbo = glBuffer(doc, node);
  const shadowCube = glCreateObj(doc, node, OBJ.TEXTURE, 0);
  const shadowRb = glCreateObj(doc, node, OBJ.RENDERBUFFER, 0);
  const shadowFbo = glCreateObj(doc, node, OBJ.FRAMEBUFFER, 0);

  const dPos = attribLocation(doc, node, depthProgram, "aPos");
  const dLightVP = uniformLocation(doc, node, depthProgram, "uLightVP");
  const dModel = uniformLocation(doc, node, depthProgram, "uModel");
  const dLightPos = uniformLocation(doc, node, depthProgram, "uLightPos");
  const dFarDist = uniformLocation(doc, node, depthProgram, "uFarDist");

  const mPos = attribLocation(doc, node, mainProgram, "aPos");
  const mNormal = attribLocation(doc, node, mainProgram, "aNormal");
  const mViewProj = uniformLocation(doc, node, mainProgram, "uViewProj");
  const mModel = uniformLocation(doc, node, mainProgram, "uModel");
  const mNormalMat = uniformLocation(doc, node, mainProgram, "uNormalMat");
  const mShadowCube = uniformLocation(doc, node, mainProgram, "uShadowCube");
  const mEye = uniformLocation(doc, node, mainProgram, "uEye");
  const mLightPos = uniformLocation(doc, node, mainProgram, "uLightPos");
  const mBase = uniformLocation(doc, node, mainProgram, "uBaseColor");
  const mLightColor = uniformLocation(doc, node, mainProgram, "uLightColor");
  const mFarDist = uniformLocation(doc, node, mainProgram, "uFarDist");
  const mBias = uniformLocation(doc, node, mainProgram, "uBias");

  const lightPos = [1.8, 2.8, 2.2];
  const farDist = 20.0;
  const lightProj = perspective(Math.PI / 2, 1, 0.1, 50);
  const faceVPs = CUBE_FACE_TARGETS.map(({ dir, up }) =>
    multiplyMat4(
      lightProj,
      lookAt(lightPos, [lightPos[0] + dir[0], lightPos[1] + dir[1], lightPos[2] + dir[2]], up),
    ),
  );
  const proj = perspective(Math.PI / 4, 640 / 480, 0.1, 100);
  const view = lookAt([0, 0.9, 3.6], [0, -0.3, 0], [0, 1, 0]);
  const viewProj = multiplyMat4(proj, view);
  const eye = [0, 0.9, 3.6];
  const floorModel = multiplyMat4(translation(0, -0.85, -0.2), scaling(4.0, 0.12, 4.0));
  const objects = [
    [floor, floorVbo, floorIbo, floorModel, [0.62, 0.64, 0.7]],
    [sphere, sphereVbo, sphereIbo, multiplyMat4(translation(0, 0.2, 0), scaling(0.65, 0.65, 0.65)), [0.9, 0.48, 0.2]],
    [sphere, sphereVbo, sphereIbo, multiplyMat4(translation(1.15, -0.15, -0.4), scaling(0.42, 0.42, 0.42)), [0.25, 0.62, 0.88]],
    [sphere, sphereVbo, sphereIbo, multiplyMat4(translation(-0.95, -0.2, 0.25), scaling(0.36, 0.36, 0.36)), [0.55, 0.78, 0.32]],
  ];

  const setup = cmdBuf()
    .viewport(0, 0, 640, 480)
    .disable(GL.DEPTH_TEST)
    .disable(GL.BLEND)
    .disable(GL.CULL_FACE)
    .depthMask(false)
    .activeTexture(GL.TEXTURE0)
    .bindTexture(GL.TEXTURE_CUBE_MAP, shadowCube)
    .texParameteri(GL.TEXTURE_CUBE_MAP, GL.TEXTURE_MIN_FILTER, GL.NEAREST)
    .texParameteri(GL.TEXTURE_CUBE_MAP, GL.TEXTURE_MAG_FILTER, GL.NEAREST)
    .texParameteri(GL.TEXTURE_CUBE_MAP, GL.TEXTURE_WRAP_S, GL.CLAMP_TO_EDGE)
    .texParameteri(GL.TEXTURE_CUBE_MAP, GL.TEXTURE_WRAP_T, GL.CLAMP_TO_EDGE);
  const faces = [
    GL.TEXTURE_CUBE_MAP_POSITIVE_X,
    GL.TEXTURE_CUBE_MAP_NEGATIVE_X,
    GL.TEXTURE_CUBE_MAP_POSITIVE_Y,
    GL.TEXTURE_CUBE_MAP_NEGATIVE_Y,
    GL.TEXTURE_CUBE_MAP_POSITIVE_Z,
    GL.TEXTURE_CUBE_MAP_NEGATIVE_Z,
  ];
  for (let f = 0; f < 6; f++) {
    setup.texImage2D(faces[f], 0, GL.RGBA8, 128, 128, null, {
      format: GL.RGBA,
      type: GL.UNSIGNED_BYTE,
    });
  }
  setup
    .bindRenderbuffer(GL.RENDERBUFFER, shadowRb)
    .renderbufferStorage(GL.RENDERBUFFER, GL.DEPTH_COMPONENT24, 128, 128)
    .bindFramebuffer(GL.FRAMEBUFFER, shadowFbo)
    .framebufferTexture2D(
      GL.FRAMEBUFFER,
      GL.COLOR_ATTACHMENT0,
      GL.TEXTURE_CUBE_MAP_POSITIVE_X,
      shadowCube,
      0,
    )
    .framebufferRenderbuffer(GL.FRAMEBUFFER, GL.DEPTH_ATTACHMENT, GL.RENDERBUFFER, shadowRb);
  execChecked(doc, node, setup.finish());
  check(
    doc.webglCheckFramebufferStatus(node, GL.FRAMEBUFFER) === GL.FRAMEBUFFER_COMPLETE,
    "point-light-cubeshadow framebuffer incomplete",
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
      .bindBuffer(GL.ARRAY_BUFFER, sphereVbo)
      .bufferData(GL.ARRAY_BUFFER, sphere.vertexBytes)
      .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, sphereIbo)
      .bufferData(GL.ELEMENT_ARRAY_BUFFER, sphere.indexBytes)
      .enableVertexAttribArray(dPos)
      .enableVertexAttribArray(mPos)
      .enableVertexAttribArray(mNormal)
      .vertexAttribPointer(mNormal, 3, GL.FLOAT, false, sphere.stride, 12)
      .useProgram(depthProgram)
      .uniform3fv(dLightPos, lightPos)
      .uniform1fv(dFarDist, [farDist])
      .useProgram(mainProgram)
      .uniformMatrix4fv(mViewProj, false, viewProj)
      .uniform1iv(mShadowCube, [0])
      .uniform3fv(mEye, eye)
      .uniform3fv(mLightPos, lightPos)
      .uniform3fv(mLightColor, [0.95, 0.92, 0.85])
      .uniform1fv(mFarDist, [farDist])
      .uniform1fv(mBias, [0.015])
      .finish(),
  );

  const cmds = cmdBuf();
  for (let f = 0; f < 6; f++) {
    cmds
      .bindFramebuffer(GL.FRAMEBUFFER, shadowFbo)
      .framebufferTexture2D(GL.FRAMEBUFFER, GL.COLOR_ATTACHMENT0, faces[f], shadowCube, 0)
      .viewport(0, 0, 128, 128)
      .colorMask(true, true, true, true)
      .depthMask(true)
      .enable(GL.DEPTH_TEST)
      .depthFunc(GL.LESS)
      .disable(GL.BLEND)
      .disable(GL.CULL_FACE)
      .clearColor(1, 1, 1, 1)
      .clearDepth(1)
      .clear(GL.COLOR_BUFFER_BIT | GL.DEPTH_BUFFER_BIT)
      .useProgram(depthProgram)
      .uniformMatrix4fv(dLightVP, false, faceVPs[f]);
    for (let i = 0; i < objects.length; i++) {
      const [geom, vbo, ibo, model] = objects[i];
      cmds
        .bindBuffer(GL.ARRAY_BUFFER, vbo)
        .vertexAttribPointer(dPos, 3, GL.FLOAT, false, geom.stride, 0)
        .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, ibo)
        .uniformMatrix4fv(dModel, false, model)
        .drawElements(GL.TRIANGLES, geom.indexCount, GL.UNSIGNED_SHORT, 0);
    }
  }
  cmds
    .bindFramebuffer(GL.FRAMEBUFFER, 0)
    .viewport(0, 0, 640, 480)
    .colorMask(true, true, true, true)
    .depthMask(true)
    .enable(GL.DEPTH_TEST)
    .depthFunc(GL.LESS)
    .disable(GL.BLEND)
    .disable(GL.CULL_FACE)
    .clearColor(0.025, 0.035, 0.06, 1)
    .clearDepth(1)
    .clear(GL.COLOR_BUFFER_BIT | GL.DEPTH_BUFFER_BIT)
    .activeTexture(GL.TEXTURE0)
    .bindTexture(GL.TEXTURE_CUBE_MAP, shadowCube)
    .useProgram(mainProgram);
  for (let i = 0; i < objects.length; i++) {
    const [geom, vbo, ibo, model, color] = objects[i];
    cmds
      .bindBuffer(GL.ARRAY_BUFFER, vbo)
      .vertexAttribPointer(mPos, 3, GL.FLOAT, false, geom.stride, 0)
      .vertexAttribPointer(mNormal, 3, GL.FLOAT, false, geom.stride, geom.stride >= 24 ? 12 : 0)
      .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, ibo)
      .uniformMatrix4fv(mModel, false, model)
      .uniformMatrix3fv(mNormalMat, false, normalMat3(model))
      .uniform3fv(mBase, color)
      .drawElements(GL.TRIANGLES, geom.indexCount, GL.UNSIGNED_SHORT, 0);
  }
  const finished = cmds.finish();

  return glState("point-light-cubeshadow", doc, node, finished, (d, n) => {
    const center = pixel(d, n, 320, 240);
    const bg = pixel(d, n, 5, 5);
    check(center.length === 4 && bg.length === 4, "point-light-cubeshadow readPixels");
    check(center[3] === 255 && bg[3] === 255, "point-light-cubeshadow alpha");
    check(!samePixel(center, bg), "point-light-cubeshadow did not draw");
  });
}

// -- webgl.deferred-spotlights ------------------------------------------------------------

const DEFERRED_G_VS = `#version 300 es
precision highp float;
layout(location = 0) in vec3 aPos;
layout(location = 1) in vec3 aNormal;
uniform mat4 uViewProj;
uniform mat4 uView;
uniform mat4 uModel;
out vec3 vViewPos;
out vec3 vNormal;
void main() {
  vec4 world = uModel * vec4(aPos, 1.0);
  vec4 viewPos = uView * world;
  vViewPos = viewPos.xyz;
  vNormal = (uView * vec4((uModel * vec4(aNormal, 0.0)).xyz, 0.0)).xyz;
  gl_Position = uViewProj * world;
}`;

const DEFERRED_G_FS = `#version 300 es
precision highp float;
in vec3 vViewPos;
in vec3 vNormal;
uniform vec3 uBaseColor;
layout(location = 0) out vec4 outAlbedo;
layout(location = 1) out vec4 outNormalPos;
void main() {
  outAlbedo = vec4(uBaseColor, 1.0);
  outNormalPos = vec4(normalize(vNormal), -vViewPos.z);
}`;

const DEFERRED_LIGHT_VS = `#version 300 es
precision highp float;
layout(location = 0) in vec3 aPos;
uniform mat4 uProj;
uniform mat4 uModel;
void main() {
  gl_Position = uProj * uModel * vec4(aPos, 1.0);
}`;

const DEFERRED_LIGHT_FS = `#version 300 es
precision highp float;
uniform sampler2D uAlbedo;
uniform sampler2D uNormalPos;
uniform vec2 uInvRes;
uniform vec2 uProjScale;
uniform vec3 uLightPosView;
uniform vec3 uLightDir;
uniform vec3 uLightColor;
uniform float uRange;
uniform float uCosInner;
uniform float uCosOuter;
out vec4 fragColor;
void main() {
  vec2 uv = gl_FragCoord.xy * uInvRes;
  vec4 albedo = texture(uAlbedo, uv);
  if (albedo.a < 0.5) {
    discard;
  }
  vec4 np = texture(uNormalPos, uv);
  float d = np.a;
  vec2 ndc = uv * 2.0 - 1.0;
  vec3 p = vec3(ndc.x * d / uProjScale.x, ndc.y * d / uProjScale.y, -d);
  vec3 N = normalize(np.xyz);
  vec3 toLight = uLightPosView - p;
  float dist = length(toLight);
  vec3 L = toLight / max(dist, 0.0001);
  float att = clamp(1.0 - dist / uRange, 0.0, 1.0);
  att *= att;
  vec3 fromLight = -L;
  float cosAngle = dot(fromLight, uLightDir);
  float spot = smoothstep(uCosOuter, uCosInner, cosAngle);
  float diff = max(dot(N, L), 0.0);
  float halo = max(dot(N, L) * 0.5 + 0.5, 0.0);
  vec3 contrib = albedo.rgb * uLightColor * (diff + 0.15 * halo) * att * spot;
  fragColor = vec4(contrib, 0.0);
}`;

const DEFERRED_COPY_FS = `#version 300 es
precision highp float;
in vec2 vUv;
uniform sampler2D uColor;
out vec4 fragColor;
void main() {
  fragColor = vec4(texture(uColor, vUv).rgb, 1.0);
}`;

function deferredSpotlightsState() {
  const { doc, node } = glDocument(640, 480, { webgl2: true });
  const gProgram = glProgram(doc, node, DEFERRED_G_VS, DEFERRED_G_FS);
  const lightProgram = glProgram(doc, node, DEFERRED_LIGHT_VS, DEFERRED_LIGHT_FS);
  const copyProgram = glProgram(doc, node, SSAO_QUAD_VS, DEFERRED_COPY_FS);
  const floor = cubeGeometry();
  const sphere = sphereGeometry(12, 12);
  const cube = cubeGeometry();
  const floorVbo = glBuffer(doc, node);
  const floorIbo = glBuffer(doc, node);
  const sphereVbo = glBuffer(doc, node);
  const sphereIbo = glBuffer(doc, node);
  const cubeVbo = glBuffer(doc, node);
  const cubeIbo = glBuffer(doc, node);
  const quadVbo = glBuffer(doc, node);
  const albedoTex = glCreateObj(doc, node, OBJ.TEXTURE, 0);
  const normalPosTex = glCreateObj(doc, node, OBJ.TEXTURE, 0);
  const litTex = glCreateObj(doc, node, OBJ.TEXTURE, 0);
  const depthRb = glCreateObj(doc, node, OBJ.RENDERBUFFER, 0);
  const gFbo = glCreateObj(doc, node, OBJ.FRAMEBUFFER, 0);
  const litFbo = glCreateObj(doc, node, OBJ.FRAMEBUFFER, 0);

  const gPos = attribLocation(doc, node, gProgram, "aPos");
  const gNormal = attribLocation(doc, node, gProgram, "aNormal");
  const gViewProj = uniformLocation(doc, node, gProgram, "uViewProj");
  const gView = uniformLocation(doc, node, gProgram, "uView");
  const gModel = uniformLocation(doc, node, gProgram, "uModel");
  const gBase = uniformLocation(doc, node, gProgram, "uBaseColor");

  const lPos = attribLocation(doc, node, lightProgram, "aPos");
  const lProj = uniformLocation(doc, node, lightProgram, "uProj");
  const lModel = uniformLocation(doc, node, lightProgram, "uModel");
  const lAlbedo = uniformLocation(doc, node, lightProgram, "uAlbedo");
  const lNormalPos = uniformLocation(doc, node, lightProgram, "uNormalPos");
  const lInvRes = uniformLocation(doc, node, lightProgram, "uInvRes");
  const lProjScale = uniformLocation(doc, node, lightProgram, "uProjScale");
  const lLightPosView = uniformLocation(doc, node, lightProgram, "uLightPosView");
  const lLightDir = uniformLocation(doc, node, lightProgram, "uLightDir");
  const lLightColor = uniformLocation(doc, node, lightProgram, "uLightColor");
  const lRange = uniformLocation(doc, node, lightProgram, "uRange");
  const lCosInner = uniformLocation(doc, node, lightProgram, "uCosInner");
  const lCosOuter = uniformLocation(doc, node, lightProgram, "uCosOuter");

  const cPos = attribLocation(doc, node, copyProgram, "aPos");
  const cColor = uniformLocation(doc, node, copyProgram, "uColor");

  const proj = perspective(Math.PI / 4, 640 / 480, 0.1, 100);
  const view = lookAt([0, 1.0, 4.0], [0, -0.2, 0], [0, 1, 0]);
  const viewProj = multiplyMat4(proj, view);
  const floorModel = multiplyMat4(translation(0, -1.0, -0.8), scaling(5.0, 0.12, 5.0));
  const scene = [
    [floor, floorVbo, floorIbo, floorModel, [0.55, 0.58, 0.64]],
    [sphere, sphereVbo, sphereIbo, multiplyMat4(translation(-1.0, -0.1, -0.6), scaling(0.7, 0.7, 0.7)), [0.85, 0.5, 0.25]],
    [sphere, sphereVbo, sphereIbo, multiplyMat4(translation(0.9, 0.0, -1.0), scaling(0.6, 0.6, 0.6)), [0.3, 0.62, 0.88]],
    [cube, cubeVbo, cubeIbo, multiplyMat4(translation(0.1, 0.25, -1.8), multiplyMat4(rotationY(0.5), scaling(0.65, 0.65, 0.65))), [0.45, 0.78, 0.35]],
  ];

  const lightDefs = [
    { world: [-1.35, -0.72, -0.9], target: [-1.35, -0.94, -0.9], color: [1.4, 0.35, 0.25], range: 0.7 },
    { world: [1.3, -0.72, -1.0], target: [1.3, -0.94, -1.0], color: [0.25, 0.65, 1.4], range: 0.7 },
    { world: [-0.7, -0.72, -1.7], target: [-0.7, -0.94, -1.7], color: [1.3, 1.1, 0.3], range: 0.7 },
    { world: [0.75, -0.72, -1.8], target: [0.75, -0.94, -1.8], color: [0.3, 1.35, 0.55], range: 0.7 },
    { world: [0.0, -0.7, -2.2], target: [0.0, -0.94, -2.26], color: [1.35, 0.3, 1.25], range: 0.7 },
    { world: [-1.45, -0.72, -2.4], target: [-1.45, -0.94, -2.4], color: [0.35, 1.25, 1.35], range: 0.7 },
    { world: [1.45, -0.72, -2.5], target: [1.45, -0.94, -2.5], color: [1.4, 0.75, 0.2], range: 0.7 },
    { world: [-0.35, -0.72, -0.4], target: [-0.35, -0.94, -0.4], color: [1.2, 1.2, 1.35], range: 0.7 },
  ];
  const lights = lightDefs.map((l) => {
    const pv = transformPoint(view, l.world);
    const dirW = normalize3([
      l.target[0] - l.world[0],
      l.target[1] - l.world[1],
      l.target[2] - l.world[2],
    ]);
    const dirV = normalize3(transformDir(view, dirW));
    return {
      posView: pv,
      dirView: dirV,
      color: l.color,
      range: l.range,
      model: multiplyMat4(translation(pv[0], pv[1], pv[2]), scaling(l.range, l.range, l.range)),
    };
  });

  execChecked(
    doc,
    node,
    cmdBuf()
      .viewport(0, 0, 640, 480)
      .disable(GL.DEPTH_TEST)
      .disable(GL.BLEND)
      .disable(GL.CULL_FACE)
      .depthMask(false)
      .activeTexture(GL.TEXTURE0)
      .bindTexture(GL.TEXTURE_2D, albedoTex)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MIN_FILTER, GL.NEAREST)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MAG_FILTER, GL.NEAREST)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_S, GL.CLAMP_TO_EDGE)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_T, GL.CLAMP_TO_EDGE)
      .texImage2D(GL.TEXTURE_2D, 0, GL.RGBA8, 640, 480, null, {
        format: GL.RGBA,
        type: GL.UNSIGNED_BYTE,
      })
      .bindTexture(GL.TEXTURE_2D, normalPosTex)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MIN_FILTER, GL.NEAREST)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MAG_FILTER, GL.NEAREST)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_S, GL.CLAMP_TO_EDGE)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_T, GL.CLAMP_TO_EDGE)
      .texImage2D(GL.TEXTURE_2D, 0, GL.RGBA16F, 640, 480, null, {
        format: GL.RGBA,
        type: GL.HALF_FLOAT,
      })
      .bindTexture(GL.TEXTURE_2D, litTex)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MIN_FILTER, GL.LINEAR)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MAG_FILTER, GL.LINEAR)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_S, GL.CLAMP_TO_EDGE)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_T, GL.CLAMP_TO_EDGE)
      .texImage2D(GL.TEXTURE_2D, 0, GL.RGBA8, 640, 480, null, {
        format: GL.RGBA,
        type: GL.UNSIGNED_BYTE,
      })
      .bindRenderbuffer(GL.RENDERBUFFER, depthRb)
      .renderbufferStorage(GL.RENDERBUFFER, GL.DEPTH_COMPONENT24, 640, 480)
      .bindFramebuffer(GL.FRAMEBUFFER, gFbo)
      .framebufferTexture2D(GL.FRAMEBUFFER, GL.COLOR_ATTACHMENT0, GL.TEXTURE_2D, albedoTex, 0)
      .framebufferTexture2D(GL.FRAMEBUFFER, GL.COLOR_ATTACHMENT1, GL.TEXTURE_2D, normalPosTex, 0)
      .framebufferRenderbuffer(GL.FRAMEBUFFER, GL.DEPTH_ATTACHMENT, GL.RENDERBUFFER, depthRb)
      .drawBuffers([GL.COLOR_ATTACHMENT0, GL.COLOR_ATTACHMENT1])
      .bindFramebuffer(GL.FRAMEBUFFER, litFbo)
      .framebufferTexture2D(GL.FRAMEBUFFER, GL.COLOR_ATTACHMENT0, GL.TEXTURE_2D, litTex, 0)
      .framebufferRenderbuffer(GL.FRAMEBUFFER, GL.DEPTH_ATTACHMENT, GL.RENDERBUFFER, depthRb)
      .finish(),
  );
  for (const [fbo, name] of [
    [gFbo, "deferred g-buffer"],
    [litFbo, "deferred lit"],
  ]) {
    execChecked(doc, node, cmdBuf().bindFramebuffer(GL.FRAMEBUFFER, fbo).finish());
    check(
      doc.webglCheckFramebufferStatus(node, GL.FRAMEBUFFER) === GL.FRAMEBUFFER_COMPLETE,
      `${name} framebuffer incomplete`,
    );
  }
  execChecked(
    doc,
    node,
    cmdBuf()
      .bindFramebuffer(GL.FRAMEBUFFER, 0)
      .bindBuffer(GL.ARRAY_BUFFER, floorVbo)
      .bufferData(GL.ARRAY_BUFFER, floor.vertexBytes)
      .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, floorIbo)
      .bufferData(GL.ELEMENT_ARRAY_BUFFER, floor.indexBytes)
      .bindBuffer(GL.ARRAY_BUFFER, sphereVbo)
      .bufferData(GL.ARRAY_BUFFER, sphere.vertexBytes)
      .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, sphereIbo)
      .bufferData(GL.ELEMENT_ARRAY_BUFFER, sphere.indexBytes)
      .bindBuffer(GL.ARRAY_BUFFER, cubeVbo)
      .bufferData(GL.ARRAY_BUFFER, cube.vertexBytes)
      .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, cubeIbo)
      .bufferData(GL.ELEMENT_ARRAY_BUFFER, cube.indexBytes)
      .bindBuffer(GL.ARRAY_BUFFER, quadVbo)
      .bufferData(GL.ARRAY_BUFFER, QUAD_BYTES)
      .enableVertexAttribArray(gPos)
      .enableVertexAttribArray(gNormal)
      .enableVertexAttribArray(lPos)
      .enableVertexAttribArray(cPos)
      .useProgram(gProgram)
      .uniformMatrix4fv(gViewProj, false, viewProj)
      .uniformMatrix4fv(gView, false, view)
      .useProgram(lightProgram)
      .uniformMatrix4fv(lProj, false, proj)
      .uniform1iv(lAlbedo, [0])
      .uniform1iv(lNormalPos, [1])
      .uniform2fv(lInvRes, [1 / 640, 1 / 480])
      .uniform2fv(lProjScale, [proj[0], proj[5]])
      .uniform1fv(lRange, [0.7])
      .uniform1fv(lCosInner, [0.82])
      .uniform1fv(lCosOuter, [0.25])
      .useProgram(copyProgram)
      .uniform1iv(cColor, [0])
      .finish(),
  );

  const cmds = cmdBuf()
    // G-buffer pass: RGBA8 albedo + RGBA16F normal/view-depth.
    .bindFramebuffer(GL.FRAMEBUFFER, gFbo)
    .viewport(0, 0, 640, 480)
    .colorMask(true, true, true, true)
    .depthMask(true)
    .enable(GL.DEPTH_TEST)
    .depthFunc(GL.LESS)
    .disable(GL.BLEND)
    .disable(GL.CULL_FACE)
    .clearColor(0, 0, 0, 0)
    .clearDepth(1)
    .clear(GL.COLOR_BUFFER_BIT | GL.DEPTH_BUFFER_BIT)
    .useProgram(gProgram);
  for (let i = 0; i < scene.length; i++) {
    const [geom, vbo, ibo, model, color] = scene[i];
    cmds
      .bindBuffer(GL.ARRAY_BUFFER, vbo)
      .vertexAttribPointer(gPos, 3, GL.FLOAT, false, geom.stride, 0)
      .vertexAttribPointer(gNormal, 3, GL.FLOAT, false, geom.stride, 12)
      .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, ibo)
      .uniformMatrix4fv(gModel, false, model)
      .uniform3fv(gBase, color)
      .drawElements(GL.TRIANGLES, geom.indexCount, GL.UNSIGNED_SHORT, 0);
  }
  cmds
    // 8 additive spotlight volume spheres against shared scene depth.
    .bindFramebuffer(GL.FRAMEBUFFER, litFbo)
    .viewport(0, 0, 640, 480)
    .colorMask(true, true, true, true)
    .depthMask(false)
    .enable(GL.DEPTH_TEST)
    .depthFunc(GREATER)
    .enable(GL.CULL_FACE)
    .cullFace(GL.FRONT)
    .frontFace(GL.CW)
    .enable(GL.BLEND)
    .blendFunc(GL.ONE, GL.ONE)
    .blendEquation(GL.FUNC_ADD)
    .clearColor(0.03, 0.04, 0.07, 1)
    .clear(GL.COLOR_BUFFER_BIT)
    .activeTexture(GL.TEXTURE0)
    .bindTexture(GL.TEXTURE_2D, albedoTex)
    .activeTexture(GL.TEXTURE1)
    .bindTexture(GL.TEXTURE_2D, normalPosTex)
    .useProgram(lightProgram)
    .bindBuffer(GL.ARRAY_BUFFER, sphereVbo)
    .vertexAttribPointer(lPos, 3, GL.FLOAT, false, sphere.stride, 0)
    .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, sphereIbo);
  for (let i = 0; i < lights.length; i++) {
    const l = lights[i];
    cmds
      .uniformMatrix4fv(lModel, false, l.model)
      .uniform3fv(lLightPosView, l.posView)
      .uniform3fv(lLightDir, l.dirView)
      .uniform3fv(lLightColor, l.color)
      .uniform1fv(lRange, [l.range])
      .drawElements(GL.TRIANGLES, sphere.indexCount, GL.UNSIGNED_SHORT, 0);
  }
  cmds
    // Copy lit target to the default framebuffer.
    .bindFramebuffer(GL.FRAMEBUFFER, 0)
    .viewport(0, 0, 640, 480)
    .disable(GL.DEPTH_TEST)
    .disable(GL.BLEND)
    .disable(GL.CULL_FACE)
    .depthMask(false)
    .activeTexture(GL.TEXTURE0)
    .bindTexture(GL.TEXTURE_2D, litTex)
    .useProgram(copyProgram)
    .bindBuffer(GL.ARRAY_BUFFER, quadVbo)
    .vertexAttribPointer(cPos, 2, GL.FLOAT, false, 8, 0)
    .clearColor(0, 0, 0, 1)
    .clear(GL.COLOR_BUFFER_BIT)
    .drawArrays(GL.TRIANGLES, 0, 6);
  const finished = cmds.finish();

  return glState("deferred-spotlights", doc, node, finished, (d, n) => {
    const center = pixel(d, n, 320, 240);
    const bg = pixel(d, n, 5, 5);
    check(center.length === 4 && bg.length === 4, "deferred-spotlights readPixels");
    check(center[3] === 255 && bg[3] === 255, "deferred-spotlights alpha");
    check(!samePixel(center, bg), "deferred-spotlights did not draw");
  });
}

// -- webgl.parallax-occlusion -------------------------------------------------------------

const POM_VS = `#version 300 es
precision highp float;
layout(location = 0) in vec3 aPos;
layout(location = 1) in vec2 aUv;
uniform mat4 uViewProj;
uniform mat4 uModel;
out vec3 vWorld;
out vec3 vTangent;
out vec3 vBitangent;
out vec3 vNormal;
out vec2 vUv;
void main() {
  vec4 world = uModel * vec4(aPos, 1.0);
  vWorld = world.xyz;
  vTangent = normalize((uModel * vec4(1.0, 0.0, 0.0, 0.0)).xyz);
  vBitangent = normalize((uModel * vec4(0.0, 1.0, 0.0, 0.0)).xyz);
  vNormal = normalize(cross(vTangent, vBitangent));
  vUv = aUv;
  gl_Position = uViewProj * world;
}`;

const POM_FS = `#version 300 es
precision highp float;
in vec3 vWorld;
in vec3 vTangent;
in vec3 vBitangent;
in vec3 vNormal;
in vec2 vUv;
uniform sampler2D uHeight;
uniform sampler2D uNormal;
uniform vec3 uEye;
uniform vec3 uLightDir;
uniform vec3 uBaseColor;
uniform float uHeightScale;
uniform float uLayers;
out vec4 fragColor;
void main() {
  vec3 V = normalize(uEye - vWorld);
  vec3 T = normalize(vTangent);
  vec3 B = normalize(vBitangent);
  vec3 N = normalize(vNormal);
  vec3 viewTS = vec3(dot(V, T), dot(V, B), dot(V, N));
  float layerDepth = 1.0 / uLayers;
  float currentLayerDepth = 0.0;
  vec2 deltaUv = (viewTS.xy / max(viewTS.z, 0.12)) * uHeightScale / uLayers;
  vec2 currentUv = vUv;
  float currentDepth = 1.0 - texture(uHeight, currentUv).r;
  for (int i = 0; i < 16; i++) {
    if (currentLayerDepth >= currentDepth) {
      break;
    }
    currentUv -= deltaUv;
    currentDepth = 1.0 - texture(uHeight, currentUv).r;
    currentLayerDepth += layerDepth;
  }
  vec2 prevUv = currentUv + deltaUv;
  float afterDepth = currentDepth - currentLayerDepth;
  float beforeDepth = (1.0 - texture(uHeight, prevUv).r) - currentLayerDepth + layerDepth;
  float weight = clamp(afterDepth / (afterDepth - beforeDepth + 1e-5), 0.0, 1.0);
  vec2 finalUv = mix(currentUv, prevUv, weight);
  vec3 tn = texture(uNormal, finalUv).xyz * 2.0 - 1.0;
  vec3 worldN = normalize(T * tn.x + B * tn.y + N * tn.z);
  vec3 L = normalize(uLightDir);
  vec3 H = normalize(L + V);
  float diff = max(dot(worldN, L), 0.0);
  float spec = pow(max(dot(worldN, H), 0.0), 48.0);
  float ao = clamp(texture(uHeight, finalUv).r * 0.8 + 0.2, 0.0, 1.0);
  vec3 col = uBaseColor * (0.16 + 0.84 * diff) * ao + vec3(1.0, 0.95, 0.85) * spec * 0.9;
  col = pow(clamp(col, 0.0, 1.0), vec3(1.0 / 2.2));
  fragColor = vec4(col, 1.0);
}`;

function parallaxOcclusionState() {
  const { doc, node } = glDocument(640, 480, { webgl2: true });
  const program = glProgram(doc, node, POM_VS, POM_FS);
  const plane = planeGridGeometry(8, 8);
  const vbo = glBuffer(doc, node);
  const ibo = glBuffer(doc, node);
  const heightTex = glCreateObj(doc, node, OBJ.TEXTURE, 0);
  const normalTex = glCreateObj(doc, node, OBJ.TEXTURE, 0);

  const aPos = attribLocation(doc, node, program, "aPos");
  const aUv = attribLocation(doc, node, program, "aUv");
  const uViewProj = uniformLocation(doc, node, program, "uViewProj");
  const uModel = uniformLocation(doc, node, program, "uModel");
  const uHeight = uniformLocation(doc, node, program, "uHeight");
  const uNormal = uniformLocation(doc, node, program, "uNormal");
  const uEye = uniformLocation(doc, node, program, "uEye");
  const uLightDir = uniformLocation(doc, node, program, "uLightDir");
  const uBaseColor = uniformLocation(doc, node, program, "uBaseColor");
  const uHeightScale = uniformLocation(doc, node, program, "uHeightScale");
  const uLayers = uniformLocation(doc, node, program, "uLayers");

  const proj = perspective(Math.PI / 4, 640 / 480, 0.1, 100);
  const view = lookAt([0, 0, 3.2], [0, 0, 0], [0, 1, 0]);
  const viewProj = multiplyMat4(proj, view);
  const model = multiplyMat4(
    translation(0, 0, -1.6),
    multiplyMat4(rotationY(0.5), multiplyMat4(rotationX(-0.3), scaling(1.6, 1.6, 1))),
  );

  execChecked(
    doc,
    node,
    cmdBuf()
      .viewport(0, 0, 640, 480)
      .disable(GL.DEPTH_TEST)
      .disable(GL.BLEND)
      .disable(GL.CULL_FACE)
      .depthMask(false)
      .activeTexture(GL.TEXTURE0)
      .bindTexture(GL.TEXTURE_2D, heightTex)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MIN_FILTER, GL.NEAREST)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MAG_FILTER, GL.NEAREST)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_S, GL.REPEAT)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_T, GL.REPEAT)
      .texImage2D(GL.TEXTURE_2D, 0, R8, 64, 64, heightmapData(64), {
        format: RED,
        type: GL.UNSIGNED_BYTE,
      })
      .activeTexture(GL.TEXTURE1)
      .bindTexture(GL.TEXTURE_2D, normalTex)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MIN_FILTER, GL.LINEAR)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MAG_FILTER, GL.LINEAR)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_S, GL.REPEAT)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_T, GL.REPEAT)
      .texImage2D(GL.TEXTURE_2D, 0, GL.RGBA8, 64, 64, normalMapFromHeight(64), {
        format: GL.RGBA,
        type: GL.UNSIGNED_BYTE,
      })
      .bindBuffer(GL.ARRAY_BUFFER, vbo)
      .bufferData(GL.ARRAY_BUFFER, plane.vertexBytes)
      .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, ibo)
      .bufferData(GL.ELEMENT_ARRAY_BUFFER, plane.indexBytes)
      .bindBuffer(GL.ARRAY_BUFFER, vbo)
      .enableVertexAttribArray(aPos)
      .enableVertexAttribArray(aUv)
      .useProgram(program)
      .uniformMatrix4fv(uViewProj, false, viewProj)
      .uniformMatrix4fv(uModel, false, model)
      .uniform1iv(uHeight, [0])
      .uniform1iv(uNormal, [1])
      .uniform3fv(uEye, [0, 0, 3.2])
      .uniform3fv(uLightDir, normalize3([0.5, 0.8, 0.7]))
      .uniform3fv(uBaseColor, [0.62, 0.42, 0.28])
      .uniform1fv(uHeightScale, [0.12])
      .uniform1fv(uLayers, [16.0])
      .finish(),
  );

  const cmds = cmdBuf()
    .bindFramebuffer(GL.FRAMEBUFFER, 0)
    .viewport(0, 0, 640, 480)
    .enable(GL.DEPTH_TEST)
    .depthFunc(GL.LESS)
    .depthMask(true)
    .disable(GL.BLEND)
    .disable(GL.CULL_FACE)
    .clearColor(0.03, 0.035, 0.05, 1)
    .clearDepth(1)
    .clear(GL.COLOR_BUFFER_BIT | GL.DEPTH_BUFFER_BIT)
    .activeTexture(GL.TEXTURE0)
    .bindTexture(GL.TEXTURE_2D, heightTex)
    .activeTexture(GL.TEXTURE1)
    .bindTexture(GL.TEXTURE_2D, normalTex)
    .useProgram(program)
    .bindBuffer(GL.ARRAY_BUFFER, vbo)
    .vertexAttribPointer(aPos, 3, GL.FLOAT, false, 20, 0)
    .vertexAttribPointer(aUv, 2, GL.FLOAT, false, 20, 12)
    .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, ibo)
    .drawElements(GL.TRIANGLES, plane.indexCount, GL.UNSIGNED_SHORT, 0)
    .finish();

  return glState("parallax-occlusion", doc, node, cmds, (d, n) => {
    const center = pixel(d, n, 320, 240);
    const bg = pixel(d, n, 5, 5);
    check(center.length === 4 && bg.length === 4, "parallax-occlusion readPixels");
    check(center[3] === 255 && bg[3] === 255, "parallax-occlusion alpha");
    check(!samePixel(center, bg), "parallax-occlusion did not draw");
  });
}

// -- webgl.morph-targets-skin -------------------------------------------------------------

const MORPH_VS = `#version 300 es
precision highp float;
precision highp int;
precision highp sampler2D;
layout(location = 0) in vec3 aPos;
layout(location = 1) in vec3 aNormal;
layout(location = 2) in vec3 aMorph0;
layout(location = 3) in vec3 aMorph1;
layout(location = 4) in vec3 aMorph2;
layout(location = 5) in vec3 aMorph3;
layout(location = 6) in vec4 aBoneIds;
layout(location = 7) in vec4 aWeights;
uniform sampler2D uBoneTexture;
uniform mat4 uMvp;
uniform mat4 uModel;
uniform vec4 uMorphWeights;
out vec3 vWorld;
out vec3 vNormal;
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
  vec3 pos = aPos + uMorphWeights.x * aMorph0 + uMorphWeights.y * aMorph1
           + uMorphWeights.z * aMorph2 + uMorphWeights.w * aMorph3;
  mat4 b0 = getBoneMatrix(aBoneIds.x);
  mat4 b1 = getBoneMatrix(aBoneIds.y);
  mat4 b2 = getBoneMatrix(aBoneIds.z);
  mat4 b3 = getBoneMatrix(aBoneIds.w);
  vec4 p = b0 * vec4(pos, 1.0) * aWeights.x
         + b1 * vec4(pos, 1.0) * aWeights.y
         + b2 * vec4(pos, 1.0) * aWeights.z
         + b3 * vec4(pos, 1.0) * aWeights.w;
  vec4 n = b0 * vec4(aNormal, 0.0) * aWeights.x
         + b1 * vec4(aNormal, 0.0) * aWeights.y
         + b2 * vec4(aNormal, 0.0) * aWeights.z
         + b3 * vec4(aNormal, 0.0) * aWeights.w;
  vec4 world = uModel * p;
  vWorld = world.xyz;
  vNormal = (uModel * vec4(n.xyz, 0.0)).xyz;
  gl_Position = uMvp * p;
}`;

const MORPH_FS = `#version 300 es
precision highp float;
in vec3 vWorld;
in vec3 vNormal;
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
  float spec = pow(max(dot(N, H), 0.0), 36.0);
  float rim = 1.0 - max(dot(N, V), 0.0);
  rim = rim * rim;
  vec3 col = uBaseColor * (0.2 + 0.8 * diff) + vec3(1.0, 0.95, 0.9) * spec * 0.7;
  col += vec3(0.25, 0.35, 0.55) * rim * 0.5;
  fragColor = vec4(col, 1.0);
}`;

function morphTargetsSkinState() {
  const { doc, node } = glDocument(640, 480, { webgl2: true });
  const program = glProgram(doc, node, MORPH_VS, MORPH_FS);
  const base = sphereGeometry(16, 16);
  const src = new Float32Array(
    base.vertexBytes.buffer,
    base.vertexBytes.byteOffset,
    base.vertexBytes.byteLength / 4,
  );
  const count = src.length / 6;
  const verts = new Float32Array(count * 26);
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
    const bulge = 0.12 * Math.sin(py * 6.0);
    const spike = Math.max(0, Math.sin(px * 6.0) * Math.sin(pz * 6.0));
    const o = i * 26;
    verts[o] = px;
    verts[o + 1] = py;
    verts[o + 2] = pz;
    verts[o + 3] = nx;
    verts[o + 4] = ny;
    verts[o + 5] = nz;
    verts[o + 6] = nx * bulge;
    verts[o + 7] = ny * bulge;
    verts[o + 8] = nz * bulge;
    verts[o + 9] = 0.16 * Math.sin(py * 3.0);
    verts[o + 10] = 0.1 * Math.cos(px * 3.0);
    verts[o + 11] = 0.05 * Math.sin(pz * 3.0);
    verts[o + 12] = -pz * 0.28 * Math.max(0, py + 0.25);
    verts[o + 13] = 0.0;
    verts[o + 14] = px * 0.28 * Math.max(0, py + 0.25);
    verts[o + 15] = nx * 0.22 * spike;
    verts[o + 16] = ny * 0.22 * spike;
    verts[o + 17] = nz * 0.22 * spike;
    verts[o + 18] = 0;
    verts[o + 19] = 1;
    verts[o + 20] = 2;
    verts[o + 21] = 3;
    verts[o + 22] = raw[0] / sum;
    verts[o + 23] = raw[1] / sum;
    verts[o + 24] = raw[2] / sum;
    verts[o + 25] = raw[3] / sum;
  }
  const vbo = glBuffer(doc, node);
  const ibo = glBuffer(doc, node);
  const boneTex = glCreateObj(doc, node, OBJ.TEXTURE, 0);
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
      const s = x * 4;
      boneData[dst] = boneMats[bone][s];
      boneData[dst + 1] = boneMats[bone][s + 1];
      boneData[dst + 2] = boneMats[bone][s + 2];
      boneData[dst + 3] = boneMats[bone][s + 3];
    }
  }

  const aPos = attribLocation(doc, node, program, "aPos");
  const aNormal = attribLocation(doc, node, program, "aNormal");
  const aMorph0 = attribLocation(doc, node, program, "aMorph0");
  const aMorph1 = attribLocation(doc, node, program, "aMorph1");
  const aMorph2 = attribLocation(doc, node, program, "aMorph2");
  const aMorph3 = attribLocation(doc, node, program, "aMorph3");
  const aBoneIds = attribLocation(doc, node, program, "aBoneIds");
  const aWeights = attribLocation(doc, node, program, "aWeights");
  const uBoneTexture = uniformLocation(doc, node, program, "uBoneTexture");
  const uMvp = uniformLocation(doc, node, program, "uMvp");
  const uModel = uniformLocation(doc, node, program, "uModel");
  const uMorphWeights = uniformLocation(doc, node, program, "uMorphWeights");
  const uEye = uniformLocation(doc, node, program, "uEye");
  const uLightPos = uniformLocation(doc, node, program, "uLightPos");
  const uBaseColor = uniformLocation(doc, node, program, "uBaseColor");

  const model = multiplyMat4(translation(0, 0, 0), scaling(1.05, 1.05, 1.05));
  const view = translation(0, 0, -2.8);
  const proj = perspective(Math.PI / 4, 640 / 480, 0.1, 100);
  const mvp = multiplyMat4(proj, multiplyMat4(view, model));

  execChecked(
    doc,
    node,
    cmdBuf()
      .viewport(0, 0, 640, 480)
      .disable(GL.DEPTH_TEST)
      .disable(GL.BLEND)
      .disable(GL.CULL_FACE)
      .depthMask(false)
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
      .bindBuffer(GL.ARRAY_BUFFER, vbo)
      .bufferData(GL.ARRAY_BUFFER, floatBytes(verts))
      .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, ibo)
      .bufferData(GL.ELEMENT_ARRAY_BUFFER, base.indexBytes)
      .bindBuffer(GL.ARRAY_BUFFER, vbo)
      .enableVertexAttribArray(aPos)
      .enableVertexAttribArray(aNormal)
      .enableVertexAttribArray(aMorph0)
      .enableVertexAttribArray(aMorph1)
      .enableVertexAttribArray(aMorph2)
      .enableVertexAttribArray(aMorph3)
      .enableVertexAttribArray(aBoneIds)
      .enableVertexAttribArray(aWeights)
      .useProgram(program)
      .uniform1iv(uBoneTexture, [0])
      .uniformMatrix4fv(uMvp, false, mvp)
      .uniformMatrix4fv(uModel, false, model)
      .uniform4fv(uMorphWeights, [0.6, 0.45, 0.4, 0.3])
      .uniform3fv(uEye, [0, 0, 2.8])
      .uniform3fv(uLightPos, [1.8, 2.2, 2.4])
      .uniform3fv(uBaseColor, [0.82, 0.42, 0.28])
      .finish(),
  );

  const cmds = cmdBuf()
    .bindFramebuffer(GL.FRAMEBUFFER, 0)
    .viewport(0, 0, 640, 480)
    .enable(GL.DEPTH_TEST)
    .depthFunc(GL.LESS)
    .depthMask(true)
    .disable(GL.BLEND)
    .disable(GL.CULL_FACE)
    .clearColor(0.025, 0.03, 0.05, 1)
    .clearDepth(1)
    .clear(GL.COLOR_BUFFER_BIT | GL.DEPTH_BUFFER_BIT)
    .activeTexture(GL.TEXTURE0)
    .bindTexture(GL.TEXTURE_2D, boneTex)
    .useProgram(program)
    .bindBuffer(GL.ARRAY_BUFFER, vbo)
    .vertexAttribPointer(aPos, 3, GL.FLOAT, false, 104, 0)
    .vertexAttribPointer(aNormal, 3, GL.FLOAT, false, 104, 12)
    .vertexAttribPointer(aMorph0, 3, GL.FLOAT, false, 104, 24)
    .vertexAttribPointer(aMorph1, 3, GL.FLOAT, false, 104, 36)
    .vertexAttribPointer(aMorph2, 3, GL.FLOAT, false, 104, 48)
    .vertexAttribPointer(aMorph3, 3, GL.FLOAT, false, 104, 60)
    .vertexAttribPointer(aBoneIds, 4, GL.FLOAT, false, 104, 72)
    .vertexAttribPointer(aWeights, 4, GL.FLOAT, false, 104, 88)
    .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, ibo)
    .drawElements(GL.TRIANGLES, base.indexCount, GL.UNSIGNED_SHORT, 0)
    .finish();

  return glState("morph-targets-skin", doc, node, cmds, (d, n) => {
    const center = pixel(d, n, 320, 240);
    const bg = pixel(d, n, 5, 5);
    check(center.length === 4 && bg.length === 4, "morph-targets-skin readPixels");
    check(center[3] === 255 && bg[3] === 255, "morph-targets-skin alpha");
    check(!samePixel(center, bg), "morph-targets-skin did not draw");
    check(sumRgb(center) > 40, `morph-targets-skin dark center ${center.join(",")}`);
  });
}

// -- webgl.toon-outline-2pass -------------------------------------------------------------

const TOON_OUTLINE_VS = `#version 300 es
precision highp float;
layout(location = 0) in vec3 aPos;
layout(location = 1) in vec3 aNormal;
uniform mat4 uMvp;
uniform float uOutlineWidth;
void main() {
  vec3 p = aPos + aNormal * uOutlineWidth;
  gl_Position = uMvp * vec4(p, 1.0);
}`;

const TOON_OUTLINE_FS = `#version 300 es
precision highp float;
out vec4 fragColor;
void main() {
  fragColor = vec4(0.02, 0.02, 0.04, 1.0);
}`;

const TOON_MAIN_VS = `#version 300 es
precision highp float;
layout(location = 0) in vec3 aPos;
layout(location = 1) in vec3 aNormal;
uniform mat4 uMvp;
uniform mat4 uModel;
uniform mat3 uNormalMat;
out vec3 vWorld;
out vec3 vNormal;
void main() {
  vec4 world = uModel * vec4(aPos, 1.0);
  vWorld = world.xyz;
  vNormal = uNormalMat * aNormal;
  gl_Position = uMvp * vec4(aPos, 1.0);
}`;

const TOON_MAIN_FS = `#version 300 es
precision highp float;
in vec3 vWorld;
in vec3 vNormal;
uniform vec3 uBaseColor;
uniform vec3 uRimColor;
uniform vec3 uLightDir;
uniform vec3 uEye;
out vec4 fragColor;
void main() {
  vec3 N = normalize(vNormal);
  vec3 L = normalize(uLightDir);
  vec3 V = normalize(uEye - vWorld);
  float ndl = max(dot(N, L), 0.0);
  float band = floor(ndl * 4.0 + 0.5) / 4.0;
  float ndv = max(dot(N, V), 0.0);
  float rim = smoothstep(0.55, 0.8, 1.0 - ndv);
  vec3 col = uBaseColor * (0.22 + 0.78 * band) + uRimColor * rim;
  fragColor = vec4(col, 1.0);
}`;

function toonOutline2passState() {
  const { doc, node } = glDocument(640, 480, { webgl2: true });
  const outlineProgram = glProgram(doc, node, TOON_OUTLINE_VS, TOON_OUTLINE_FS);
  const mainProgram = glProgram(doc, node, TOON_MAIN_VS, TOON_MAIN_FS);
  const sphere = sphereGeometry(20, 20);
  const vbo = glBuffer(doc, node);
  const ibo = glBuffer(doc, node);

  const oPos = attribLocation(doc, node, outlineProgram, "aPos");
  const oNormal = attribLocation(doc, node, outlineProgram, "aNormal");
  const oMvp = uniformLocation(doc, node, outlineProgram, "uMvp");
  const oWidth = uniformLocation(doc, node, outlineProgram, "uOutlineWidth");

  const mPos = attribLocation(doc, node, mainProgram, "aPos");
  const mNormal = attribLocation(doc, node, mainProgram, "aNormal");
  const mMvp = uniformLocation(doc, node, mainProgram, "uMvp");
  const mModel = uniformLocation(doc, node, mainProgram, "uModel");
  const mNormalMat = uniformLocation(doc, node, mainProgram, "uNormalMat");
  const mBase = uniformLocation(doc, node, mainProgram, "uBaseColor");
  const mRim = uniformLocation(doc, node, mainProgram, "uRimColor");
  const mLightDir = uniformLocation(doc, node, mainProgram, "uLightDir");
  const mEye = uniformLocation(doc, node, mainProgram, "uEye");

  const proj = perspective(Math.PI / 4, 640 / 480, 0.1, 100);
  const view = translation(0, 0, -3.2);
  const viewProj = multiplyMat4(proj, view);
  const eye = [0, 0, 3.2];
  const spheres = [
    {
      model: multiplyMat4(translation(-0.75, 0.05, 0.1), scaling(0.8, 0.8, 0.8)),
      base: [0.92, 0.38, 0.18],
      rim: [0.95, 0.85, 0.65],
    },
    {
      model: multiplyMat4(translation(0.85, -0.18, -0.3), scaling(0.55, 0.55, 0.55)),
      base: [0.22, 0.58, 0.88],
      rim: [0.75, 0.9, 1.0],
    },
  ];

  execChecked(
    doc,
    node,
    cmdBuf()
      .viewport(0, 0, 640, 480)
      .disable(GL.DEPTH_TEST)
      .disable(GL.BLEND)
      .disable(GL.CULL_FACE)
      .depthMask(false)
      .bindBuffer(GL.ARRAY_BUFFER, vbo)
      .bufferData(GL.ARRAY_BUFFER, sphere.vertexBytes)
      .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, ibo)
      .bufferData(GL.ELEMENT_ARRAY_BUFFER, sphere.indexBytes)
      .bindBuffer(GL.ARRAY_BUFFER, vbo)
      .enableVertexAttribArray(oPos)
      .enableVertexAttribArray(oNormal)
      .enableVertexAttribArray(mPos)
      .enableVertexAttribArray(mNormal)
      .useProgram(outlineProgram)
      .uniformMatrix4fv(oMvp, false, viewProj)
      .uniform1fv(oWidth, [0.045])
      .useProgram(mainProgram)
      .uniform3fv(mLightDir, normalize3([1.2, 1.8, 1.6]))
      .uniform3fv(mEye, eye)
      .finish(),
  );

  const cmds = cmdBuf()
    .bindFramebuffer(GL.FRAMEBUFFER, 0)
    .viewport(0, 0, 640, 480)
    .colorMask(true, true, true, true)
    .depthMask(true)
    .enable(GL.DEPTH_TEST)
    .depthFunc(GL.LESS)
    .disable(GL.BLEND)
    .clearColor(0.9, 0.88, 0.82, 1)
    .clearDepth(1)
    .clear(GL.COLOR_BUFFER_BIT | GL.DEPTH_BUFFER_BIT)
    // Pass 1: extruded outline hull with front faces culled.
    .enable(GL.CULL_FACE)
    .cullFace(GL.FRONT)
    .frontFace(GL.CW)
    .useProgram(outlineProgram)
    .bindBuffer(GL.ARRAY_BUFFER, vbo)
    .vertexAttribPointer(oPos, 3, GL.FLOAT, false, 24, 0)
    .vertexAttribPointer(oNormal, 3, GL.FLOAT, false, 24, 12)
    .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, ibo);
  for (let i = 0; i < spheres.length; i++) {
    const model = spheres[i].model;
    const mvp = multiplyMat4(proj, multiplyMat4(view, model));
    cmds
      .uniformMatrix4fv(oMvp, false, mvp)
      .drawElements(GL.TRIANGLES, sphere.indexCount, GL.UNSIGNED_SHORT, 0);
  }
  // Pass 2: cel-shaded front faces with quantized diffuse bands and rim light.
  cmds
    .cullFace(GL.BACK)
    .useProgram(mainProgram)
    .bindBuffer(GL.ARRAY_BUFFER, vbo)
    .vertexAttribPointer(mPos, 3, GL.FLOAT, false, 24, 0)
    .vertexAttribPointer(mNormal, 3, GL.FLOAT, false, 24, 12)
    .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, ibo);
  for (let i = 0; i < spheres.length; i++) {
    const { model, base, rim } = spheres[i];
    const mvp = multiplyMat4(proj, multiplyMat4(view, model));
    cmds
      .uniformMatrix4fv(mMvp, false, mvp)
      .uniformMatrix4fv(mModel, false, model)
      .uniformMatrix3fv(mNormalMat, false, normalMat3(model))
      .uniform3fv(mBase, base)
      .uniform3fv(mRim, rim)
      .drawElements(GL.TRIANGLES, sphere.indexCount, GL.UNSIGNED_SHORT, 0);
  }
  cmds.disable(GL.CULL_FACE);
  const finished = cmds.finish();

  return glState("toon-outline-2pass", doc, node, finished, (d, n) => {
    const center = pixel(d, n, 320, 240);
    const bg = pixel(d, n, 5, 5);
    check(center.length === 4 && bg.length === 4, "toon-outline-2pass readPixels");
    check(center[3] === 255 && bg[3] === 255, "toon-outline-2pass alpha");
    check(!samePixel(center, bg), "toon-outline-2pass did not draw");
  });
}

// -- webgl.env-refract-glass --------------------------------------------------------------

const GLASS_BACKDROP_VS = `#version 300 es
precision highp float;
layout(location = 0) in vec3 aPos;
layout(location = 1) in vec3 aNormal;
uniform mat4 uViewProj;
uniform mat4 uModel;
uniform mat3 uNormalMat;
out vec3 vWorld;
out vec3 vNormal;
void main() {
  vec4 world = uModel * vec4(aPos, 1.0);
  vWorld = world.xyz;
  vNormal = uNormalMat * aNormal;
  gl_Position = uViewProj * world;
}`;

const GLASS_BACKDROP_FS = `#version 300 es
precision highp float;
in vec3 vWorld;
in vec3 vNormal;
uniform vec3 uEye;
uniform vec3 uLightPos;
uniform vec3 uLightColor;
uniform vec3 uBaseColor;
out vec4 fragColor;
void main() {
  vec3 N = normalize(vNormal);
  vec3 L = normalize(uLightPos - vWorld);
  vec3 V = normalize(uEye - vWorld);
  vec3 H = normalize(L + V);
  float diff = max(dot(N, L), 0.0);
  float spec = pow(max(dot(N, H), 0.0), 32.0);
  vec3 col = uBaseColor * (0.2 + 0.8 * diff) + uLightColor * spec * 0.6;
  fragColor = vec4(pow(clamp(col, 0.0, 1.0), vec3(1.0 / 2.2)), 1.0);
}`;

const GLASS_VS = `#version 300 es
precision highp float;
layout(location = 0) in vec3 aPos;
layout(location = 1) in vec3 aNormal;
uniform mat4 uViewProj;
uniform mat4 uModel;
uniform mat3 uNormalMat;
out vec3 vWorld;
out vec3 vNormal;
void main() {
  vec4 world = uModel * vec4(aPos, 1.0);
  vWorld = world.xyz;
  vNormal = uNormalMat * aNormal;
  gl_Position = uViewProj * vec4(aPos, 1.0);
}`;

const GLASS_FS = `#version 300 es
precision highp float;
in vec3 vWorld;
in vec3 vNormal;
uniform samplerCube uEnv;
uniform vec3 uEye;
uniform vec3 uLightDir;
uniform float uIor;
out vec4 fragColor;
void main() {
  vec3 N = normalize(vNormal);
  vec3 V = normalize(uEye - vWorld);
  vec3 I = -V;
  float ndv = max(dot(N, V), 0.0);
  vec3 refrR = refract(I, N, 1.0 / (uIor - 0.06));
  vec3 refrG = refract(I, N, 1.0 / uIor);
  vec3 refrB = refract(I, N, 1.0 / (uIor + 0.06));
  vec3 refrCol = vec3(
    texture(uEnv, refrR).r,
    texture(uEnv, refrG).g,
    texture(uEnv, refrB).b
  );
  vec3 R = reflect(I, N);
  vec3 reflCol = texture(uEnv, R).rgb;
  float fresnel = 0.04 + 0.96 * pow(1.0 - ndv, 5.0);
  vec3 col = mix(refrCol * 1.15, reflCol, fresnel);
  vec3 L = normalize(uLightDir);
  vec3 H = normalize(L + V);
  float spec = pow(max(dot(N, H), 0.0), 72.0);
  col += vec3(1.0, 0.98, 0.94) * spec * 1.4;
  float alpha = clamp(0.42 + fresnel * 0.5 + spec, 0.0, 1.0);
  fragColor = vec4(col * alpha, alpha);
}`;

function envRefractGlassState() {
  const { doc, node } = glDocument(640, 480, { webgl2: true });
  const backdropProgram = glProgram(doc, node, GLASS_BACKDROP_VS, GLASS_BACKDROP_FS);
  const glassProgram = glProgram(doc, node, GLASS_VS, GLASS_FS);
  const floor = cubeGeometry();
  const sphere = sphereGeometry(16, 16);
  const glassSphere = sphereGeometry(24, 24);
  const floorVbo = glBuffer(doc, node);
  const floorIbo = glBuffer(doc, node);
  const sphereVbo = glBuffer(doc, node);
  const sphereIbo = glBuffer(doc, node);
  const glassVbo = glBuffer(doc, node);
  const glassIbo = glBuffer(doc, node);
  const envCube = glCreateObj(doc, node, OBJ.TEXTURE, 0);

  const bPos = attribLocation(doc, node, backdropProgram, "aPos");
  const bNormal = attribLocation(doc, node, backdropProgram, "aNormal");
  const bViewProj = uniformLocation(doc, node, backdropProgram, "uViewProj");
  const bModel = uniformLocation(doc, node, backdropProgram, "uModel");
  const bNormalMat = uniformLocation(doc, node, backdropProgram, "uNormalMat");
  const bEye = uniformLocation(doc, node, backdropProgram, "uEye");
  const bLightPos = uniformLocation(doc, node, backdropProgram, "uLightPos");
  const bLightColor = uniformLocation(doc, node, backdropProgram, "uLightColor");
  const bBase = uniformLocation(doc, node, backdropProgram, "uBaseColor");

  const gPos = attribLocation(doc, node, glassProgram, "aPos");
  const gNormal = attribLocation(doc, node, glassProgram, "aNormal");
  const gViewProj = uniformLocation(doc, node, glassProgram, "uViewProj");
  const gModel = uniformLocation(doc, node, glassProgram, "uModel");
  const gNormalMat = uniformLocation(doc, node, glassProgram, "uNormalMat");
  const gEnv = uniformLocation(doc, node, glassProgram, "uEnv");
  const gEye = uniformLocation(doc, node, glassProgram, "uEye");
  const gLightDir = uniformLocation(doc, node, glassProgram, "uLightDir");
  const gIor = uniformLocation(doc, node, glassProgram, "uIor");

  const proj = perspective(Math.PI / 4, 640 / 480, 0.1, 100);
  const view = lookAt([0, 1.0, 3.8], [0, -0.1, 0], [0, 1, 0]);
  const viewProj = multiplyMat4(proj, view);
  const eye = [0, 1.0, 3.8];
  const lightPos = [2.4, 3.2, 2.2];
  const floorModel = multiplyMat4(translation(0, -0.95, -1.0), scaling(5.0, 0.12, 6.0));
  const backdrop = [
    [floor, floorVbo, floorIbo, floorModel, [0.42, 0.45, 0.52]],
    [sphere, sphereVbo, sphereIbo, multiplyMat4(translation(-1.2, -0.1, -1.4), scaling(0.62, 0.62, 0.62)), [0.85, 0.38, 0.2]],
    [sphere, sphereVbo, sphereIbo, multiplyMat4(translation(1.15, 0.05, -1.6), scaling(0.55, 0.55, 0.55)), [0.25, 0.62, 0.85]],
  ];
  const glassModel = multiplyMat4(translation(0, 0.0, -0.2), scaling(0.85, 0.85, 0.85));
  const glassMvp = multiplyMat4(proj, multiplyMat4(view, glassModel));

  const setup = cmdBuf()
    .viewport(0, 0, 640, 480)
    .disable(GL.DEPTH_TEST)
    .disable(GL.BLEND)
    .disable(GL.CULL_FACE)
    .depthMask(false)
    .activeTexture(GL.TEXTURE0)
    .bindTexture(GL.TEXTURE_CUBE_MAP, envCube)
    .texParameteri(GL.TEXTURE_CUBE_MAP, GL.TEXTURE_MIN_FILTER, GL.LINEAR_MIPMAP_LINEAR)
    .texParameteri(GL.TEXTURE_CUBE_MAP, GL.TEXTURE_MAG_FILTER, GL.LINEAR)
    .texParameteri(GL.TEXTURE_CUBE_MAP, GL.TEXTURE_WRAP_S, GL.CLAMP_TO_EDGE)
    .texParameteri(GL.TEXTURE_CUBE_MAP, GL.TEXTURE_WRAP_T, GL.CLAMP_TO_EDGE);
  const faces = [
    GL.TEXTURE_CUBE_MAP_POSITIVE_X,
    GL.TEXTURE_CUBE_MAP_NEGATIVE_X,
    GL.TEXTURE_CUBE_MAP_POSITIVE_Y,
    GL.TEXTURE_CUBE_MAP_NEGATIVE_Y,
    GL.TEXTURE_CUBE_MAP_POSITIVE_Z,
    GL.TEXTURE_CUBE_MAP_NEGATIVE_Z,
  ];
  for (let f = 0; f < 6; f++) {
    setup.texImage2D(faces[f], 0, GL.RGBA8, 64, 64, envCubeFaceTexels(f, 64), {
      format: GL.RGBA,
      type: GL.UNSIGNED_BYTE,
    });
  }
  setup.generateMipmap(GL.TEXTURE_CUBE_MAP);
  execChecked(doc, node, setup.finish());
  execChecked(
    doc,
    node,
    cmdBuf()
      .bindFramebuffer(GL.FRAMEBUFFER, 0)
      .bindBuffer(GL.ARRAY_BUFFER, floorVbo)
      .bufferData(GL.ARRAY_BUFFER, floor.vertexBytes)
      .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, floorIbo)
      .bufferData(GL.ELEMENT_ARRAY_BUFFER, floor.indexBytes)
      .bindBuffer(GL.ARRAY_BUFFER, sphereVbo)
      .bufferData(GL.ARRAY_BUFFER, sphere.vertexBytes)
      .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, sphereIbo)
      .bufferData(GL.ELEMENT_ARRAY_BUFFER, sphere.indexBytes)
      .bindBuffer(GL.ARRAY_BUFFER, glassVbo)
      .bufferData(GL.ARRAY_BUFFER, glassSphere.vertexBytes)
      .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, glassIbo)
      .bufferData(GL.ELEMENT_ARRAY_BUFFER, glassSphere.indexBytes)
      .enableVertexAttribArray(bPos)
      .enableVertexAttribArray(bNormal)
      .enableVertexAttribArray(gPos)
      .enableVertexAttribArray(gNormal)
      .useProgram(backdropProgram)
      .uniformMatrix4fv(bViewProj, false, viewProj)
      .uniform3fv(bEye, eye)
      .uniform3fv(bLightPos, lightPos)
      .uniform3fv(bLightColor, [0.95, 0.92, 0.85])
      .useProgram(glassProgram)
      .uniformMatrix4fv(gViewProj, false, glassMvp)
      .uniformMatrix4fv(gModel, false, glassModel)
      .uniformMatrix3fv(gNormalMat, false, normalMat3(glassModel))
      .uniform1iv(gEnv, [0])
      .uniform3fv(gEye, eye)
      .uniform3fv(gLightDir, normalize3([1.2, 2.2, 1.6]))
      .uniform1fv(gIor, [1.5])
      .finish(),
  );

  const cmds = cmdBuf()
    // Lit backdrop.
    .bindFramebuffer(GL.FRAMEBUFFER, 0)
    .viewport(0, 0, 640, 480)
    .colorMask(true, true, true, true)
    .depthMask(true)
    .enable(GL.DEPTH_TEST)
    .depthFunc(GL.LESS)
    .disable(GL.BLEND)
    .disable(GL.CULL_FACE)
    .clearColor(0.04, 0.055, 0.09, 1)
    .clearDepth(1)
    .clear(GL.COLOR_BUFFER_BIT | GL.DEPTH_BUFFER_BIT)
    .useProgram(backdropProgram);
  for (let i = 0; i < backdrop.length; i++) {
    const [geom, vbo, ibo, model, color] = backdrop[i];
    cmds
      .bindBuffer(GL.ARRAY_BUFFER, vbo)
      .vertexAttribPointer(bPos, 3, GL.FLOAT, false, geom.stride, 0)
      .vertexAttribPointer(bNormal, 3, GL.FLOAT, false, geom.stride, 12)
      .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, ibo)
      .uniformMatrix4fv(bModel, false, model)
      .uniformMatrix3fv(bNormalMat, false, normalMat3(model))
      .uniform3fv(bBase, color)
      .drawElements(GL.TRIANGLES, geom.indexCount, GL.UNSIGNED_SHORT, 0);
  }
  cmds
    // Refractive glass with premultiplied alpha blending over the backdrop.
    .enable(GL.BLEND)
    .blendFunc(GL.ONE, GL.ONE_MINUS_SRC_ALPHA)
    .blendEquation(GL.FUNC_ADD)
    .depthMask(false)
    .enable(GL.CULL_FACE)
    .cullFace(GL.BACK)
    .frontFace(GL.CW)
    .activeTexture(GL.TEXTURE0)
    .bindTexture(GL.TEXTURE_CUBE_MAP, envCube)
    .useProgram(glassProgram)
    .bindBuffer(GL.ARRAY_BUFFER, glassVbo)
    .vertexAttribPointer(gPos, 3, GL.FLOAT, false, 24, 0)
    .vertexAttribPointer(gNormal, 3, GL.FLOAT, false, 24, 12)
    .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, glassIbo)
    .drawElements(GL.TRIANGLES, glassSphere.indexCount, GL.UNSIGNED_SHORT, 0)
    .disable(GL.CULL_FACE)
    .disable(GL.BLEND);
  const finished = cmds.finish();

  return glState("env-refract-glass", doc, node, finished, (d, n) => {
    const center = pixel(d, n, 320, 240);
    const bg = pixel(d, n, 5, 5);
    check(center.length === 4 && bg.length === 4, "env-refract-glass readPixels");
    check(center[3] === 255 && bg[3] === 255, "env-refract-glass alpha");
    check(!samePixel(center, bg), "env-refract-glass did not draw");
  });
}

/** Creates the twelve 3D/PBR/post-processing/shadow WebGL corpus cases.
 * @returns {object[]} */
export function createCorpus3dWebglCases() {
  const entries = [
    { name: "webgl.gltf-cubeuv-pbr", setup: gltfCubeuvPbrState },
    { name: "webgl.clearcoat-sheen-pbr", setup: clearcoatSheenPbrState },
    { name: "webgl.ssao-depth-read", setup: ssaoDepthReadState },
    { name: "webgl.fxaa-tonemap", setup: fxaaTonemapState },
    { name: "webgl.ssr-raymarch", setup: ssrRaymarchState },
    { name: "webgl.csm-3cascade-shadow", setup: csm3CascadeShadowState },
    { name: "webgl.point-light-cubeshadow", setup: pointLightCubeshadowState },
    { name: "webgl.deferred-spotlights", setup: deferredSpotlightsState },
    { name: "webgl.parallax-occlusion", setup: parallaxOcclusionState },
    { name: "webgl.morph-targets-skin", setup: morphTargetsSkinState },
    { name: "webgl.toon-outline-2pass", setup: toonOutline2passState },
    { name: "webgl.env-refract-glass", setup: envRefractGlassState },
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

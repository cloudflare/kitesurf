// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import * as core from "./core.js";

function check(ok, message) {
  if (!ok) throw new Error(message);
}

const GL = {
  ARRAY_BUFFER: 0x8892,
  ELEMENT_ARRAY_BUFFER: 0x8893,
  FLOAT: 0x1406,
  UNSIGNED_SHORT: 0x1403,
  UNSIGNED_BYTE: 0x1401,
  RGBA: 0x1908,
  TRIANGLES: 0x0004,
  DEPTH_TEST: 0x0b71,
  LESS: 0x0201,
  VERTEX_SHADER: 0x8b31,
  FRAGMENT_SHADER: 0x8b30,
  COMPILE_STATUS: 0x8b81,
  LINK_STATUS: 0x8b82,
  COLOR_BUFFER_BIT: 0x0000_4000,
  DEPTH_BUFFER_BIT: 0x0000_0100,
  TEXTURE_2D: 0x0de1,
  TEXTURE0: 0x84c0,
  TEXTURE_MIN_FILTER: 0x2801,
  TEXTURE_MAG_FILTER: 0x2800,
  TEXTURE_WRAP_S: 0x2802,
  TEXTURE_WRAP_T: 0x2803,
  LINEAR: 0x2601,
  CLAMP_TO_EDGE: 0x812f,
  FRAMEBUFFER: 0x8d40,
  COLOR_ATTACHMENT0: 0x8ce0,
};

const CMD = {
  ENABLE: 1,
  DISABLE: 2,
  VIEWPORT: 3,
  DEPTH_MASK: 6,
  DEPTH_FUNC: 7,
  CLEAR_COLOR: 9,
  CLEAR_DEPTH: 10,
  CLEAR: 12,
  BIND_BUFFER: 28,
  BUFFER_DATA: 29,
  ENABLE_VERTEX_ATTRIB_ARRAY: 35,
  VERTEX_ATTRIB_POINTER: 37,
  VERTEX_ATTRIB_DIVISOR: 39,
  USE_PROGRAM: 41,
  UNIFORM1FV: 43,
  UNIFORM2FV: 44,
  UNIFORM3FV: 45,
  UNIFORM1IV: 47,
  UNIFORM_MATRIX3FV: 52,
  UNIFORM_MATRIX4FV: 53,
  ACTIVE_TEXTURE: 54,
  BIND_TEXTURE: 55,
  TEX_PARAMETERI: 56,
  TEX_IMAGE_2D: 58,
  BIND_FRAMEBUFFER: 64,
  FRAMEBUFFER_TEXTURE_2D: 65,
  DRAW_ARRAYS: 72,
  DRAW_ELEMENTS: 73,
  DRAW_ELEMENTS_INSTANCED: 75,
};

function cmdBuf() {
  let bytes = new Uint8Array(4096);
  let view = new DataView(bytes.buffer);
  let len = 0;

  function reserve(extra) {
    const needed = len + extra;
    if (needed <= bytes.length) return;
    let capacity = bytes.length;
    while (capacity < needed) capacity *= 2;
    const next = new Uint8Array(capacity);
    next.set(bytes.subarray(0, len));
    bytes = next;
    view = new DataView(next.buffer);
  }

  const buf = {
    u8(value) {
      reserve(1);
      bytes[len++] = value & 0xff;
      return buf;
    },

    u32(value) {
      reserve(4);
      view.setUint32(len, value >>> 0, true);
      len += 4;
      return buf;
    },

    i32(value) {
      reserve(4);
      view.setInt32(len, value | 0, true);
      len += 4;
      return buf;
    },

    f32(value) {
      reserve(4);
      view.setFloat32(len, value, true);
      len += 4;
      return buf;
    },

    blob(data) {
      buf.u32(data.length);
      reserve(data.length);
      bytes.set(data, len);
      len += data.length;
      return buf;
    },

    f32s(values) {
      buf.u32(values.length);
      for (const value of values) buf.f32(value);
      return buf;
    },

    enable(cap) {
      return buf.u8(CMD.ENABLE).u32(cap);
    },

    disable(cap) {
      return buf.u8(CMD.DISABLE).u32(cap);
    },

    viewport(x, y, width, height) {
      return buf.u8(CMD.VIEWPORT).i32(x).i32(y).i32(width).i32(height);
    },

    depthMask(flag) {
      return buf.u8(CMD.DEPTH_MASK).u8(flag ? 1 : 0);
    },

    depthFunc(func) {
      return buf.u8(CMD.DEPTH_FUNC).u32(func);
    },

    clearColor(red, green, blue, alpha) {
      return buf.u8(CMD.CLEAR_COLOR).f32(red).f32(green).f32(blue).f32(alpha);
    },

    clearDepth(depth) {
      return buf.u8(CMD.CLEAR_DEPTH).f32(depth);
    },

    clear(mask) {
      return buf.u8(CMD.CLEAR).u32(mask);
    },

    bindBuffer(target, id) {
      return buf.u8(CMD.BIND_BUFFER).u32(target).u32(id);
    },

    bufferData(target, data) {
      return buf.u8(CMD.BUFFER_DATA).u32(target).blob(data);
    },

    enableVertexAttribArray(location) {
      return buf.u8(CMD.ENABLE_VERTEX_ATTRIB_ARRAY).u32(location);
    },

    vertexAttribPointer(location, size, ty, normalized, stride, offset) {
      return buf
        .u8(CMD.VERTEX_ATTRIB_POINTER)
        .u32(location)
        .i32(size)
        .u32(ty)
        .u8(normalized ? 1 : 0)
        .i32(stride)
        .u32(offset);
    },

    vertexAttribDivisor(location, divisor) {
      return buf.u8(CMD.VERTEX_ATTRIB_DIVISOR).u32(location).u32(divisor);
    },

    useProgram(program) {
      return buf.u8(CMD.USE_PROGRAM).u32(program);
    },

    uniform1fv(location, values) {
      return buf.u8(CMD.UNIFORM1FV).i32(location).f32s(values);
    },

    uniform2fv(location, values) {
      return buf.u8(CMD.UNIFORM2FV).i32(location).f32s(values);
    },

    uniform3fv(location, values) {
      return buf.u8(CMD.UNIFORM3FV).i32(location).f32s(values);
    },

    uniform1iv(location, values) {
      buf.u8(CMD.UNIFORM1IV).i32(location).u32(values.length);
      for (const value of values) buf.i32(value);
      return buf;
    },

    uniformMatrix3fv(location, transpose, values) {
      return buf
        .u8(CMD.UNIFORM_MATRIX3FV)
        .i32(location)
        .u8(transpose ? 1 : 0)
        .f32s(values);
    },

    uniformMatrix4fv(location, transpose, values) {
      return buf
        .u8(CMD.UNIFORM_MATRIX4FV)
        .i32(location)
        .u8(transpose ? 1 : 0)
        .f32s(values);
    },

    activeTexture(unit) {
      return buf.u8(CMD.ACTIVE_TEXTURE).u32(unit);
    },

    bindTexture(target, id) {
      return buf.u8(CMD.BIND_TEXTURE).u32(target).u32(id);
    },

    texParameteri(target, pname, param) {
      return buf.u8(CMD.TEX_PARAMETERI).u32(target).u32(pname).i32(param);
    },

    texImage2D(target, level, internalFormat, width, height, data) {
      buf
        .u8(CMD.TEX_IMAGE_2D)
        .u32(target)
        .i32(level)
        .u32(internalFormat)
        .i32(width)
        .i32(height)
        .u32(internalFormat)
        .u32(GL.UNSIGNED_BYTE)
        .u8(data ? 1 : 0);
      if (data) buf.blob(data);
      return buf;
    },

    bindFramebuffer(target, id) {
      return buf.u8(CMD.BIND_FRAMEBUFFER).u32(target).u32(id);
    },

    framebufferTexture2D(target, attachment, texTarget, texture, level) {
      return buf
        .u8(CMD.FRAMEBUFFER_TEXTURE_2D)
        .u32(target)
        .u32(attachment)
        .u32(texTarget)
        .u32(texture)
        .i32(level);
    },

    drawArrays(mode, first, count) {
      return buf.u8(CMD.DRAW_ARRAYS).u32(mode).i32(first).i32(count);
    },

    drawElements(mode, count, ty, offset) {
      return buf.u8(CMD.DRAW_ELEMENTS).u32(mode).i32(count).u32(ty).u32(offset);
    },

    drawElementsInstanced(mode, count, ty, offset, instances) {
      return buf
        .u8(CMD.DRAW_ELEMENTS_INSTANCED)
        .u32(mode)
        .i32(count)
        .u32(ty)
        .u32(offset)
        .i32(instances);
    },

    finish() {
      return bytes.slice(0, len);
    },
  };
  return buf;
}

const GL_HTML =
  "<!doctype html><style>html,body{margin:0}canvas{display:block;width:800px;height:600px}</style>" +
  '<canvas id="gl" width="800" height="600"></canvas>';

const IDENTITY3 = [1, 0, 0, 0, 1, 0, 0, 0, 1];

function glDocument(width, height, webgl2 = false) {
  const doc = new core.DomHandle(GL_HTML, "https://example.test/");
  const node = doc.querySelector("#gl");
  check(node > 0, "webgl canvas not found");
  doc.resolveLayout();
  check(
    doc.webglCreate(node, width, height, webgl2, true, true, false, true, false),
    "webglCreate",
  );
  return { doc, node };
}

function glProgram(doc, node, vsSource, fsSource) {
  const compile = (type, source) => {
    const id = doc.webglCreateObject(node, 2, type);
    check(id > 0, "createShader");
    doc.webglShaderSource(node, id, source);
    doc.webglCompileShader(node, id);
    check(doc.webglGetShaderParameter(node, id, GL.COMPILE_STATUS) === 1, "shader compile");
    return id;
  };
  const vs = compile(GL.VERTEX_SHADER, vsSource);
  const fs = compile(GL.FRAGMENT_SHADER, fsSource);
  const program = doc.webglCreateObject(node, 3, 0);
  check(program > 0, "createProgram");
  doc.webglAttachShader(node, program, vs);
  doc.webglAttachShader(node, program, fs);
  doc.webglLinkProgram(node, program);
  check(doc.webglGetProgramParameter(node, program, GL.LINK_STATUS) === 1, "program link");
  return program;
}

function glBuffer(doc, node) {
  const id = doc.webglCreateObject(node, 1, 0);
  check(id > 0, "createBuffer");
  return id;
}

function attribLocation(doc, node, program, name) {
  const location = doc.webglGetAttribLocation(node, program, name);
  check(location >= 0, `missing attribute ${name}`);
  return location;
}

function uniformLocation(doc, node, program, name) {
  const location = doc.webglGetUniformLocation(node, program, name);
  check(location >= 0, `missing uniform ${name}`);
  return location;
}

function execChecked(doc, node, bytes) {
  const rc = doc.webglExec(node, bytes);
  check(rc === 0, `webglExec failed (${rc})`);
}

function floatBytes(values) {
  const typed = new Float32Array(values);
  return new Uint8Array(typed.buffer, typed.byteOffset, typed.byteLength);
}

function multiplyMat4(a, b) {
  const out = new Float32Array(16);
  for (let col = 0; col < 4; col++) {
    for (let row = 0; row < 4; row++) {
      let sum = 0;
      for (let k = 0; k < 4; k++) sum += a[k * 4 + row] * b[col * 4 + k];
      out[col * 4 + row] = sum;
    }
  }
  return out;
}

function perspective(fovY, aspect, near, far) {
  const f = 1 / Math.tan(fovY / 2);
  return new Float32Array([
    f / aspect,
    0,
    0,
    0,
    0,
    f,
    0,
    0,
    0,
    0,
    (far + near) / (near - far),
    -1,
    0,
    0,
    (2 * far * near) / (near - far),
    0,
  ]);
}

function sphereGeometry(stacks, slices) {
  const verts = new Float32Array((stacks + 1) * (slices + 1) * 6);
  let v = 0;
  for (let i = 0; i <= stacks; i++) {
    const phi = (Math.PI * i) / stacks;
    const y = Math.cos(phi);
    const r = Math.sin(phi);
    for (let j = 0; j <= slices; j++) {
      const theta = (2 * Math.PI * j) / slices;
      const x = r * Math.cos(theta);
      const z = r * Math.sin(theta);
      verts[v++] = x;
      verts[v++] = y;
      verts[v++] = z;
      verts[v++] = x;
      verts[v++] = y;
      verts[v++] = z;
    }
  }
  const indices = new Uint16Array(stacks * slices * 6);
  let k = 0;
  for (let i = 0; i < stacks; i++) {
    for (let j = 0; j < slices; j++) {
      const a = i * (slices + 1) + j;
      const b = a + slices + 1;
      const c = a + 1;
      const d = b + 1;
      indices[k++] = a;
      indices[k++] = b;
      indices[k++] = c;
      indices[k++] = c;
      indices[k++] = b;
      indices[k++] = d;
    }
  }
  return {
    vertexBytes: new Uint8Array(verts.buffer, verts.byteOffset, verts.byteLength),
    indexBytes: new Uint8Array(indices.buffer, indices.byteOffset, indices.byteLength),
    indexCount: indices.length,
  };
}

function cubeGeometry() {
  const faces = [
    {
      n: [1, 0, 0],
      v: [
        [0.5, -0.5, -0.5],
        [0.5, 0.5, -0.5],
        [0.5, 0.5, 0.5],
        [0.5, -0.5, 0.5],
      ],
    },
    {
      n: [-1, 0, 0],
      v: [
        [-0.5, -0.5, 0.5],
        [-0.5, 0.5, 0.5],
        [-0.5, 0.5, -0.5],
        [-0.5, -0.5, -0.5],
      ],
    },
    {
      n: [0, 1, 0],
      v: [
        [-0.5, 0.5, 0.5],
        [-0.5, 0.5, -0.5],
        [0.5, 0.5, -0.5],
        [0.5, 0.5, 0.5],
      ],
    },
    {
      n: [0, -1, 0],
      v: [
        [-0.5, -0.5, -0.5],
        [-0.5, -0.5, 0.5],
        [0.5, -0.5, 0.5],
        [0.5, -0.5, -0.5],
      ],
    },
    {
      n: [0, 0, 1],
      v: [
        [0.5, -0.5, 0.5],
        [0.5, 0.5, 0.5],
        [-0.5, 0.5, 0.5],
        [-0.5, -0.5, 0.5],
      ],
    },
    {
      n: [0, 0, -1],
      v: [
        [-0.5, -0.5, -0.5],
        [-0.5, 0.5, -0.5],
        [0.5, 0.5, -0.5],
        [0.5, -0.5, -0.5],
      ],
    },
  ];
  const verts = new Float32Array(faces.length * 4 * 6);
  const indices = new Uint16Array(faces.length * 6);
  let v = 0;
  let k = 0;
  for (let f = 0; f < faces.length; f++) {
    const { n, v: corners } = faces[f];
    for (const corner of corners) {
      verts[v++] = corner[0];
      verts[v++] = corner[1];
      verts[v++] = corner[2];
      verts[v++] = n[0];
      verts[v++] = n[1];
      verts[v++] = n[2];
    }
    const base = f * 4;
    indices[k++] = base;
    indices[k++] = base + 1;
    indices[k++] = base + 2;
    indices[k++] = base;
    indices[k++] = base + 2;
    indices[k++] = base + 3;
  }
  return {
    vertexBytes: new Uint8Array(verts.buffer, verts.byteOffset, verts.byteLength),
    indexBytes: new Uint8Array(indices.buffer, indices.byteOffset, indices.byteLength),
    indexCount: indices.length,
  };
}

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
  const { doc, node } = glDocument(800, 600, true);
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
}

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import * as core from "./core.js";

/** @returns {void} */
export function check(ok, message) {
  if (!ok) throw new Error(message);
}

export const GL = {
  ARRAY_BUFFER: 0x8892,
  ELEMENT_ARRAY_BUFFER: 0x8893,
  UNIFORM_BUFFER: 0x8a11,
  FLOAT: 0x1406,
  HALF_FLOAT: 0x140b,
  UNSIGNED_SHORT: 0x1403,
  UNSIGNED_BYTE: 0x1401,
  UNSIGNED_INT: 0x1405,
  RGBA: 0x1908,
  DEPTH_COMPONENT: 0x1902,
  RGBA8: 0x8058,
  SRGB8_ALPHA8: 0x8c43,
  RGBA16F: 0x881a,
  UNPACK_FLIP_Y_WEBGL: 0x9240,
  DEPTH_COMPONENT16: 0x81a5,
  DEPTH_COMPONENT24: 0x81a6,
  POINTS: 0x0000,
  LINES: 0x0001,
  TRIANGLES: 0x0004,
  BLEND: 0x0be2,
  DEPTH_TEST: 0x0b71,
  STENCIL_TEST: 0x0b90,
  SCISSOR_TEST: 0x0c11,
  POLYGON_OFFSET_FILL: 0x8037,
  CULL_FACE: 0x0b44,
  SRC_ALPHA: 0x0302,
  ONE_MINUS_SRC_ALPHA: 0x0303,
  ONE: 1,
  ZERO: 0,
  FUNC_ADD: 0x8006,
  LESS: 0x0201,
  EQUAL: 0x0202,
  LEQUAL: 0x0203,
  ALWAYS: 0x0207,
  KEEP: 0x1e00,
  REPLACE: 0x1e01,
  BACK: 0x0405,
  FRONT: 0x0404,
  CCW: 0x0901,
  CW: 0x0900,
  COLOR_BUFFER_BIT: 0x0000_4000,
  DEPTH_BUFFER_BIT: 0x0000_0100,
  STENCIL_BUFFER_BIT: 0x0000_0400,
  VERTEX_SHADER: 0x8b31,
  FRAGMENT_SHADER: 0x8b30,
  COMPILE_STATUS: 0x8b81,
  LINK_STATUS: 0x8b82,
  TEXTURE_2D: 0x0de1,
  TEXTURE_3D: 0x806f,
  TEXTURE_2D_ARRAY: 0x8c1a,
  TEXTURE_CUBE_MAP: 0x8513,
  TEXTURE_CUBE_MAP_POSITIVE_X: 0x8515,
  TEXTURE_CUBE_MAP_NEGATIVE_X: 0x8516,
  TEXTURE_CUBE_MAP_POSITIVE_Y: 0x8517,
  TEXTURE_CUBE_MAP_NEGATIVE_Y: 0x8518,
  TEXTURE_CUBE_MAP_POSITIVE_Z: 0x8519,
  TEXTURE_CUBE_MAP_NEGATIVE_Z: 0x851a,
  TEXTURE0: 0x84c0,
  TEXTURE1: 0x84c1,
  TEXTURE2: 0x84c2,
  TEXTURE_MIN_FILTER: 0x2801,
  TEXTURE_MAG_FILTER: 0x2800,
  TEXTURE_WRAP_S: 0x2802,
  TEXTURE_WRAP_T: 0x2803,
  TEXTURE_WRAP_R: 0x8072,
  NEAREST: 0x2600,
  LINEAR: 0x2601,
  LINEAR_MIPMAP_LINEAR: 0x2703,
  REPEAT: 0x2901,
  CLAMP_TO_EDGE: 0x812f,
  MIRRORED_REPEAT: 0x8370,
  TEXTURE_COMPARE_MODE: 0x884c,
  TEXTURE_COMPARE_FUNC: 0x884d,
  COMPARE_REF_TO_TEXTURE: 0x884e,
  FRAMEBUFFER: 0x8d40,
  READ_FRAMEBUFFER: 0x8ca8,
  DRAW_FRAMEBUFFER: 0x8ca9,
  RENDERBUFFER: 0x8d41,
  COLOR_ATTACHMENT0: 0x8ce0,
  COLOR_ATTACHMENT1: 0x8ce1,
  COLOR_ATTACHMENT2: 0x8ce2,
  DEPTH_ATTACHMENT: 0x8d00,
  FRAMEBUFFER_COMPLETE: 0x8cd5,
};

export const OBJ = {
  BUFFER: 1,
  SHADER: 2,
  PROGRAM: 3,
  TEXTURE: 4,
  FRAMEBUFFER: 5,
  RENDERBUFFER: 6,
  VERTEX_ARRAY: 7,
  SAMPLER: 8,
};

export const CMD = {
  ENABLE: 1,
  DISABLE: 2,
  VIEWPORT: 3,
  SCISSOR: 4,
  COLOR_MASK: 5,
  DEPTH_MASK: 6,
  DEPTH_FUNC: 7,
  CLEAR_COLOR: 9,
  CLEAR_DEPTH: 10,
  CLEAR_STENCIL: 11,
  CLEAR: 12,
  BLEND_FUNC: 13,
  BLEND_EQUATION: 15,
  STENCIL_FUNC: 18,
  STENCIL_OP: 20,
  STENCIL_MASK: 22,
  CULL_FACE: 24,
  FRONT_FACE: 25,
  POLYGON_OFFSET: 26,
  BIND_BUFFER: 28,
  BUFFER_DATA: 29,
  BUFFER_SUB_DATA: 31,
  BIND_BUFFER_BASE: 32,
  BIND_BUFFER_RANGE: 33,
  BIND_VERTEX_ARRAY: 34,
  ENABLE_VERTEX_ATTRIB_ARRAY: 35,
  VERTEX_ATTRIB_POINTER: 37,
  VERTEX_ATTRIB_DIVISOR: 39,
  USE_PROGRAM: 41,
  UNIFORM_BLOCK_BINDING: 42,
  UNIFORM1FV: 43,
  UNIFORM2FV: 44,
  UNIFORM3FV: 45,
  UNIFORM4FV: 46,
  UNIFORM1IV: 47,
  UNIFORM_MATRIX3FV: 52,
  UNIFORM_MATRIX4FV: 53,
  ACTIVE_TEXTURE: 54,
  BIND_TEXTURE: 55,
  TEX_PARAMETERI: 56,
  PIXEL_STOREI: 57,
  TEX_IMAGE_2D: 58,
  TEX_SUB_IMAGE_2D: 59,
  GENERATE_MIPMAP: 61,
  BIND_FRAMEBUFFER: 64,
  FRAMEBUFFER_TEXTURE_2D: 65,
  FRAMEBUFFER_RENDERBUFFER: 66,
  DRAW_BUFFERS: 67,
  BIND_RENDERBUFFER: 69,
  RENDERBUFFER_STORAGE: 70,
  BLIT_FRAMEBUFFER: 71,
  DRAW_ARRAYS: 72,
  DRAW_ELEMENTS: 73,
  DRAW_ARRAYS_INSTANCED: 74,
  DRAW_ELEMENTS_INSTANCED: 75,
  TEX_IMAGE_3D: 79,
};

/** @returns {object} */
export function cmdBuf() {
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

    scissor(x, y, width, height) {
      return buf.u8(CMD.SCISSOR).i32(x).i32(y).i32(width).i32(height);
    },

    colorMask(red, green, blue, alpha) {
      const mask = (red ? 1 : 0) | (green ? 2 : 0) | (blue ? 4 : 0) | (alpha ? 8 : 0);
      return buf.u8(CMD.COLOR_MASK).u8(mask);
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

    clearStencil(value) {
      return buf.u8(CMD.CLEAR_STENCIL).i32(value);
    },

    clear(mask) {
      return buf.u8(CMD.CLEAR).u32(mask);
    },

    blendFunc(sfactor, dfactor) {
      return buf.u8(CMD.BLEND_FUNC).u32(sfactor).u32(dfactor);
    },

    blendEquation(mode) {
      return buf.u8(CMD.BLEND_EQUATION).u32(mode);
    },

    stencilFunc(func, refValue, mask) {
      return buf.u8(CMD.STENCIL_FUNC).u32(func).i32(refValue).u32(mask);
    },

    stencilOp(fail, zfail, zpass) {
      return buf.u8(CMD.STENCIL_OP).u32(fail).u32(zfail).u32(zpass);
    },

    stencilMask(mask) {
      return buf.u8(CMD.STENCIL_MASK).u32(mask);
    },

    cullFace(mode) {
      return buf.u8(CMD.CULL_FACE).u32(mode);
    },

    frontFace(mode) {
      return buf.u8(CMD.FRONT_FACE).u32(mode);
    },

    polygonOffset(factor, units) {
      return buf.u8(CMD.POLYGON_OFFSET).f32(factor).f32(units);
    },

    bindBuffer(target, id) {
      return buf.u8(CMD.BIND_BUFFER).u32(target).u32(id);
    },

    bufferData(target, data) {
      return buf.u8(CMD.BUFFER_DATA).u32(target).blob(data);
    },

    bufferSubData(target, offset, data) {
      return buf.u8(CMD.BUFFER_SUB_DATA).u32(target).u32(offset).blob(data);
    },

    bindBufferBase(target, index, id) {
      return buf.u8(CMD.BIND_BUFFER_BASE).u32(target).u32(index).u32(id);
    },

    bindBufferRange(target, index, id, offset, size) {
      return buf.u8(CMD.BIND_BUFFER_RANGE).u32(target).u32(index).u32(id).u32(offset).u32(size);
    },

    bindVertexArray(id) {
      return buf.u8(CMD.BIND_VERTEX_ARRAY).u32(id);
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

    uniformBlockBinding(program, block, binding) {
      return buf.u8(CMD.UNIFORM_BLOCK_BINDING).u32(program).u32(block).u32(binding);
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

    uniform4fv(location, values) {
      return buf.u8(CMD.UNIFORM4FV).i32(location).f32s(values);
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

    pixelStorei(pname, param) {
      return buf.u8(CMD.PIXEL_STOREI).u32(pname).i32(param);
    },

    texImage2D(target, level, internalFormat, width, height, data, opts = {}) {
      const format = opts.format ?? internalFormat;
      const ty = opts.type ?? GL.UNSIGNED_BYTE;
      buf
        .u8(CMD.TEX_IMAGE_2D)
        .u32(target)
        .i32(level)
        .u32(internalFormat)
        .i32(width)
        .i32(height)
        .u32(format)
        .u32(ty)
        .u8(data ? 1 : 0);
      if (data) buf.blob(data);
      return buf;
    },

    texSubImage2D(target, level, rect, data, opts = {}) {
      const format = opts.format ?? GL.RGBA;
      const ty = opts.type ?? GL.UNSIGNED_BYTE;
      return buf
        .u8(CMD.TEX_SUB_IMAGE_2D)
        .u32(target)
        .i32(level)
        .i32(rect[0])
        .i32(rect[1])
        .i32(rect[2])
        .i32(rect[3])
        .u32(format)
        .u32(ty)
        .blob(data);
    },

    generateMipmap(target) {
      return buf.u8(CMD.GENERATE_MIPMAP).u32(target);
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

    framebufferRenderbuffer(target, attachment, renderbufferTarget, renderbuffer) {
      return buf
        .u8(CMD.FRAMEBUFFER_RENDERBUFFER)
        .u32(target)
        .u32(attachment)
        .u32(renderbufferTarget)
        .u32(renderbuffer);
    },

    drawBuffers(buffers) {
      buf.u8(CMD.DRAW_BUFFERS).u32(buffers.length);
      for (const buffer of buffers) buf.u32(buffer);
      return buf;
    },

    bindRenderbuffer(target, id) {
      return buf.u8(CMD.BIND_RENDERBUFFER).u32(target).u32(id);
    },

    renderbufferStorage(target, internalFormat, width, height) {
      return buf
        .u8(CMD.RENDERBUFFER_STORAGE)
        .u32(target)
        .u32(internalFormat)
        .i32(width)
        .i32(height);
    },

    blitFramebuffer(srcRect, dstRect, mask, filter) {
      return buf
        .u8(CMD.BLIT_FRAMEBUFFER)
        .i32(srcRect[0])
        .i32(srcRect[1])
        .i32(srcRect[2])
        .i32(srcRect[3])
        .i32(dstRect[0])
        .i32(dstRect[1])
        .i32(dstRect[2])
        .i32(dstRect[3])
        .u32(mask)
        .u32(filter);
    },

    drawArrays(mode, first, count) {
      return buf.u8(CMD.DRAW_ARRAYS).u32(mode).i32(first).i32(count);
    },

    drawElements(mode, count, ty, offset) {
      return buf.u8(CMD.DRAW_ELEMENTS).u32(mode).i32(count).u32(ty).u32(offset);
    },

    drawArraysInstanced(mode, first, count, instances) {
      return buf.u8(CMD.DRAW_ARRAYS_INSTANCED).u32(mode).i32(first).i32(count).i32(instances);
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

    texImage3D(target, level, internalFormat, dims, data, opts = {}) {
      const format = opts.format ?? internalFormat;
      const ty = opts.type ?? GL.UNSIGNED_BYTE;
      buf
        .u8(CMD.TEX_IMAGE_3D)
        .u32(target)
        .i32(level)
        .u32(internalFormat)
        .i32(dims[0])
        .i32(dims[1])
        .i32(dims[2])
        .u32(format)
        .u32(ty)
        .u8(data ? 1 : 0);
      if (data) buf.blob(data);
      return buf;
    },

    finish() {
      return bytes.slice(0, len);
    },
  };
  return buf;
}

export const IDENTITY3 = [1, 0, 0, 0, 1, 0, 0, 0, 1];

/** @returns {{ doc: object, node: number }} */
export function glDocument(width, height, opts = {}) {
  const { webgl2 = false, stencil = false } = opts;
  const html =
    `<!doctype html><style>html,body{margin:0}` +
    `canvas{display:block;width:${width}px;height:${height}px}</style>` +
    `<canvas id="gl" width="${width}" height="${height}"></canvas>`;
  const doc = new core.DomHandle(html, "https://example.test/");
  const node = doc.querySelector("#gl");
  check(node > 0, "webgl canvas not found");
  doc.resolveLayout();
  check(
    doc.webglCreate(node, width, height, webgl2, true, true, stencil, true, false),
    "webglCreate",
  );
  if (webgl2) {
    doc.webglEnableExtension(node, "EXT_color_buffer_float");
    doc.webglEnableExtension(node, "OES_texture_float_linear");
  }
  return { doc, node };
}

/** @returns {number} */
export function glCreateObj(doc, node, kind, extra = 0) {
  const id = doc.webglCreateObject(node, kind, extra);
  check(id > 0, `create object kind ${kind}`);
  return id;
}

/** @returns {number} */
export function glProgram(doc, node, vsSource, fsSource) {
  const compile = (type, source) => {
    const id = glCreateObj(doc, node, OBJ.SHADER, type);
    doc.webglShaderSource(node, id, source);
    doc.webglCompileShader(node, id);
    const log = doc.webglGetShaderInfoLog(node, id);
    check(doc.webglGetShaderParameter(node, id, GL.COMPILE_STATUS) === 1, `shader compile: ${log}`);
    return id;
  };
  const vs = compile(GL.VERTEX_SHADER, vsSource);
  const fs = compile(GL.FRAGMENT_SHADER, fsSource);
  const program = glCreateObj(doc, node, OBJ.PROGRAM, 0);
  doc.webglAttachShader(node, program, vs);
  doc.webglAttachShader(node, program, fs);
  doc.webglLinkProgram(node, program);
  const log = doc.webglGetProgramInfoLog(node, program);
  check(doc.webglGetProgramParameter(node, program, GL.LINK_STATUS) === 1, `program link: ${log}`);
  return program;
}

/** @returns {number} */
export function glBuffer(doc, node) {
  return glCreateObj(doc, node, OBJ.BUFFER, 0);
}

/** @returns {number} */
export function attribLocation(doc, node, program, name) {
  const location = doc.webglGetAttribLocation(node, program, name);
  check(location >= 0, `missing attribute ${name}`);
  return location;
}

/** @returns {number} */
export function uniformLocation(doc, node, program, name) {
  const location = doc.webglGetUniformLocation(node, program, name);
  check(location >= 0, `missing uniform ${name}`);
  return location;
}

/** @returns {void} */
export function execChecked(doc, node, bytes) {
  const rc = doc.webglExec(node, bytes);
  check(rc === 0, `webglExec failed (${rc})`);
}

/** @returns {Uint8Array} */
export function floatBytes(values) {
  const typed = new Float32Array(values);
  return new Uint8Array(typed.buffer, typed.byteOffset, typed.byteLength);
}

/** @returns {Uint8Array} */
export function u16Bytes(values) {
  const typed = new Uint16Array(values);
  return new Uint8Array(typed.buffer, typed.byteOffset, typed.byteLength);
}

/** @returns {Float32Array} */
export function multiplyMat4(a, b) {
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

/** @returns {Float32Array} */
export function perspective(fovY, aspect, near, far) {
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

/** @returns {Float32Array} */
export function translation(x, y, z) {
  return new Float32Array([1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, x, y, z, 1]);
}

/** @returns {Float32Array} */
export function rotationX(angle) {
  const c = Math.cos(angle);
  const s = Math.sin(angle);
  return new Float32Array([1, 0, 0, 0, 0, c, s, 0, 0, -s, c, 0, 0, 0, 0, 1]);
}

/** @returns {Float32Array} */
export function rotationY(angle) {
  const c = Math.cos(angle);
  const s = Math.sin(angle);
  return new Float32Array([c, 0, -s, 0, 0, 1, 0, 0, s, 0, c, 0, 0, 0, 0, 1]);
}

/** @returns {Float32Array} */
export function normalMat3(m) {
  const a00 = m[0];
  const a10 = m[1];
  const a20 = m[2];
  const a01 = m[4];
  const a11 = m[5];
  const a21 = m[6];
  const a02 = m[8];
  const a12 = m[9];
  const a22 = m[10];
  const c00 = a11 * a22 - a12 * a21;
  const c01 = -(a10 * a22 - a12 * a20);
  const c02 = a10 * a21 - a11 * a20;
  const c10 = -(a01 * a22 - a02 * a21);
  const c11 = a00 * a22 - a02 * a20;
  const c12 = -(a00 * a21 - a01 * a20);
  const c20 = a01 * a12 - a02 * a11;
  const c21 = -(a00 * a12 - a02 * a10);
  const c22 = a00 * a11 - a01 * a10;
  const det = a00 * c00 + a01 * c01 + a02 * c02;
  const inv = det === 0 ? 0 : 1 / det;
  return new Float32Array([
    c00 * inv,
    c10 * inv,
    c20 * inv,
    c01 * inv,
    c11 * inv,
    c21 * inv,
    c02 * inv,
    c12 * inv,
    c22 * inv,
  ]);
}

/** @returns {object} */
export function sphereGeometry(stacks, slices, opts = {}) {
  const withUv = opts.uv === true;
  const strideFloats = withUv ? 8 : 6;
  const verts = new Float32Array((stacks + 1) * (slices + 1) * strideFloats);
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
      if (withUv) {
        verts[v++] = j / slices;
        verts[v++] = i / stacks;
      }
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
    stride: strideFloats * 4,
    vertexFloats: strideFloats,
  };
}

/** @returns {object} */
export function cubeGeometry(opts = {}) {
  const withUv = opts.uv === true;
  const strideFloats = withUv ? 8 : 6;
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
  const verts = new Float32Array(faces.length * 4 * strideFloats);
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
      if (withUv) {
        if (n[0] !== 0) {
          verts[v++] = corner[2] + 0.5;
          verts[v++] = corner[1] + 0.5;
        } else if (n[1] !== 0) {
          verts[v++] = corner[0] + 0.5;
          verts[v++] = corner[2] + 0.5;
        } else {
          verts[v++] = corner[0] + 0.5;
          verts[v++] = corner[1] + 0.5;
        }
      }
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
    stride: strideFloats * 4,
    vertexFloats: strideFloats,
  };
}

/** @returns {object} */
export function torusGeometry(majorSegments, minorSegments, majorRadius = 0.7, minorRadius = 0.35) {
  const cols = minorSegments + 1;
  const verts = new Float32Array((majorSegments + 1) * cols * 11);
  let v = 0;
  for (let i = 0; i <= majorSegments; i++) {
    const u = (2 * Math.PI * i) / majorSegments;
    const cu = Math.cos(u);
    const su = Math.sin(u);
    for (let j = 0; j <= minorSegments; j++) {
      const w = (2 * Math.PI * j) / minorSegments;
      const cw = Math.cos(w);
      const sw = Math.sin(w);
      const ring = majorRadius + minorRadius * cw;
      const x = ring * cu;
      const y = ring * su;
      const z = minorRadius * sw;
      const nx = cw * cu;
      const ny = cw * su;
      const nz = sw;
      verts[v++] = x;
      verts[v++] = y;
      verts[v++] = z;
      verts[v++] = nx;
      verts[v++] = ny;
      verts[v++] = nz;
      verts[v++] = -su;
      verts[v++] = cu;
      verts[v++] = 0;
      verts[v++] = i / majorSegments;
      verts[v++] = j / minorSegments;
    }
  }
  const indices = new Uint16Array(majorSegments * minorSegments * 6);
  let k = 0;
  for (let i = 0; i < majorSegments; i++) {
    for (let j = 0; j < minorSegments; j++) {
      const a = i * cols + j;
      const b = a + cols;
      const c = a + 1;
      const d = b + 1;
      indices[k++] = a;
      indices[k++] = b;
      indices[k++] = c;
      indices[k++] = b;
      indices[k++] = d;
      indices[k++] = c;
    }
  }
  return {
    vertexBytes: new Uint8Array(verts.buffer, verts.byteOffset, verts.byteLength),
    indexBytes: new Uint8Array(indices.buffer, indices.byteOffset, indices.byteLength),
    indexCount: indices.length,
    stride: 44,
    vertexFloats: 11,
  };
}

/** @returns {object} */
export function planeGridGeometry(cols, rows) {
  const verts = new Float32Array((cols + 1) * (rows + 1) * 5);
  let v = 0;
  for (let iy = 0; iy <= rows; iy++) {
    const y = (iy / rows) * 2 - 1;
    for (let ix = 0; ix <= cols; ix++) {
      const x = (ix / cols) * 2 - 1;
      verts[v++] = x;
      verts[v++] = y;
      verts[v++] = 0;
      verts[v++] = ix / cols;
      verts[v++] = iy / rows;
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
    stride: 20,
    vertexFloats: 5,
  };
}

/** @returns {Uint8Array} */
export function checkerTexels(
  width,
  height = width,
  cell = 16,
  colorA = [230, 60, 30, 255],
  colorB = [20, 180, 220, 255],
) {
  const texels = new Uint8Array(width * height * 4);
  for (let y = 0; y < height; y++) {
    const cy = Math.floor(y / cell);
    for (let x = 0; x < width; x++) {
      const cx = Math.floor(x / cell);
      const color = (cx + cy) % 2 === 0 ? colorA : colorB;
      const o = (y * width + x) * 4;
      texels[o] = color[0];
      texels[o + 1] = color[1];
      texels[o + 2] = color[2];
      texels[o + 3] = color[3] ?? 255;
    }
  }
  return texels;
}

/** @returns {Uint8Array} */
export function normalMapTexels(size) {
  const texels = new Uint8Array(size * size * 4);
  for (let y = 0; y < size; y++) {
    for (let x = 0; x < size; x++) {
      const nx = 0.45 * Math.sin((x / size) * Math.PI * 8);
      const ny = 0.45 * Math.cos((y / size) * Math.PI * 8);
      const nz = Math.sqrt(Math.max(0, 1 - nx * nx - ny * ny));
      const o = (y * size + x) * 4;
      texels[o] = Math.round((nx * 0.5 + 0.5) * 255);
      texels[o + 1] = Math.round((ny * 0.5 + 0.5) * 255);
      texels[o + 2] = Math.round((nz * 0.5 + 0.5) * 255);
      texels[o + 3] = 255;
    }
  }
  return texels;
}

/** @returns {Uint8Array} */
export function cubeFaceTexels(size, color = [255, 255, 255, 255]) {
  const texels = new Uint8Array(size * size * 4);
  for (let i = 0; i < size * size; i++) {
    const o = i * 4;
    texels[o] = color[0];
    texels[o + 1] = color[1];
    texels[o + 2] = color[2];
    texels[o + 3] = color[3] ?? 255;
  }
  return texels;
}

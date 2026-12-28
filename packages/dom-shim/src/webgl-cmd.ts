// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Growable binary encoder for the wasm GL command buffer. Every method writes one `CmdOp` byte
// followed by the little-endian scalars and length-prefixed slices that `packages/webgl` decodes,
// so a batch is one `webglExec` call instead of one wasm call per GL entry point. Pixel and
// uniform payloads are copied straight from typed-array bytes: no per-element JavaScript loops.

/** The opcode byte of one command, matching the decoder's `CmdOp`. */
export const WEBGL_CMD_OP = {
  ENABLE: 1,
  DISABLE: 2,
  VIEWPORT: 3,
  SCISSOR: 4,
  COLOR_MASK: 5,
  DEPTH_MASK: 6,
  DEPTH_FUNC: 7,
  DEPTH_RANGE: 8,
  CLEAR_COLOR: 9,
  CLEAR_DEPTH: 10,
  CLEAR_STENCIL: 11,
  CLEAR: 12,
  BLEND_FUNC: 13,
  BLEND_FUNC_SEPARATE: 14,
  BLEND_EQUATION: 15,
  BLEND_EQUATION_SEPARATE: 16,
  BLEND_COLOR: 17,
  STENCIL_FUNC: 18,
  STENCIL_FUNC_SEPARATE: 19,
  STENCIL_OP: 20,
  STENCIL_OP_SEPARATE: 21,
  STENCIL_MASK: 22,
  STENCIL_MASK_SEPARATE: 23,
  CULL_FACE: 24,
  FRONT_FACE: 25,
  POLYGON_OFFSET: 26,
  LINE_WIDTH: 27,
  BIND_BUFFER: 28,
  BUFFER_DATA: 29,
  BUFFER_DATA_ZEROED: 30,
  BUFFER_SUB_DATA: 31,
  BIND_BUFFER_BASE: 32,
  BIND_BUFFER_RANGE: 33,
  BIND_VERTEX_ARRAY: 34,
  ENABLE_VERTEX_ATTRIB_ARRAY: 35,
  DISABLE_VERTEX_ATTRIB_ARRAY: 36,
  VERTEX_ATTRIB_POINTER: 37,
  VERTEX_ATTRIB_I_POINTER: 38,
  VERTEX_ATTRIB_DIVISOR: 39,
  VERTEX_ATTRIB_4F: 40,
  USE_PROGRAM: 41,
  UNIFORM_BLOCK_BINDING: 42,
  UNIFORM1FV: 43,
  UNIFORM2FV: 44,
  UNIFORM3FV: 45,
  UNIFORM4FV: 46,
  UNIFORM1IV: 47,
  UNIFORM2IV: 48,
  UNIFORM3IV: 49,
  UNIFORM4IV: 50,
  UNIFORM_MATRIX2FV: 51,
  UNIFORM_MATRIX3FV: 52,
  UNIFORM_MATRIX4FV: 53,
  ACTIVE_TEXTURE: 54,
  BIND_TEXTURE: 55,
  TEX_PARAMETERI: 56,
  PIXEL_STOREI: 57,
  TEX_IMAGE_2D: 58,
  TEX_SUB_IMAGE_2D: 59,
  TEX_STORAGE_2D: 60,
  GENERATE_MIPMAP: 61,
  BIND_SAMPLER: 62,
  SAMPLER_PARAMETERI: 63,
  BIND_FRAMEBUFFER: 64,
  FRAMEBUFFER_TEXTURE_2D: 65,
  FRAMEBUFFER_RENDERBUFFER: 66,
  DRAW_BUFFERS: 67,
  READ_BUFFER: 68,
  BIND_RENDERBUFFER: 69,
  RENDERBUFFER_STORAGE: 70,
  BLIT_FRAMEBUFFER: 71,
  DRAW_ARRAYS: 72,
  DRAW_ELEMENTS: 73,
  DRAW_ARRAYS_INSTANCED: 74,
  DRAW_ELEMENTS_INSTANCED: 75,
  COPY_BUFFER_SUB_DATA: 76,
  CLEAR_BUFFERFV: 77,
  COPY_TEX_SUB_IMAGE_2D: 78,
  TEX_IMAGE_3D: 79,
  TEX_SUB_IMAGE_3D: 80,
  TEX_STORAGE_3D: 81,
  FRAMEBUFFER_TEXTURE_LAYER: 82,
  RENDERBUFFER_STORAGE_MULTISAMPLE: 83,
  INVALIDATE_FRAMEBUFFER: 84,
  BIND_TRANSFORM_FEEDBACK: 85,
  BEGIN_TRANSFORM_FEEDBACK: 86,
  END_TRANSFORM_FEEDBACK: 87,
  PAUSE_TRANSFORM_FEEDBACK: 88,
  RESUME_TRANSFORM_FEEDBACK: 89,
  SAMPLE_COVERAGE: 90,
  COMPRESSED_TEX_IMAGE_2D: 91,
  COMPRESSED_TEX_SUB_IMAGE_2D: 92,
  COMPRESSED_TEX_IMAGE_3D: 93,
  COMPRESSED_TEX_SUB_IMAGE_3D: 94,
} as const;

/** Flush threshold: a batch never grows past this, so one frame's commands stay bounded. */
export const WEBGL_CMD_MAX_BATCH_BYTES = 4 * 1024 * 1024;

/** A fresh command buffer starts at this capacity and shrinks back to it when idle. */
export const WEBGL_CMD_INITIAL_BYTES = 4096;

/** A flush encoding fewer bytes than this counts as a small (idle) flush. */
export const WEBGL_CMD_SHRINK_THRESHOLD = 256 * 1024;

/** The largest backing buffer kept alive across consecutive large uploads. */
export const WEBGL_CMD_RETAIN_LIMIT = 8 * 1024 * 1024;

/** Consecutive small flushes after which a retained large buffer shrinks back. */
export const WEBGL_CMD_IDLE_SHRINK_FLUSHES = 8;

/** Upper bound on a fixed-size command, so the flush check reserves its whole header. */
const FIXED_COMMAND_MAX_BYTES = 64;

/** Payload room reserved before a Boa copy, so the common small upload never reserves twice. */
const BOA_PAYLOAD_SLACK = 64;

/** Uniform payloads up to this many elements write element by element; larger ones copy bytes. */
const UNIFORM_DIRECT_MAX_ELEMENTS = 64;

const EMPTY_FLOATS = new Float32Array(0);
const EMPTY_INTS = new Int32Array(0);

/** More elements than any uniform holds. A multiple of every vector and matrix size. */
const MAX_LIST_ELEMENTS = 144 * 1024;

/**
 * Whole elements to copy for a page-supplied length, which can be fractional or far larger than
 * its data. Elements past the longest uniform are ignored anyway, so they are not copied; the
 * remainder is kept, because a length that does not divide by the vector size is an error.
 */
export function elementCount(length: number): number {
  if (!(length > 0)) return 0;
  const whole = Math.min(Math.floor(length), Number.MAX_SAFE_INTEGER);
  if (whole <= MAX_LIST_ELEMENTS) return whole;
  return MAX_LIST_ELEMENTS + (whole % 144);
}

/** The element type a Boa copy accepts, as `DomHandle.webglCopyBoaBuffer` numbers them. */
export const WEBGL_BOA_COPY_KIND = {
  BYTES: 0,
  FLOAT32: 1,
  INT32: 2,
  UINT32: 3,
} as const;

/**
 * Copies a Boa typed array's elements into `dst` at `dstByteOffset`: the byte count on success,
 * -1 when `value` is not a matching Boa view, and `-(needed + 2)` when `dst` has no room.
 */
export type BoaPayloadCopy = (
  value: unknown,
  expectedKind: number,
  elemOffset: number,
  elemCount: number,
  dst: Uint8Array,
  dstByteOffset: number,
) => number;

/** The raw little-endian bytes of a typed-array view, for a bulk copy. */
export function viewBytes(view: ArrayBufferView): Uint8Array {
  return new Uint8Array(view.buffer, view.byteOffset, view.byteLength);
}

/** The element size of a view, so `srcOffset`/`srcLength` can be converted to bytes. */
export function viewElementBytes(view: ArrayBufferView): number {
  const per = (view as { BYTES_PER_ELEMENT?: unknown }).BYTES_PER_ELEMENT;
  return typeof per === "number" && per > 0 ? per : 1;
}

/**
 * The byte range of `view` that WebGL 2's `srcOffset`/`srcLength` arguments select. Both are
 * counted in elements of the view, and an omitted `srcLength` runs to the end of the view.
 */
export function viewSpan(
  view: ArrayBufferView,
  srcOffset?: number,
  srcLength?: number,
): Uint8Array {
  const per = viewElementBytes(view);
  const offset = Math.max(0, Math.trunc(Number(srcOffset) || 0)) * per;
  const available = Math.max(0, view.byteLength - offset);
  const wanted =
    srcLength === undefined ? available : Math.max(0, Math.trunc(Number(srcLength) || 0)) * per;
  return new Uint8Array(view.buffer, view.byteOffset + offset, Math.min(available, wanted));
}

/** A scratch typed array for plain JavaScript arrays, which have no bytes to copy. */
function floatsOf(values: ArrayLike<number>, scratch: Float32Array): Float32Array {
  if (values instanceof Float32Array) return values;
  const out =
    values.length <= scratch.length
      ? scratch.subarray(0, values.length)
      : new Float32Array(values.length);
  for (let i = 0; i < values.length; i++) out[i] = values[i];
  return out;
}

function intsOf(values: ArrayLike<number>, scratch: Int32Array): Int32Array {
  if (values instanceof Int32Array) return values;
  const out =
    values.length <= scratch.length
      ? scratch.subarray(0, values.length)
      : new Int32Array(values.length);
  for (let i = 0; i < values.length; i++) out[i] = values[i];
  return out;
}

function uintsOf(values: ArrayLike<number>, scratch: Uint32Array): Uint32Array {
  if (values instanceof Uint32Array) return values;
  const out =
    values.length <= scratch.length
      ? scratch.subarray(0, values.length)
      : new Uint32Array(values.length);
  for (let i = 0; i < values.length; i++) out[i] = values[i];
  return out;
}

/** One append-only command buffer; `flush` hands the bytes to the context's wasm sink. */
export class WebGlCmdBuf {
  #bytes: Uint8Array;
  #view: DataView;
  #len = 0;
  #idleFlushes = 0;
  #sink: (bytes: Uint8Array) => void;
  #floats = new Float32Array(64);
  #ints = new Int32Array(64);
  #uints = new Uint32Array(64);

  constructor(sink: (bytes: Uint8Array) => void) {
    this.#bytes = new Uint8Array(WEBGL_CMD_INITIAL_BYTES);
    this.#view = new DataView(this.#bytes.buffer);
    this.#sink = sink;
  }

  /** Bytes encoded since the last flush. */
  get length(): number {
    return this.#len;
  }

  /** Allocated byte capacity; shrinks after the buffer goes idle. */
  get capacity(): number {
    return this.#bytes.byteLength;
  }

  /** Drops the encoded commands without running them. */
  reset(): void {
    this.#len = 0;
  }

  /** Hands every encoded command to the sink and empties the buffer. */
  flush(): void {
    if (this.#len === 0) return;
    const flushed = this.#len;
    const chunk = this.#bytes.subarray(0, flushed);
    this.#len = 0;
    this.#sink(chunk);
    if (this.#bytes.byteLength > WEBGL_CMD_RETAIN_LIMIT) {
      this.#shrink();
      return;
    }
    if (this.#bytes.byteLength <= WEBGL_CMD_SHRINK_THRESHOLD) {
      this.#idleFlushes = 0;
      return;
    }
    if (flushed >= WEBGL_CMD_SHRINK_THRESHOLD) {
      this.#idleFlushes = 0;
      return;
    }
    this.#idleFlushes += 1;
    if (this.#idleFlushes >= WEBGL_CMD_IDLE_SHRINK_FLUSHES) this.#shrink();
  }

  #shrink(): void {
    this.#bytes = new Uint8Array(WEBGL_CMD_INITIAL_BYTES);
    this.#view = new DataView(this.#bytes.buffer);
    this.#idleFlushes = 0;
  }

  #grow(needed: number): void {
    let nextPow2 = this.#bytes.length;
    while (nextPow2 < needed) nextPow2 *= 2;
    const next = new Uint8Array(Math.max(nextPow2, needed));
    next.set(this.#bytes.subarray(0, this.#len));
    this.#bytes = next;
    this.#view = new DataView(next.buffer);
  }

  #reserve(size: number): void {
    const needed = this.#len + size;
    if (needed <= this.#bytes.length) return;
    this.#grow(needed);
  }

  // Starts one command: flush earlier commands before any byte is written when this command
  // would cross the cap, then make room for the whole command without a mid-command flush.
  #beginCommand(totalBytes: number): void {
    if (this.#len > 0 && this.#len + totalBytes > WEBGL_CMD_MAX_BATCH_BYTES) this.flush();
    const needed = this.#len + totalBytes;
    if (needed > this.#bytes.length) this.#grow(needed);
  }

  #op(op: number, begun = false): void {
    if (!begun) this.#beginCommand(FIXED_COMMAND_MAX_BYTES);
    this.#bytes[this.#len++] = op;
  }

  #u8(value: number): void {
    this.#reserve(1);
    this.#bytes[this.#len++] = value & 0xff;
  }

  #u32(value: number): void {
    this.#reserve(4);
    this.#view.setUint32(this.#len, value >>> 0, true);
    this.#len += 4;
  }

  #i32(value: number): void {
    this.#reserve(4);
    this.#view.setInt32(this.#len, value | 0, true);
    this.#len += 4;
  }

  #f32(value: number): void {
    this.#reserve(4);
    this.#view.setFloat32(this.#len, value, true);
    this.#len += 4;
  }

  #raw(bytes: Uint8Array): void {
    if (bytes.length === 0) return;
    this.#reserve(bytes.length);
    this.#bytes.set(bytes, this.#len);
    this.#len += bytes.length;
  }

  #blob(bytes: Uint8Array): void {
    this.#u32(bytes.length);
    this.#raw(bytes);
  }

  // Copies a Boa argument into the payload slot at `#len + headerBytes`. The header follows,
  // because its length field is the exact byte count the copy reports.
  #copyBoaPayload(
    copy: BoaPayloadCopy,
    value: unknown,
    expectedKind: number,
    elemOffset: number,
    elemCount: number,
    headerBytes: number,
  ): number {
    this.#beginCommand(headerBytes + BOA_PAYLOAD_SLACK);
    let copied = copy(
      value,
      expectedKind,
      elemOffset,
      elemCount,
      this.#bytes,
      this.#len + headerBytes,
    );
    if (copied === -1) return -1;
    if (copied <= -2) {
      const needed = -(copied + 2);
      this.#beginCommand(headerBytes + needed);
      copied = copy(
        value,
        expectedKind,
        elemOffset,
        elemCount,
        this.#bytes,
        this.#len + headerBytes,
      );
    }
    return copied < 0 ? -1 : copied;
  }

  #floatList(bytes: Uint8Array, count: number): void {
    this.#u32(count);
    this.#raw(bytes);
  }

  #intList(bytes: Uint8Array, count: number): void {
    this.#u32(count);
    this.#raw(bytes);
  }

  #uintList(bytes: Uint8Array, count: number): void {
    this.#u32(count);
    this.#raw(bytes);
  }

  enable(cap: number): void {
    this.#op(WEBGL_CMD_OP.ENABLE);
    this.#u32(cap);
  }

  disable(cap: number): void {
    this.#op(WEBGL_CMD_OP.DISABLE);
    this.#u32(cap);
  }

  viewport(x: number, y: number, width: number, height: number): void {
    this.#op(WEBGL_CMD_OP.VIEWPORT);
    this.#i32(x);
    this.#i32(y);
    this.#i32(width);
    this.#i32(height);
  }

  scissor(x: number, y: number, width: number, height: number): void {
    this.#op(WEBGL_CMD_OP.SCISSOR);
    this.#i32(x);
    this.#i32(y);
    this.#i32(width);
    this.#i32(height);
  }

  colorMask(red: boolean, green: boolean, blue: boolean, alpha: boolean): void {
    this.#op(WEBGL_CMD_OP.COLOR_MASK);
    this.#u8((red ? 1 : 0) | (green ? 2 : 0) | (blue ? 4 : 0) | (alpha ? 8 : 0));
  }

  depthMask(flag: boolean): void {
    this.#op(WEBGL_CMD_OP.DEPTH_MASK);
    this.#u8(flag ? 1 : 0);
  }

  depthFunc(func: number): void {
    this.#op(WEBGL_CMD_OP.DEPTH_FUNC);
    this.#u32(func);
  }

  depthRange(near: number, far: number): void {
    this.#op(WEBGL_CMD_OP.DEPTH_RANGE);
    this.#f32(near);
    this.#f32(far);
  }

  clearColor(red: number, green: number, blue: number, alpha: number): void {
    this.#op(WEBGL_CMD_OP.CLEAR_COLOR);
    this.#f32(red);
    this.#f32(green);
    this.#f32(blue);
    this.#f32(alpha);
  }

  clearDepth(depth: number): void {
    this.#op(WEBGL_CMD_OP.CLEAR_DEPTH);
    this.#f32(depth);
  }

  clearStencil(value: number): void {
    this.#op(WEBGL_CMD_OP.CLEAR_STENCIL);
    this.#i32(value);
  }

  clear(mask: number): void {
    this.#op(WEBGL_CMD_OP.CLEAR);
    this.#u32(mask);
  }

  blendFunc(sfactor: number, dfactor: number): void {
    this.#op(WEBGL_CMD_OP.BLEND_FUNC);
    this.#u32(sfactor);
    this.#u32(dfactor);
  }

  blendFuncSeparate(srcRgb: number, dstRgb: number, srcAlpha: number, dstAlpha: number): void {
    this.#op(WEBGL_CMD_OP.BLEND_FUNC_SEPARATE);
    this.#u32(srcRgb);
    this.#u32(dstRgb);
    this.#u32(srcAlpha);
    this.#u32(dstAlpha);
  }

  blendEquation(mode: number): void {
    this.#op(WEBGL_CMD_OP.BLEND_EQUATION);
    this.#u32(mode);
  }

  blendEquationSeparate(rgb: number, alpha: number): void {
    this.#op(WEBGL_CMD_OP.BLEND_EQUATION_SEPARATE);
    this.#u32(rgb);
    this.#u32(alpha);
  }

  blendColor(red: number, green: number, blue: number, alpha: number): void {
    this.#op(WEBGL_CMD_OP.BLEND_COLOR);
    this.#f32(red);
    this.#f32(green);
    this.#f32(blue);
    this.#f32(alpha);
  }

  stencilFunc(func: number, refValue: number, mask: number): void {
    this.#op(WEBGL_CMD_OP.STENCIL_FUNC);
    this.#u32(func);
    this.#i32(refValue);
    this.#u32(mask);
  }

  stencilFuncSeparate(face: number, func: number, refValue: number, mask: number): void {
    this.#op(WEBGL_CMD_OP.STENCIL_FUNC_SEPARATE);
    this.#u32(face);
    this.#u32(func);
    this.#i32(refValue);
    this.#u32(mask);
  }

  stencilOp(fail: number, zfail: number, zpass: number): void {
    this.#op(WEBGL_CMD_OP.STENCIL_OP);
    this.#u32(fail);
    this.#u32(zfail);
    this.#u32(zpass);
  }

  stencilOpSeparate(face: number, fail: number, zfail: number, zpass: number): void {
    this.#op(WEBGL_CMD_OP.STENCIL_OP_SEPARATE);
    this.#u32(face);
    this.#u32(fail);
    this.#u32(zfail);
    this.#u32(zpass);
  }

  stencilMask(mask: number): void {
    this.#op(WEBGL_CMD_OP.STENCIL_MASK);
    this.#u32(mask);
  }

  stencilMaskSeparate(face: number, mask: number): void {
    this.#op(WEBGL_CMD_OP.STENCIL_MASK_SEPARATE);
    this.#u32(face);
    this.#u32(mask);
  }

  cullFace(mode: number): void {
    this.#op(WEBGL_CMD_OP.CULL_FACE);
    this.#u32(mode);
  }

  frontFace(mode: number): void {
    this.#op(WEBGL_CMD_OP.FRONT_FACE);
    this.#u32(mode);
  }

  polygonOffset(factor: number, units: number): void {
    this.#op(WEBGL_CMD_OP.POLYGON_OFFSET);
    this.#f32(factor);
    this.#f32(units);
  }

  lineWidth(width: number): void {
    this.#op(WEBGL_CMD_OP.LINE_WIDTH);
    this.#f32(width);
  }

  bindBuffer(target: number, id: number): void {
    this.#op(WEBGL_CMD_OP.BIND_BUFFER);
    this.#u32(target);
    this.#u32(id);
  }

  bufferData(target: number, data: Uint8Array): void {
    this.#beginCommand(9 + data.length);
    this.#op(WEBGL_CMD_OP.BUFFER_DATA, true);
    this.#u32(target);
    this.#blob(data);
  }

  bufferDataZeroed(target: number, size: number): void {
    this.#op(WEBGL_CMD_OP.BUFFER_DATA_ZEROED);
    this.#u32(target);
    this.#u32(size);
  }

  bufferSubData(target: number, offset: number, data: Uint8Array): void {
    this.#beginCommand(13 + data.length);
    this.#op(WEBGL_CMD_OP.BUFFER_SUB_DATA, true);
    this.#u32(target);
    this.#u32(offset);
    this.#blob(data);
  }

  /** `bufferData` with a Boa argument's bytes copied straight in; false means no direct copy. */
  tryBufferData(
    copy: BoaPayloadCopy,
    target: number,
    value: unknown,
    elemOffset: number,
    elemCount: number,
  ): boolean {
    const copied = this.#copyBoaPayload(
      copy,
      value,
      WEBGL_BOA_COPY_KIND.BYTES,
      elemOffset,
      elemCount,
      9,
    );
    if (copied < 0) return false;
    this.#op(WEBGL_CMD_OP.BUFFER_DATA, true);
    this.#u32(target);
    this.#u32(copied);
    this.#len += copied;
    return true;
  }

  /** `bufferSubData` with a Boa argument's bytes copied straight in; false means no direct copy. */
  tryBufferSubData(
    copy: BoaPayloadCopy,
    target: number,
    offset: number,
    value: unknown,
    elemOffset: number,
    elemCount: number,
  ): boolean {
    const copied = this.#copyBoaPayload(
      copy,
      value,
      WEBGL_BOA_COPY_KIND.BYTES,
      elemOffset,
      elemCount,
      13,
    );
    if (copied < 0) return false;
    this.#op(WEBGL_CMD_OP.BUFFER_SUB_DATA, true);
    this.#u32(target);
    this.#u32(offset);
    this.#u32(copied);
    this.#len += copied;
    return true;
  }

  bindBufferBase(target: number, index: number, id: number): void {
    this.#op(WEBGL_CMD_OP.BIND_BUFFER_BASE);
    this.#u32(target);
    this.#u32(index);
    this.#u32(id);
  }

  bindBufferRange(target: number, index: number, id: number, offset: number, size: number): void {
    this.#op(WEBGL_CMD_OP.BIND_BUFFER_RANGE);
    this.#u32(target);
    this.#u32(index);
    this.#u32(id);
    this.#u32(offset);
    this.#u32(size);
  }

  bindVertexArray(id: number): void {
    this.#op(WEBGL_CMD_OP.BIND_VERTEX_ARRAY);
    this.#u32(id);
  }

  enableVertexAttribArray(location: number): void {
    this.#op(WEBGL_CMD_OP.ENABLE_VERTEX_ATTRIB_ARRAY);
    this.#u32(location);
  }

  disableVertexAttribArray(location: number): void {
    this.#op(WEBGL_CMD_OP.DISABLE_VERTEX_ATTRIB_ARRAY);
    this.#u32(location);
  }

  vertexAttribPointer(
    location: number,
    size: number,
    ty: number,
    normalized: boolean,
    stride: number,
    offset: number,
  ): void {
    this.#op(WEBGL_CMD_OP.VERTEX_ATTRIB_POINTER);
    this.#u32(location);
    this.#i32(size);
    this.#u32(ty);
    this.#u8(normalized ? 1 : 0);
    this.#i32(stride);
    this.#u32(offset);
  }

  vertexAttribIPointer(
    location: number,
    size: number,
    ty: number,
    stride: number,
    offset: number,
  ): void {
    this.#op(WEBGL_CMD_OP.VERTEX_ATTRIB_I_POINTER);
    this.#u32(location);
    this.#i32(size);
    this.#u32(ty);
    this.#i32(stride);
    this.#u32(offset);
  }

  vertexAttribDivisor(location: number, divisor: number): void {
    this.#op(WEBGL_CMD_OP.VERTEX_ATTRIB_DIVISOR);
    this.#u32(location);
    this.#u32(divisor);
  }

  vertexAttrib4f(location: number, x: number, y: number, z: number, w: number): void {
    this.#op(WEBGL_CMD_OP.VERTEX_ATTRIB_4F);
    this.#u32(location);
    this.#f32(x);
    this.#f32(y);
    this.#f32(z);
    this.#f32(w);
  }

  useProgram(program: number): void {
    this.#op(WEBGL_CMD_OP.USE_PROGRAM);
    this.#u32(program);
  }

  uniformBlockBinding(program: number, block: number, binding: number): void {
    this.#op(WEBGL_CMD_OP.UNIFORM_BLOCK_BINDING);
    this.#u32(program);
    this.#u32(block);
    this.#u32(binding);
  }

  uniform1fv(location: number, values: ArrayLike<number>): void {
    const floats = floatsOf(values, this.#floats);
    const count = floats.length;
    const bytes = viewBytes(floats);
    this.#beginCommand(9 + bytes.byteLength);
    this.#op(WEBGL_CMD_OP.UNIFORM1FV, true);
    this.#i32(location);
    this.#floatList(bytes, count);
  }

  uniform2fv(location: number, values: ArrayLike<number>): void {
    const floats = floatsOf(values, this.#floats);
    const count = floats.length;
    const bytes = viewBytes(floats);
    this.#beginCommand(9 + bytes.byteLength);
    this.#op(WEBGL_CMD_OP.UNIFORM2FV, true);
    this.#i32(location);
    this.#floatList(bytes, count);
  }

  uniform3fv(location: number, values: ArrayLike<number>): void {
    const floats = floatsOf(values, this.#floats);
    const count = floats.length;
    const bytes = viewBytes(floats);
    this.#beginCommand(9 + bytes.byteLength);
    this.#op(WEBGL_CMD_OP.UNIFORM3FV, true);
    this.#i32(location);
    this.#floatList(bytes, count);
  }

  uniform4fv(location: number, values: ArrayLike<number>): void {
    const floats = floatsOf(values, this.#floats);
    const count = floats.length;
    const bytes = viewBytes(floats);
    this.#beginCommand(9 + bytes.byteLength);
    this.#op(WEBGL_CMD_OP.UNIFORM4FV, true);
    this.#i32(location);
    this.#floatList(bytes, count);
  }

  uniform1iv(location: number, values: ArrayLike<number>): void {
    const ints = intsOf(values, this.#ints);
    const count = ints.length;
    const bytes = viewBytes(ints);
    this.#beginCommand(9 + bytes.byteLength);
    this.#op(WEBGL_CMD_OP.UNIFORM1IV, true);
    this.#i32(location);
    this.#intList(bytes, count);
  }

  uniform2iv(location: number, values: ArrayLike<number>): void {
    const ints = intsOf(values, this.#ints);
    const count = ints.length;
    const bytes = viewBytes(ints);
    this.#beginCommand(9 + bytes.byteLength);
    this.#op(WEBGL_CMD_OP.UNIFORM2IV, true);
    this.#i32(location);
    this.#intList(bytes, count);
  }

  uniform3iv(location: number, values: ArrayLike<number>): void {
    const ints = intsOf(values, this.#ints);
    const count = ints.length;
    const bytes = viewBytes(ints);
    this.#beginCommand(9 + bytes.byteLength);
    this.#op(WEBGL_CMD_OP.UNIFORM3IV, true);
    this.#i32(location);
    this.#intList(bytes, count);
  }

  uniform4iv(location: number, values: ArrayLike<number>): void {
    const ints = intsOf(values, this.#ints);
    const count = ints.length;
    const bytes = viewBytes(ints);
    this.#beginCommand(9 + bytes.byteLength);
    this.#op(WEBGL_CMD_OP.UNIFORM4IV, true);
    this.#i32(location);
    this.#intList(bytes, count);
  }

  uniformMatrix2fv(location: number, transpose: boolean, values: ArrayLike<number>): void {
    const floats = floatsOf(values, this.#floats);
    const count = floats.length;
    const bytes = viewBytes(floats);
    this.#beginCommand(10 + bytes.byteLength);
    this.#op(WEBGL_CMD_OP.UNIFORM_MATRIX2FV, true);
    this.#i32(location);
    this.#u8(transpose ? 1 : 0);
    this.#floatList(bytes, count);
  }

  uniformMatrix3fv(location: number, transpose: boolean, values: ArrayLike<number>): void {
    const floats = floatsOf(values, this.#floats);
    const count = floats.length;
    const bytes = viewBytes(floats);
    this.#beginCommand(10 + bytes.byteLength);
    this.#op(WEBGL_CMD_OP.UNIFORM_MATRIX3FV, true);
    this.#i32(location);
    this.#u8(transpose ? 1 : 0);
    this.#floatList(bytes, count);
  }

  uniformMatrix4fv(location: number, transpose: boolean, values: ArrayLike<number>): void {
    const floats = floatsOf(values, this.#floats);
    const count = floats.length;
    const bytes = viewBytes(floats);
    this.#beginCommand(10 + bytes.byteLength);
    this.#op(WEBGL_CMD_OP.UNIFORM_MATRIX4FV, true);
    this.#i32(location);
    this.#u8(transpose ? 1 : 0);
    this.#floatList(bytes, count);
  }

  /**
   * A `uniform*fv` or `uniformMatrix*fv` command with a Boa argument's bytes copied straight in.
   * `transpose` is -1 for the vector commands, whose header carries no transpose byte.
   */
  tryUniformFloats(
    copy: BoaPayloadCopy,
    op: number,
    location: number,
    transpose: number,
    value: unknown,
    elemOffset: number,
    elemCount: number,
  ): boolean {
    const headerBytes = transpose < 0 ? 9 : 10;
    const copied = this.#copyBoaPayload(
      copy,
      value,
      WEBGL_BOA_COPY_KIND.FLOAT32,
      elemOffset,
      elemCount,
      headerBytes,
    );
    if (copied < 0) return false;
    this.#op(op, true);
    this.#i32(location);
    if (transpose >= 0) this.#u8(transpose);
    this.#u32(copied >>> 2);
    this.#len += copied;
    return true;
  }

  /** A `uniform*iv` command with a Boa argument's bytes copied straight in. */
  tryUniformInts(
    copy: BoaPayloadCopy,
    op: number,
    location: number,
    value: unknown,
    elemOffset: number,
    elemCount: number,
  ): boolean {
    const copied = this.#copyBoaPayload(
      copy,
      value,
      WEBGL_BOA_COPY_KIND.INT32,
      elemOffset,
      elemCount,
      9,
    );
    if (copied < 0) return false;
    this.#op(op, true);
    this.#i32(location);
    this.#u32(copied >>> 2);
    this.#len += copied;
    return true;
  }

  /**
   * A `uniform*fv` or `uniformMatrix*fv` command encoded straight from an array-like source.
   * `transpose` is -1 for the vector commands, whose header carries no transpose byte.
   */
  uniformFloatsFrom(
    op: number,
    location: number,
    transpose: number,
    values: ArrayLike<number>,
    offset: number,
    length: number,
  ): void {
    const count = elementCount(length);
    let floats: Float32Array;
    let start = 0;
    if (ArrayBuffer.isView(values) && values instanceof Float32Array) {
      floats = values;
      start = offset;
    } else {
      floats = this.#copyPageFloats(values, offset, count);
    }
    let block: Uint8Array | null = null;
    if (count > UNIFORM_DIRECT_MAX_ELEMENTS) {
      block = new Uint8Array(floats.buffer, floats.byteOffset + start * 4, count * 4);
    }
    const headerBytes = transpose < 0 ? 9 : 10;
    this.#beginCommand(headerBytes + count * 4);
    this.#op(op, true);
    this.#i32(location);
    if (transpose >= 0) this.#u8(transpose);
    this.#u32(count);
    if (block) {
      this.#bytes.set(block, this.#len);
      this.#len += count * 4;
      return;
    }
    for (let i = 0; i < count; i++) {
      this.#view.setFloat32(this.#len, floats[start + i], true);
      this.#len += 4;
    }
  }

  // Reading a page array can run page code that throws or encodes other commands, so it happens
  // before the command starts. The scratch is detached meanwhile: a nested call gets its own.
  #copyPageFloats(values: ArrayLike<number>, offset: number, count: number): Float32Array {
    let scratch = this.#floats;
    this.#floats = EMPTY_FLOATS;
    if (scratch.length < count) scratch = new Float32Array(count);
    for (let i = 0; i < count; i++) scratch[i] = Number(values[offset + i]) || 0;
    this.#floats = scratch;
    return scratch;
  }

  #copyPageInts(values: ArrayLike<number>, offset: number, count: number): Int32Array {
    let scratch = this.#ints;
    this.#ints = EMPTY_INTS;
    if (scratch.length < count) scratch = new Int32Array(count);
    for (let i = 0; i < count; i++) scratch[i] = Number(values[offset + i]) | 0;
    this.#ints = scratch;
    return scratch;
  }

  /** A `uniform*iv` command encoded straight from an array-like source. */
  uniformIntsFrom(
    op: number,
    location: number,
    values: ArrayLike<number>,
    offset: number,
    length: number,
  ): void {
    const count = elementCount(length);
    let ints: Int32Array;
    let start = 0;
    if (ArrayBuffer.isView(values) && values instanceof Int32Array) {
      ints = values;
      start = offset;
    } else {
      ints = this.#copyPageInts(values, offset, count);
    }
    let block: Uint8Array | null = null;
    if (count > UNIFORM_DIRECT_MAX_ELEMENTS) {
      block = new Uint8Array(ints.buffer, ints.byteOffset + start * 4, count * 4);
    }
    this.#beginCommand(9 + count * 4);
    this.#op(op, true);
    this.#i32(location);
    this.#u32(count);
    if (block) {
      this.#bytes.set(block, this.#len);
      this.#len += count * 4;
      return;
    }
    for (let i = 0; i < count; i++) {
      this.#view.setInt32(this.#len, ints[start + i], true);
      this.#len += 4;
    }
  }

  activeTexture(unit: number): void {
    this.#op(WEBGL_CMD_OP.ACTIVE_TEXTURE);
    this.#u32(unit);
  }

  bindTexture(target: number, id: number): void {
    this.#op(WEBGL_CMD_OP.BIND_TEXTURE);
    this.#u32(target);
    this.#u32(id);
  }

  texParameteri(target: number, pname: number, param: number): void {
    this.#op(WEBGL_CMD_OP.TEX_PARAMETERI);
    this.#u32(target);
    this.#u32(pname);
    this.#i32(param);
  }

  pixelStorei(pname: number, param: number): void {
    this.#op(WEBGL_CMD_OP.PIXEL_STOREI);
    this.#u32(pname);
    this.#i32(param);
  }

  // eslint-disable-next-line max-params -- WebGL keeps its WebIDL positional signature.
  texImage2D(
    target: number,
    level: number,
    internalFormat: number,
    width: number,
    height: number,
    format: number,
    ty: number,
    data: Uint8Array | null,
  ): void {
    this.#beginCommand(data === null ? 30 : 34 + data.length);
    this.#op(WEBGL_CMD_OP.TEX_IMAGE_2D, true);
    this.#u32(target);
    this.#i32(level);
    this.#u32(internalFormat);
    this.#i32(width);
    this.#i32(height);
    this.#u32(format);
    this.#u32(ty);
    if (data === null) {
      this.#u8(0);
      return;
    }
    this.#u8(1);
    this.#blob(data);
  }

  // eslint-disable-next-line max-params -- WebGL keeps its WebIDL positional signature.
  texSubImage2D(
    target: number,
    level: number,
    x: number,
    y: number,
    width: number,
    height: number,
    format: number,
    ty: number,
    data: Uint8Array,
  ): void {
    this.#beginCommand(37 + data.length);
    this.#op(WEBGL_CMD_OP.TEX_SUB_IMAGE_2D, true);
    this.#u32(target);
    this.#i32(level);
    this.#i32(x);
    this.#i32(y);
    this.#i32(width);
    this.#i32(height);
    this.#u32(format);
    this.#u32(ty);
    this.#blob(data);
  }

  texStorage2D(
    target: number,
    levels: number,
    internalFormat: number,
    width: number,
    height: number,
  ): void {
    this.#op(WEBGL_CMD_OP.TEX_STORAGE_2D);
    this.#u32(target);
    this.#i32(levels);
    this.#u32(internalFormat);
    this.#i32(width);
    this.#i32(height);
  }

  generateMipmap(target: number): void {
    this.#op(WEBGL_CMD_OP.GENERATE_MIPMAP);
    this.#u32(target);
  }

  bindSampler(unit: number, id: number): void {
    this.#op(WEBGL_CMD_OP.BIND_SAMPLER);
    this.#u32(unit);
    this.#u32(id);
  }

  samplerParameteri(sampler: number, pname: number, param: number): void {
    this.#op(WEBGL_CMD_OP.SAMPLER_PARAMETERI);
    this.#u32(sampler);
    this.#u32(pname);
    this.#i32(param);
  }

  bindFramebuffer(target: number, id: number): void {
    this.#op(WEBGL_CMD_OP.BIND_FRAMEBUFFER);
    this.#u32(target);
    this.#u32(id);
  }

  framebufferTexture2D(
    target: number,
    attachment: number,
    texTarget: number,
    texture: number,
    level: number,
  ): void {
    this.#op(WEBGL_CMD_OP.FRAMEBUFFER_TEXTURE_2D);
    this.#u32(target);
    this.#u32(attachment);
    this.#u32(texTarget);
    this.#u32(texture);
    this.#i32(level);
  }

  framebufferRenderbuffer(
    target: number,
    attachment: number,
    renderbufferTarget: number,
    renderbuffer: number,
  ): void {
    this.#op(WEBGL_CMD_OP.FRAMEBUFFER_RENDERBUFFER);
    this.#u32(target);
    this.#u32(attachment);
    this.#u32(renderbufferTarget);
    this.#u32(renderbuffer);
  }

  drawBuffers(buffers: ArrayLike<number>): void {
    const uints = uintsOf(buffers, this.#uints);
    const count = uints.length;
    const bytes = viewBytes(uints);
    this.#beginCommand(5 + bytes.byteLength);
    this.#op(WEBGL_CMD_OP.DRAW_BUFFERS, true);
    this.#uintList(bytes, count);
  }

  readBuffer(src: number): void {
    this.#op(WEBGL_CMD_OP.READ_BUFFER);
    this.#u32(src);
  }

  bindRenderbuffer(target: number, id: number): void {
    this.#op(WEBGL_CMD_OP.BIND_RENDERBUFFER);
    this.#u32(target);
    this.#u32(id);
  }

  renderbufferStorage(target: number, internalFormat: number, width: number, height: number): void {
    this.#op(WEBGL_CMD_OP.RENDERBUFFER_STORAGE);
    this.#u32(target);
    this.#u32(internalFormat);
    this.#i32(width);
    this.#i32(height);
  }

  // eslint-disable-next-line max-params -- WebGL keeps its WebIDL positional signature.
  blitFramebuffer(
    srcX0: number,
    srcY0: number,
    srcX1: number,
    srcY1: number,
    dstX0: number,
    dstY0: number,
    dstX1: number,
    dstY1: number,
    mask: number,
    filter: number,
  ): void {
    this.#op(WEBGL_CMD_OP.BLIT_FRAMEBUFFER);
    this.#i32(srcX0);
    this.#i32(srcY0);
    this.#i32(srcX1);
    this.#i32(srcY1);
    this.#i32(dstX0);
    this.#i32(dstY0);
    this.#i32(dstX1);
    this.#i32(dstY1);
    this.#u32(mask);
    this.#u32(filter);
  }

  drawArrays(mode: number, first: number, count: number): void {
    this.#op(WEBGL_CMD_OP.DRAW_ARRAYS);
    this.#u32(mode);
    this.#i32(first);
    this.#i32(count);
  }

  drawElements(mode: number, count: number, ty: number, offset: number): void {
    this.#op(WEBGL_CMD_OP.DRAW_ELEMENTS);
    this.#u32(mode);
    this.#i32(count);
    this.#u32(ty);
    this.#u32(offset);
  }

  drawArraysInstanced(mode: number, first: number, count: number, instances: number): void {
    this.#op(WEBGL_CMD_OP.DRAW_ARRAYS_INSTANCED);
    this.#u32(mode);
    this.#i32(first);
    this.#i32(count);
    this.#i32(instances);
  }

  drawElementsInstanced(
    mode: number,
    count: number,
    ty: number,
    offset: number,
    instances: number,
  ): void {
    this.#op(WEBGL_CMD_OP.DRAW_ELEMENTS_INSTANCED);
    this.#u32(mode);
    this.#i32(count);
    this.#u32(ty);
    this.#u32(offset);
    this.#i32(instances);
  }

  copyBufferSubData(
    readTarget: number,
    writeTarget: number,
    readOffset: number,
    writeOffset: number,
    size: number,
  ): void {
    this.#op(WEBGL_CMD_OP.COPY_BUFFER_SUB_DATA);
    this.#u32(readTarget);
    this.#u32(writeTarget);
    this.#u32(readOffset);
    this.#u32(writeOffset);
    this.#u32(size);
  }

  clearBufferfv(buffer: number, drawbuffer: number, values: ArrayLike<number>): void {
    const floats = floatsOf(values, this.#floats);
    const count = floats.length;
    const bytes = viewBytes(floats);
    this.#beginCommand(13 + bytes.byteLength);
    this.#op(WEBGL_CMD_OP.CLEAR_BUFFERFV, true);
    this.#u32(buffer);
    this.#u32(drawbuffer);
    this.#floatList(bytes, count);
  }

  // eslint-disable-next-line max-params -- WebGL keeps its WebIDL positional signature.
  copyTexSubImage2D(
    target: number,
    level: number,
    xoffset: number,
    yoffset: number,
    x: number,
    y: number,
    width: number,
    height: number,
  ): void {
    this.#op(WEBGL_CMD_OP.COPY_TEX_SUB_IMAGE_2D);
    this.#u32(target);
    this.#i32(level);
    this.#i32(xoffset);
    this.#i32(yoffset);
    this.#i32(x);
    this.#i32(y);
    this.#i32(width);
    this.#i32(height);
  }

  // eslint-disable-next-line max-params -- WebGL keeps its WebIDL positional signature.
  texImage3D(
    target: number,
    level: number,
    internalFormat: number,
    width: number,
    height: number,
    depth: number,
    format: number,
    ty: number,
    data: Uint8Array | null,
  ): void {
    this.#beginCommand(data === null ? 34 : 38 + data.length);
    this.#op(WEBGL_CMD_OP.TEX_IMAGE_3D, true);
    this.#u32(target);
    this.#i32(level);
    this.#u32(internalFormat);
    this.#i32(width);
    this.#i32(height);
    this.#i32(depth);
    this.#u32(format);
    this.#u32(ty);
    if (data === null) {
      this.#u8(0);
      return;
    }
    this.#u8(1);
    this.#blob(data);
  }

  // eslint-disable-next-line max-params -- WebGL keeps its WebIDL positional signature.
  texSubImage3D(
    target: number,
    level: number,
    x: number,
    y: number,
    z: number,
    width: number,
    height: number,
    depth: number,
    format: number,
    ty: number,
    data: Uint8Array,
  ): void {
    this.#beginCommand(45 + data.length);
    this.#op(WEBGL_CMD_OP.TEX_SUB_IMAGE_3D, true);
    this.#u32(target);
    this.#i32(level);
    this.#i32(x);
    this.#i32(y);
    this.#i32(z);
    this.#i32(width);
    this.#i32(height);
    this.#i32(depth);
    this.#u32(format);
    this.#u32(ty);
    this.#blob(data);
  }

  compressedTexImage2D(
    target: number,
    level: number,
    internalFormat: number,
    width: number,
    height: number,
    border: number,
    data: Uint8Array,
  ): void {
    this.#beginCommand(30 + data.length);
    this.#op(WEBGL_CMD_OP.COMPRESSED_TEX_IMAGE_2D, true);
    this.#u32(target);
    this.#i32(level);
    this.#u32(internalFormat);
    this.#i32(width);
    this.#i32(height);
    this.#i32(border);
    this.#u8(0);
    this.#blob(data);
  }

  // eslint-disable-next-line max-params -- WebGL keeps its WebIDL positional signature.
  compressedTexImage2DPbo(
    target: number,
    level: number,
    internalFormat: number,
    width: number,
    height: number,
    border: number,
    imageSize: number,
    offset: number,
  ): void {
    this.#op(WEBGL_CMD_OP.COMPRESSED_TEX_IMAGE_2D);
    this.#u32(target);
    this.#i32(level);
    this.#u32(internalFormat);
    this.#i32(width);
    this.#i32(height);
    this.#i32(border);
    this.#u8(1);
    this.#i32(imageSize);
    this.#u32(offset);
  }

  // eslint-disable-next-line max-params -- WebGL keeps its WebIDL positional signature.
  compressedTexSubImage2D(
    target: number,
    level: number,
    x: number,
    y: number,
    width: number,
    height: number,
    format: number,
    data: Uint8Array,
  ): void {
    this.#beginCommand(34 + data.length);
    this.#op(WEBGL_CMD_OP.COMPRESSED_TEX_SUB_IMAGE_2D, true);
    this.#u32(target);
    this.#i32(level);
    this.#i32(x);
    this.#i32(y);
    this.#i32(width);
    this.#i32(height);
    this.#u32(format);
    this.#u8(0);
    this.#blob(data);
  }

  // eslint-disable-next-line max-params -- WebGL keeps its WebIDL positional signature.
  compressedTexSubImage2DPbo(
    target: number,
    level: number,
    x: number,
    y: number,
    width: number,
    height: number,
    format: number,
    imageSize: number,
    offset: number,
  ): void {
    this.#op(WEBGL_CMD_OP.COMPRESSED_TEX_SUB_IMAGE_2D);
    this.#u32(target);
    this.#i32(level);
    this.#i32(x);
    this.#i32(y);
    this.#i32(width);
    this.#i32(height);
    this.#u32(format);
    this.#u8(1);
    this.#i32(imageSize);
    this.#u32(offset);
  }

  // eslint-disable-next-line max-params -- WebGL keeps its WebIDL positional signature.
  compressedTexImage3D(
    target: number,
    level: number,
    internalFormat: number,
    width: number,
    height: number,
    depth: number,
    border: number,
    data: Uint8Array,
  ): void {
    this.#beginCommand(34 + data.length);
    this.#op(WEBGL_CMD_OP.COMPRESSED_TEX_IMAGE_3D, true);
    this.#u32(target);
    this.#i32(level);
    this.#u32(internalFormat);
    this.#i32(width);
    this.#i32(height);
    this.#i32(depth);
    this.#i32(border);
    this.#u8(0);
    this.#blob(data);
  }

  // eslint-disable-next-line max-params -- WebGL keeps its WebIDL positional signature.
  compressedTexImage3DPbo(
    target: number,
    level: number,
    internalFormat: number,
    width: number,
    height: number,
    depth: number,
    border: number,
    imageSize: number,
    offset: number,
  ): void {
    this.#op(WEBGL_CMD_OP.COMPRESSED_TEX_IMAGE_3D);
    this.#u32(target);
    this.#i32(level);
    this.#u32(internalFormat);
    this.#i32(width);
    this.#i32(height);
    this.#i32(depth);
    this.#i32(border);
    this.#u8(1);
    this.#i32(imageSize);
    this.#u32(offset);
  }

  // eslint-disable-next-line max-params -- WebGL keeps its WebIDL positional signature.
  compressedTexSubImage3D(
    target: number,
    level: number,
    x: number,
    y: number,
    z: number,
    width: number,
    height: number,
    depth: number,
    format: number,
    data: Uint8Array,
  ): void {
    this.#beginCommand(42 + data.length);
    this.#op(WEBGL_CMD_OP.COMPRESSED_TEX_SUB_IMAGE_3D, true);
    this.#u32(target);
    this.#i32(level);
    this.#i32(x);
    this.#i32(y);
    this.#i32(z);
    this.#i32(width);
    this.#i32(height);
    this.#i32(depth);
    this.#u32(format);
    this.#u8(0);
    this.#blob(data);
  }

  // eslint-disable-next-line max-params -- WebGL keeps its WebIDL positional signature.
  compressedTexSubImage3DPbo(
    target: number,
    level: number,
    x: number,
    y: number,
    z: number,
    width: number,
    height: number,
    depth: number,
    format: number,
    imageSize: number,
    offset: number,
  ): void {
    this.#op(WEBGL_CMD_OP.COMPRESSED_TEX_SUB_IMAGE_3D);
    this.#u32(target);
    this.#i32(level);
    this.#i32(x);
    this.#i32(y);
    this.#i32(z);
    this.#i32(width);
    this.#i32(height);
    this.#i32(depth);
    this.#u32(format);
    this.#u8(1);
    this.#i32(imageSize);
    this.#u32(offset);
  }

  texStorage3D(
    target: number,
    levels: number,
    internalFormat: number,
    width: number,
    height: number,
    depth: number,
  ): void {
    this.#op(WEBGL_CMD_OP.TEX_STORAGE_3D);
    this.#u32(target);
    this.#i32(levels);
    this.#u32(internalFormat);
    this.#i32(width);
    this.#i32(height);
    this.#i32(depth);
  }

  framebufferTextureLayer(
    target: number,
    attachment: number,
    texture: number,
    level: number,
    layer: number,
  ): void {
    this.#op(WEBGL_CMD_OP.FRAMEBUFFER_TEXTURE_LAYER);
    this.#u32(target);
    this.#u32(attachment);
    this.#u32(texture);
    this.#i32(level);
    this.#i32(layer);
  }

  renderbufferStorageMultisample(
    target: number,
    samples: number,
    internalFormat: number,
    width: number,
    height: number,
  ): void {
    this.#op(WEBGL_CMD_OP.RENDERBUFFER_STORAGE_MULTISAMPLE);
    this.#u32(target);
    this.#i32(samples);
    this.#u32(internalFormat);
    this.#i32(width);
    this.#i32(height);
  }

  invalidateFramebuffer(target: number, attachments: ArrayLike<number>): void {
    const uints = uintsOf(attachments, this.#uints);
    const count = uints.length;
    const bytes = viewBytes(uints);
    this.#beginCommand(9 + bytes.byteLength);
    this.#op(WEBGL_CMD_OP.INVALIDATE_FRAMEBUFFER, true);
    this.#u32(target);
    this.#uintList(bytes, count);
  }

  bindTransformFeedback(target: number, id: number): void {
    this.#op(WEBGL_CMD_OP.BIND_TRANSFORM_FEEDBACK);
    this.#u32(target);
    this.#u32(id);
  }

  beginTransformFeedback(primitiveMode: number): void {
    this.#op(WEBGL_CMD_OP.BEGIN_TRANSFORM_FEEDBACK);
    this.#u32(primitiveMode);
  }

  endTransformFeedback(): void {
    this.#op(WEBGL_CMD_OP.END_TRANSFORM_FEEDBACK);
  }

  pauseTransformFeedback(): void {
    this.#op(WEBGL_CMD_OP.PAUSE_TRANSFORM_FEEDBACK);
  }

  resumeTransformFeedback(): void {
    this.#op(WEBGL_CMD_OP.RESUME_TRANSFORM_FEEDBACK);
  }

  sampleCoverage(value: number, invert: boolean): void {
    this.#op(WEBGL_CMD_OP.SAMPLE_COVERAGE);
    this.#f32(value);
    this.#u32(invert ? 1 : 0);
  }
}

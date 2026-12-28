// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// WebGL 1 and WebGL 2 contexts backed by the wasm software rasterizer. State changes travel as
// one binary command buffer per flush, and reads go through the DomHandle's own webgl* methods.
// The wrapper objects below stay off the page-visible prototypes' state: a page can create and
// delete them, but only this module maps one back to its GL name.

import type * as Idl from "./idl/types.generated.js";
import { dom, ksGlobal, ksGlobalByKey } from "./state.js";
import { getInternalState } from "./internal-state.js";
import { canvas2dCache } from "./registries.js";
import { ksInternals } from "./internals.js";
import { KsEvent } from "./events/event.js";
import { WEBGL1_CONSTANTS, WEBGL2_CONSTANTS, installWebGlConstants } from "./webgl-constants.js";
import { WEBGL_BOA_COPY_KIND, WEBGL_CMD_OP, WebGlCmdBuf, elementCount } from "./webgl-cmd.js";
import { viewMatchesGlType } from "./webgl-format-check.js";
import {
  flushCanvasSource,
  isImageBitmapOriginClean,
  isImageOriginClean,
  readImageBitmapPixels,
} from "./canvas2d.js";

const C1 = WEBGL1_CONSTANTS;
const C2 = WEBGL2_CONSTANTS;

/** The WebGL methods the wasm DomHandle exposes, as the shim calls them. */
export interface WebGlDomBridge {
  webglCreate(
    nodeId: number,
    width: number,
    height: number,
    webgl2: boolean,
    alpha: boolean,
    depth: boolean,
    stencil: boolean,
    premultipliedAlpha: boolean,
    preserveDrawingBuffer: boolean,
    antialias: boolean,
  ): boolean;
  webglResize(nodeId: number, width: number, height: number): void;
  webglDrawingBufferStorage?(nodeId: number, format: number, width: number, height: number): void;
  webglExec(nodeId: number, cmds: Uint8Array): number;
  webglPresent(nodeId: number, force: boolean): number;
  webglEndFrame(nodeId: number): void;
  webglRelease(nodeId: number): void;
  webglCreateObject(nodeId: number, kind: number, extra: number): number;
  webglDeleteObject(nodeId: number, kind: number, id: number): boolean | void;
  webglShaderSource(nodeId: number, shader: number, source: string): void;
  webglCompileShader(nodeId: number, shader: number): void;
  webglAttachShader(nodeId: number, program: number, shader: number): void;
  webglDetachShader(nodeId: number, program: number, shader: number): void;
  webglBindAttribLocation(nodeId: number, program: number, index: number, name: string): void;
  webglLinkProgram(nodeId: number, program: number): void;
  webglValidateProgram(nodeId: number, program: number): void;
  webglTexParameterf(nodeId: number, target: number, pname: number, param: number): void;
  webglSamplerParameterf(nodeId: number, sampler: number, pname: number, param: number): void;
  webglCopyTexImage2D(
    nodeId: number,
    target: number,
    level: number,
    internal: number,
    x: number,
    y: number,
    width: number,
    height: number,
    border: number,
  ): void;
  webglCopyTexSubImage3D(
    nodeId: number,
    target: number,
    level: number,
    xoffset: number,
    yoffset: number,
    zoffset: number,
    x: number,
    y: number,
    width: number,
    height: number,
  ): void;
  webglClearBufferiv(nodeId: number, buffer: number, drawbuffer: number, values: Int32Array): void;
  webglClearBufferuiv(
    nodeId: number,
    buffer: number,
    drawbuffer: number,
    values: Uint32Array,
  ): void;
  webglClearBufferfi(
    nodeId: number,
    buffer: number,
    drawbuffer: number,
    depth: number,
    stencil: number,
  ): void;
  webglUniformUiv(nodeId: number, location: number, components: number, values: Uint32Array): void;
  webglUniformMatrixNonSq(
    nodeId: number,
    location: number,
    cols: number,
    rows: number,
    transpose: boolean,
    values: Float32Array,
  ): void;
  webglVertexAttribI4(
    nodeId: number,
    index: number,
    unsigned: boolean,
    x: number,
    y: number,
    z: number,
    w: number,
  ): void;
  webglDrawRangeElements(
    nodeId: number,
    mode: number,
    start: number,
    end: number,
    count: number,
    type: number,
    offset: number,
  ): void;
  webglGetError(nodeId: number): number;
  webglIsEnabled(nodeId: number, cap: number): boolean;
  webglGetParameter(nodeId: number, pname: number): unknown;
  webglGetVertexAttrib?(nodeId: number, index: number, pname: number): unknown;
  webglGetVertexAttribOffset?(nodeId: number, index: number, pname: number): number;
  webglGetUniform?(nodeId: number, program: number, location: number): unknown;
  webglGetShaderParameter(
    nodeId: number,
    shader: number,
    pname: number,
  ): number | null | undefined;
  webglGetShaderInfoLog(nodeId: number, shader: number): string;
  webglGetShaderSource(nodeId: number, shader: number): string;
  webglGetProgramParameter(
    nodeId: number,
    program: number,
    pname: number,
  ): number | null | undefined;
  webglGetProgramInfoLog(nodeId: number, program: number): string;
  webglGetUniformLocation(nodeId: number, program: number, name: string): number;
  webglGetAttribLocation(nodeId: number, program: number, name: string): number;
  webglGetActiveUniform(
    nodeId: number,
    program: number,
    index: number,
  ): { name: string; size: number; type: number } | null;
  webglGetActiveAttrib(
    nodeId: number,
    program: number,
    index: number,
  ): { name: string; size: number; type: number } | null;
  webglGetUniformBlockIndex(nodeId: number, program: number, name: string): number;
  webglGetActiveUniformBlockName(nodeId: number, program: number, index: number): string;
  webglGetUniformIndices(
    nodeId: number,
    program: number,
    namesJoined: string,
  ): Uint32Array | null;
  webglGetActiveUniformBlockParameter(
    nodeId: number,
    program: number,
    blockIndex: number,
    pname: number,
  ): unknown;
  webglGetActiveUniforms(
    nodeId: number,
    program: number,
    indices: Uint32Array,
    pname: number,
  ): Array<number | boolean> | null;
  webglGetFragDataLocation(nodeId: number, program: number, name: string): number;
  webglCheckFramebufferStatus(nodeId: number, target: number): number;
  webglGetSupportedExtensions(nodeId: number): string[];
  webglEnableExtension?(nodeId: number, name: string): void;
  webglGetShaderPrecisionFormat(
    nodeId: number,
    shaderType: number,
    precisionType: number,
  ): { rangeMin: number; rangeMax: number; precision: number } | null;
  webglGetContextAttributes(nodeId: number): Record<string, unknown> | null;
  webglIsContextLost(nodeId: number): boolean;
  webglForceContextLoss(nodeId: number): void;
  webglRestoreContext(nodeId: number): boolean;
  webglGetTexParameter(nodeId: number, target: number, pname: number): number;
  webglGetBufferParameter(
    nodeId: number,
    target: number,
    pname: number,
  ): number | null | undefined;
  webglGetRenderbufferParameter(
    nodeId: number,
    target: number,
    pname: number,
  ): number | null | undefined;
  webglGetFramebufferAttachmentParameter(
    nodeId: number,
    target: number,
    attachment: number,
    pname: number,
  ): number | null | undefined;
  webglTransformFeedbackVaryings?(
    nodeId: number,
    program: number,
    varyings: string[],
    bufferMode: number,
  ): void;
  webglGetTransformFeedbackVarying?(
    nodeId: number,
    program: number,
    index: number,
  ): { name: string; size: number; type: number } | null;
  webglGetIndexedParameter?(nodeId: number, target: number, index: number): unknown;
  webglBeginQuery?(nodeId: number, target: number): void;
  webglEndQuery?(nodeId: number, target: number): void;
  webglGetQueryResult?(nodeId: number, target: number): number;
  webglGetBufferSubData(
    nodeId: number,
    target: number,
    srcByteOffset: number,
    length: number,
  ): Uint8Array;
  webglReadPixels(
    nodeId: number,
    x: number,
    y: number,
    width: number,
    height: number,
    format: number,
    type: number,
  ): Uint8Array;
  webglReadPixelsInto(
    nodeId: number,
    x: number,
    y: number,
    width: number,
    height: number,
    format: number,
    type: number,
    dst: Uint8Array,
  ): number;
  webglReadPixelsToPbo(
    nodeId: number,
    x: number,
    y: number,
    width: number,
    height: number,
    format: number,
    type: number,
    offset: number,
  ): void;
  /** The bytes a Boa-backed buffer source views, or undefined for anything else. */
  webglUnwrapBuffer?(value: unknown): Uint8Array | undefined;
  /** Copies `data` into a Boa-backed buffer source at `byteOffset`. */
  webglWriteBuffer?(value: unknown, byteOffset: number, data: Uint8Array): boolean;
  /**
   * Copies a Boa typed array's elements straight into `dst`: the byte count on success, -1 when
   * `value` is not a matching Boa view, and `-(needed + 2)` when `dst` has no room.
   */
  webglCopyBoaBuffer?(
    value: unknown,
    expectedKind: number,
    elemOffset: number,
    elemCount: number,
    dst: Uint8Array,
    dstByteOffset: number,
  ): number;
  /** Uploads a Boa typed array straight to a 2D texture: 1 handled, 0 fall back, <0 error. */
  webglTexImage2DBoa?(
    nodeId: number,
    target: number,
    level: number,
    internalFormat: number,
    width: number,
    height: number,
    format: number,
    type: number,
    value: unknown,
    elemOffset: number,
  ): number;
  webglTexSubImage2DBoa?(
    nodeId: number,
    target: number,
    level: number,
    x: number,
    y: number,
    width: number,
    height: number,
    format: number,
    type: number,
    value: unknown,
    elemOffset: number,
  ): number;
  webglUploadDomImage(
    nodeId: number,
    target: number,
    level: number,
    internalFormat: number,
    format: number,
    type: number,
    sub: boolean,
    xoffset: number,
    yoffset: number,
    srcNodeId: number,
  ): boolean;
  webglUploadDomImageRect?(
    nodeId: number,
    target: number,
    level: number,
    internalFormat: number,
    width: number | undefined,
    height: number | undefined,
    depth: number,
    format: number,
    type: number,
    sub: boolean,
    is3d: boolean,
    xoffset: number,
    yoffset: number,
    zoffset: number,
    srcNodeId: number,
  ): boolean;
  webglTexPbo?(
    nodeId: number,
    is3d: boolean,
    isSub: boolean,
    target: number,
    level: number,
    internalFormat: number,
    x: number,
    y: number,
    z: number,
    width: number,
    height: number,
    depth: number,
    format: number,
    type: number,
    offset: number,
  ): void;
  webglUploadRgba8?(
    nodeId: number,
    target: number,
    level: number,
    internalFormat: number,
    width: number,
    height: number,
    depth: number,
    format: number,
    type: number,
    sub: boolean,
    is3d: boolean,
    xoffset: number,
    yoffset: number,
    zoffset: number,
    srcWidth: number,
    srcHeight: number,
    rgba8: Uint8Array,
    isImageBitmap: boolean,
  ): boolean;
  /** Resolves whether a node is a `<canvas>` or `<img>` and its authoritative `src`. */
  canvasSourceInfo?(nodeId: number): { kind: "canvas" | "img"; src: string } | null;
  /** Whether a canvas node's pixels are origin-clean. */
  canvasIsOriginClean?(nodeId: number): boolean;
  /** Marks a WebGL context tainted so readback and export refuse its pixels. */
  webglMarkTainted?(nodeId: number): void;
  /** Registers a live context: `flush` drains queued command bytes, `markDrawn` schedules
   * the present, and `extractHandle` encodes a wrapper argument as `(kind << 28) | name`
   * (-1 inactive, -2 not a wrapper). */
  webglBindFastPath?(
    gl: WebGlContextBase,
    nodeId: number,
    flush: () => void,
    markDrawn: () => void,
    extractHandle: (value: unknown) => number,
  ): void;
}

// The generated DomHandle type does not carry the webgl* methods until its bindings regenerate.
function bridge(): WebGlDomBridge {
  const handle: unknown = dom;
  return handle as WebGlDomBridge;
}

const WebGLDOMException = ksGlobal.DOMException;

function securityError(): Error {
  const message = "The operation is insecure.";
  if (typeof WebGLDOMException === "function") {
    try {
      return new WebGLDOMException(message, "SecurityError");
    } catch {}
  }
  return Object.assign(new Error(message), { name: "SecurityError" });
}

// WebGL presents right after a frame unless canvasPushMs opts into a coalescing delay.
const PUSH_MIN_INTERVAL_MS = 0;

function pushMinIntervalMs(): number {
  const value = Number(ksInternals.canvasPushMs) | 0;
  return value > 0 ? value : PUSH_MIN_INTERVAL_MS;
}

// A paint-neutral mutation: the renderer records another frame without a DOM change.
function bumpPaintNeutral(nodeId?: number): void {
  try {
    const state = getInternalState();
    state.mutationSeq = (state.mutationSeq | 0) + 1;
    state.lastMutationAt = Date.now();
    state.paintNeutralSeq = (state.paintNeutralSeq | 0) + 1;
    if (typeof nodeId === "number" && nodeId >= 0 && state.damageNodes) {
      state.damageNodes.add(nodeId | 0);
    }
  } catch {}
}

const CTOR = Symbol("kitesurfWebGlConstructor");

// The object kinds `webglCreateObject` accepts.
const KIND_BUFFER = 1;
const KIND_SHADER = 2;
const KIND_PROGRAM = 3;
const KIND_TEXTURE = 4;
const KIND_FRAMEBUFFER = 5;
const KIND_RENDERBUFFER = 6;
const KIND_VERTEX_ARRAY = 7;
const KIND_SAMPLER = 8;
const KIND_TRANSFORM_FEEDBACK = 9;

// The rasterizer's `MAX_VERTEX_ATTRIBS`: index 16 and above is INVALID_VALUE, never shadow state.
const MAX_VERTEX_ATTRIBS = 16;

const UNMASKED_VENDOR_WEBGL = 0x9245;
const UNMASKED_RENDERER_WEBGL = 0x9246;
const MAX_TEXTURE_MAX_ANISOTROPY_EXT = 0x84ff;
const TEXTURE_MAX_ANISOTROPY_EXT = 0x84fe;
const MAX_ANISOTROPY = 16;
const VERTEX_ATTRIB_ARRAY_DIVISOR_ANGLE = 0x88fe;
const COLOR_ATTACHMENT0_WEBGL = 0x8ce0;
const DRAW_BUFFER0_WEBGL = 0x8825;
const MAX_COLOR_ATTACHMENTS_WEBGL = 0x8cdf;
const MAX_DRAW_BUFFERS_WEBGL = 0x8824;
const MAX_DRAW_BUFFERS = 16;
const COMPLETION_STATUS_KHR = 0x91b1;
// clientWaitSync rejects timeouts past MAX_CLIENT_WAIT_TIMEOUT_WEBGL, which is 0 here.
const MAX_CLIENT_WAIT_TIMEOUT_NANOS = 0;
// Deferred-deleted textures attached to unbound framebuffers keep Rust storage alive.
// Once they exceed this budget, the oldest deferred delete releases its attachments.
const DEFERRED_DELETE_BYTES = 32 * 1024 * 1024;

const SAMPLER_DEFAULTS: readonly (readonly [number, number])[] = [
  [C1.TEXTURE_WRAP_S, C1.REPEAT],
  [C1.TEXTURE_WRAP_T, C1.REPEAT],
  [C2.TEXTURE_WRAP_R, C1.REPEAT],
  [C1.TEXTURE_MIN_FILTER, C1.NEAREST_MIPMAP_LINEAR],
  [C1.TEXTURE_MAG_FILTER, C1.LINEAR],
  [C2.TEXTURE_MIN_LOD, -1000],
  [C2.TEXTURE_MAX_LOD, 1000],
  [C2.TEXTURE_COMPARE_MODE, C1.NONE],
  [C2.TEXTURE_COMPARE_FUNC, C1.LEQUAL],
  [TEXTURE_MAX_ANISOTROPY_EXT, 1],
];

function defaultSamplerState(): Map<number, number> {
  return new Map(SAMPLER_DEFAULTS);
}

function samplerPnameAllowed(pname: number, hasAniso: boolean): boolean {
  switch (pname) {
    case C1.TEXTURE_WRAP_S:
    case C1.TEXTURE_WRAP_T:
    case C2.TEXTURE_WRAP_R:
    case C1.TEXTURE_MIN_FILTER:
    case C1.TEXTURE_MAG_FILTER:
    case C2.TEXTURE_COMPARE_MODE:
    case C2.TEXTURE_COMPARE_FUNC:
    case C2.TEXTURE_MIN_LOD:
    case C2.TEXTURE_MAX_LOD:
      return true;
    case TEXTURE_MAX_ANISOTROPY_EXT:
      return hasAniso;
    default:
      return false;
  }
}

function validateSamplerParam(
  pname: number,
  param: number,
  integer: boolean,
  hasAniso: boolean,
): { value: number } | { code: number } {
  const raw = integer ? toInt(param) : Number(param);
  switch (pname) {
    case C1.TEXTURE_WRAP_S:
    case C1.TEXTURE_WRAP_T:
    case C2.TEXTURE_WRAP_R:
      if (raw === C1.REPEAT || raw === C1.CLAMP_TO_EDGE || raw === C1.MIRRORED_REPEAT) {
        return { value: raw };
      }
      return { code: C1.INVALID_ENUM };
    case C1.TEXTURE_MIN_FILTER:
      if (
        raw === C1.NEAREST ||
        raw === C1.LINEAR ||
        raw === C1.NEAREST_MIPMAP_NEAREST ||
        raw === C1.LINEAR_MIPMAP_NEAREST ||
        raw === C1.NEAREST_MIPMAP_LINEAR ||
        raw === C1.LINEAR_MIPMAP_LINEAR
      ) {
        return { value: raw };
      }
      return { code: C1.INVALID_ENUM };
    case C1.TEXTURE_MAG_FILTER:
      if (raw === C1.NEAREST || raw === C1.LINEAR) return { value: raw };
      return { code: C1.INVALID_ENUM };
    case C2.TEXTURE_COMPARE_MODE:
      if (raw === C1.NONE || raw === C2.COMPARE_REF_TO_TEXTURE) return { value: raw };
      return { code: C1.INVALID_ENUM };
    case C2.TEXTURE_COMPARE_FUNC:
      if (raw >= C1.NEVER && raw <= C1.ALWAYS) return { value: raw };
      return { code: C1.INVALID_ENUM };
    case C2.TEXTURE_MIN_LOD:
    case C2.TEXTURE_MAX_LOD: {
      const value = Number(param);
      if (!Number.isFinite(value)) return { code: C1.INVALID_VALUE };
      return { value };
    }
    case TEXTURE_MAX_ANISOTROPY_EXT: {
      if (!hasAniso) return { code: C1.INVALID_ENUM };
      const value = Number(param);
      if (!Number.isFinite(value) || value < 1) return { code: C1.INVALID_VALUE };
      return { value: Math.min(value, MAX_ANISOTROPY) };
    }
    default:
      return { code: C1.INVALID_ENUM };
  }
}

const toInt = (value: unknown): number => Number(value) | 0;

// WebIDL long long conversion for offsets: keeps the full safe integer range.
const toIndex = (value: unknown): number => {
  const n = Number(value);
  return Number.isFinite(n) ? Math.trunc(n) : 0;
};

/** True for an ArrayBuffer, SharedArrayBuffer, or ArrayBufferView source. */
function isBufferSourceData(
  value: unknown,
): value is ArrayBuffer | SharedArrayBuffer | ArrayBufferView {
  if (value instanceof ArrayBuffer || ArrayBuffer.isView(value)) return true;
  return typeof SharedArrayBuffer !== "undefined" && value instanceof SharedArrayBuffer;
}

/** True for a non-reserved ASCII GLSL identifier that fits the WebGL name limit. */
function isAttribNameValid(name: string, webgl2: boolean): boolean {
  const maxLength = webgl2 ? 1024 : 256;
  return name.length <= maxLength && /^[A-Za-z0-9_]*$/.test(name);
}

const UNIFORM_NAME_PATTERN = new RegExp(
  "^[A-Za-z_][A-Za-z0-9_]*" +
    "(?:(?:\\.[A-Za-z_][A-Za-z0-9_]*)|(?:\\[[0-9]+\\]))*$",
);

/** True for a GLSL identifier with struct fields or array subscripts within the name limit. */
function isUniformNameValid(name: string, webgl2: boolean): boolean {
  const maxLength = webgl2 ? 1024 : 256;
  if (name.length > maxLength) return false;
  return name === "" || UNIFORM_NAME_PATTERN.test(name);
}

// Rust `MAX_TARGET_DIM` and the canvas surface cap: drawing buffers never exceed this.
const MAX_DRAWING_BUFFER_DIM = 4096;

// Rust `MAX_SAMPLERS`: valid ACTIVE_TEXTURE units are TEXTURE0..TEXTURE0 + MAX_SAMPLERS.
const MAX_SAMPLERS = 32;

// Shadow-state sentinel: NaN never equals a valid argument, so an invalidated shadow re-emits.
const SHADOW_UNKNOWN = Number.NaN;

// The bit Rust `cap_bit` toggles for each accepted capability, or 0 for an invalid enum.
function capBit(cap: number): number {
  switch (cap) {
    case C1.DEPTH_TEST:
      return 1 << 0;
    case C1.STENCIL_TEST:
      return 1 << 1;
    case C1.BLEND:
      return 1 << 2;
    case C1.CULL_FACE:
      return 1 << 3;
    case C1.SCISSOR_TEST:
      return 1 << 4;
    case C1.POLYGON_OFFSET_FILL:
      return 1 << 5;
    case C1.DITHER:
      return 1 << 6;
    case C1.SAMPLE_ALPHA_TO_COVERAGE:
      return 1 << 7;
    case C1.SAMPLE_COVERAGE:
      return 1 << 8;
    case C2.RASTERIZER_DISCARD:
      return 1 << 9;
    default:
      return 0;
  }
}

// The texture slot a bind target selects, or -1 for an invalid enum.
function textureSlot(target: number): number {
  switch (target) {
    case C1.TEXTURE_2D:
      return 0;
    case C1.TEXTURE_CUBE_MAP:
      return 1;
    case C2.TEXTURE_2D_ARRAY:
      return 2;
    case C2.TEXTURE_3D:
      return 3;
    default:
      return -1;
  }
}

// Cube faces upload through the cube binding slot rather than a slot of their own.
function uploadTextureSlot(target: number): number {
  const value = target >>> 0;
  if (
    value >= C1.TEXTURE_CUBE_MAP_POSITIVE_X &&
    value <= C1.TEXTURE_CUBE_MAP_NEGATIVE_Z
  ) {
    return 1;
  }
  return textureSlot(value);
}

// Whether Rust `is_buffer_target` accepts this bind target.
function isBufferTarget(target: number): boolean {
  switch (target) {
    case C1.ARRAY_BUFFER:
    case C1.ELEMENT_ARRAY_BUFFER:
    case C2.UNIFORM_BUFFER:
    case C2.COPY_READ_BUFFER:
    case C2.COPY_WRITE_BUFFER:
    case C2.PIXEL_PACK_BUFFER:
    case C2.PIXEL_UNPACK_BUFFER:
    case C2.TRANSFORM_FEEDBACK_BUFFER:
      return true;
    default:
      return false;
  }
}

// The getParameter binding enum for a buffer target, or 0 for an invalid target.
function bufferBindingPname(target: number): number {
  switch (target) {
    case C1.ARRAY_BUFFER:
      return C1.ARRAY_BUFFER_BINDING;
    case C1.ELEMENT_ARRAY_BUFFER:
      return C1.ELEMENT_ARRAY_BUFFER_BINDING;
    case C2.UNIFORM_BUFFER:
      return C2.UNIFORM_BUFFER_BINDING;
    case C2.COPY_READ_BUFFER:
      return C2.COPY_READ_BUFFER_BINDING;
    case C2.COPY_WRITE_BUFFER:
      return C2.COPY_WRITE_BUFFER_BINDING;
    case C2.PIXEL_PACK_BUFFER:
      return C2.PIXEL_PACK_BUFFER_BINDING;
    case C2.PIXEL_UNPACK_BUFFER:
      return C2.PIXEL_UNPACK_BUFFER_BINDING;
    case C2.TRANSFORM_FEEDBACK_BUFFER:
      return C2.TRANSFORM_FEEDBACK_BUFFER_BINDING;
    default:
      return 0;
  }
}

// Bytes per component for a valid vertexAttribPointer type, or 0 for invalid types.
function attribTypeBytes(type: number, webgl2: boolean): number {
  switch (type) {
    case C1.BYTE:
    case C1.UNSIGNED_BYTE:
      return 1;
    case C1.SHORT:
    case C1.UNSIGNED_SHORT:
      return 2;
    case C2.HALF_FLOAT:
      return webgl2 ? 2 : 0;
    case C1.FLOAT:
    case C1.INT:
    case C1.UNSIGNED_INT:
      return webgl2 || type === C1.FLOAT ? 4 : 0;
    case C2.INT_2_10_10_10_REV:
    case C2.UNSIGNED_INT_2_10_10_10_REV:
      return webgl2 ? 4 : 0;
    default:
      return 0;
  }
}

// The integer types `vertexAttribIPointer` accepts; packed and float types are INVALID_ENUM.
function isIntegerAttribType(type: number): boolean {
  return (
    type === C1.BYTE ||
    type === C1.UNSIGNED_BYTE ||
    type === C1.SHORT ||
    type === C1.UNSIGNED_SHORT ||
    type === C1.INT ||
    type === C1.UNSIGNED_INT
  );
}

const RENDERBUFFER_SAMPLE_FORMATS: ReadonlySet<number> = new Set([
  C2.R8,
  C2.RG8,
  C2.RGB8,
  C2.RGBA8,
  C2.RGB565,
  C2.RGBA4,
  C2.RGB5_A1,
  C2.RGB10_A2,
  C2.SRGB8_ALPHA8,
  C2.DEPTH_COMPONENT16,
  C2.DEPTH_COMPONENT24,
  C2.DEPTH_COMPONENT32F,
  C2.DEPTH24_STENCIL8,
  C2.DEPTH32F_STENCIL8,
  C2.STENCIL_INDEX8,
]);

const RENDERBUFFER_INTEGER_FORMATS: ReadonlySet<number> = new Set([
  C2.R8I,
  C2.R8UI,
  C2.R16I,
  C2.R16UI,
  C2.R32I,
  C2.R32UI,
  C2.RG8I,
  C2.RG8UI,
  C2.RG16I,
  C2.RG16UI,
  C2.RG32I,
  C2.RG32UI,
  C2.RGBA8I,
  C2.RGBA8UI,
  C2.RGBA16I,
  C2.RGBA16UI,
  C2.RGBA32I,
  C2.RGBA32UI,
  C2.RGB10_A2UI,
]);

const RENDERBUFFER_HALF_FLOAT_FORMATS: ReadonlySet<number> = new Set([
  C2.R16F,
  C2.RG16F,
  C2.RGBA16F,
]);

const RENDERBUFFER_FLOAT_FORMATS: ReadonlySet<number> = new Set([
  C2.R32F,
  C2.RG32F,
  C2.RGBA32F,
  C2.R11F_G11F_B10F,
]);

const DRAWING_BUFFER_STORAGE_FORMATS: ReadonlySet<number> = new Set([
  C2.R8,
  C2.RGBA4,
  C2.RGB5_A1,
  C2.RGB565,
  C2.RGB8,
  C2.RGBA8,
  C2.RGB10_A2,
  C2.SRGB8_ALPHA8,
]);

const DRAWING_BUFFER_FLOAT_FORMATS: ReadonlySet<number> = new Set([
  C2.RGB16F,
  C2.RGBA16F,
  C2.RGB32F,
  C2.RGBA32F,
]);

// GLES 3.0 §6.1.15 sample counts: 4 for non-integer renderable formats; integer and
// unsized formats report none.
function renderbufferSampleCounts(
  internalFormat: number,
  floatEnabled: boolean,
  halfFloatEnabled: boolean,
): Int32Array | null {
  if (
    internalFormat === C1.RGBA ||
    internalFormat === C1.RGB ||
    RENDERBUFFER_INTEGER_FORMATS.has(internalFormat)
  ) {
    return new Int32Array(0);
  }
  if (RENDERBUFFER_SAMPLE_FORMATS.has(internalFormat)) return new Int32Array([4]);
  if (RENDERBUFFER_HALF_FLOAT_FORMATS.has(internalFormat)) {
    return floatEnabled || halfFloatEnabled ? new Int32Array([4]) : null;
  }
  if (RENDERBUFFER_FLOAT_FORMATS.has(internalFormat)) {
    return floatEnabled ? new Int32Array([4]) : null;
  }
  return null;
}

type WebGLColorSpace = "srgb" | "display-p3";

function webGLColorSpaceOf(value: unknown): WebGLColorSpace {
  const text = String(value);
  if (text === "srgb" || text === "display-p3") return text;
  throw new TypeError("WebGL color space must be 'srgb' or 'display-p3'.");
}

// Whether Rust `BlendFactor::from_gl` accepts this factor.
function isBlendFactor(value: number): boolean {
  return (
    value <= C1.ONE ||
    (value >= C1.SRC_COLOR && value <= C1.SRC_ALPHA_SATURATE) ||
    (value >= C1.CONSTANT_COLOR && value <= C1.ONE_MINUS_CONSTANT_ALPHA)
  );
}

// Whether Rust `BlendEquation::from_gl` accepts this equation.
function isBlendEquation(value: number): boolean {
  switch (value) {
    case C1.FUNC_ADD:
    case C1.FUNC_SUBTRACT:
    case C1.FUNC_REVERSE_SUBTRACT:
    case C2.MIN:
    case C2.MAX:
      return true;
    default:
      return false;
  }
}

// Whether Rust `pixel_storei` accepts this name and value.
function validPixelStore(pname: number, param: number): boolean {
  switch (pname) {
    case C1.UNPACK_ALIGNMENT:
    case C1.PACK_ALIGNMENT:
      return param === 1 || param === 2 || param === 4 || param === 8;
    case C2.UNPACK_ROW_LENGTH:
    case C2.UNPACK_SKIP_PIXELS:
    case C2.UNPACK_SKIP_ROWS:
    case C2.UNPACK_IMAGE_HEIGHT:
    case C2.UNPACK_SKIP_IMAGES:
    case C2.PACK_ROW_LENGTH:
    case C2.PACK_SKIP_PIXELS:
    case C2.PACK_SKIP_ROWS:
      return param >= 0;
    case C1.UNPACK_FLIP_Y_WEBGL:
    case C1.UNPACK_PREMULTIPLY_ALPHA_WEBGL:
      return true;
    case C1.UNPACK_COLORSPACE_CONVERSION_WEBGL:
      return param === C1.NONE || param === C1.BROWSER_DEFAULT_WEBGL;
    default:
      return false;
  }
}

function defineTag(ctor: { prototype: object }, name: string): void {
  try {
    Object.defineProperty(ctor.prototype, Symbol.toStringTag, {
      value: name,
      writable: false,
      enumerable: false,
      configurable: true,
    });
  } catch {}
}

// WebIDL gives each interface its own accessor functions, so forward to the shared ones.
function withOwnAccessors(key: string, desc: PropertyDescriptor): PropertyDescriptor {
  const { get, set } = desc;
  if (!get && !set) return desc;
  const forward = {
    get [key](): unknown {
      return get?.call(this);
    },
    set [key](value: unknown) {
      set?.call(this, value);
    },
  };
  const own = Object.getOwnPropertyDescriptor(forward, key);
  return { ...desc, get: get && own?.get, set: set && own?.set };
}

// Copies the shared context methods onto a context interface prototype and gives it the plain
// Object prototype chain browsers expose.
function adoptBasePrototype(target: object, base: object): void {
  for (const key of Object.getOwnPropertyNames(base)) {
    if (key === "constructor") continue;
    const desc = Object.getOwnPropertyDescriptor(base, key);
    if (desc) Object.defineProperty(target, key, withOwnAccessors(key, desc));
  }
  Object.setPrototypeOf(target, Object.prototype);
}

// WebIDL exposes interface operations and attributes on the prototype as enumerable members.
// Internal `__ks*` hooks stay hidden so `for (const k in gl)` lists only the interface.
function makePrototypeEnumerable(proto: object): void {
  for (const key of Object.getOwnPropertyNames(proto)) {
    if (key === "constructor" || key.startsWith("__ks")) continue;
    const desc = Object.getOwnPropertyDescriptor(proto, key);
    if (desc && !desc.enumerable && desc.configurable) {
      Object.defineProperty(proto, key, { ...desc, enumerable: true });
    }
  }
}

// One GL object: its wasm name and the kind its delete call needs. The name stays in a private
// field, so page code cannot read or replace it.
export class WebGLObject {
  #name: number;
  #kind: number;
  #label = "";
  constructor(token: symbol, kind: number, name: number) {
    if (token !== CTOR) throw new TypeError("Illegal constructor");
    this.#kind = kind;
    this.#name = name | 0;
  }
  get label(): string {
    return this.#label;
  }
  set label(value: string) {
    this.#label = String(value);
  }
  static nameOf(handle: WebGLObject): number {
    return handle.#name;
  }
  static kindOf(handle: WebGLObject): number {
    return handle.#kind;
  }
}

/** The GL name behind a wrapper, or 0 for null and for anything that is not a wrapper. */
function nameOf(value: unknown): number {
  return value instanceof WebGLObject ? WebGLObject.nameOf(value) : 0;
}

type WebGlObjectClass<T extends WebGLObject> = new (token: symbol, ...args: never[]) => T;

// WebIDL non-nullable interface arguments throw TypeError on null, undefined, or a wrong class.
function webGlObjectArg<T extends WebGLObject>(
  value: unknown,
  ctor: WebGlObjectClass<T>,
  method: string,
): T {
  if (!(value instanceof ctor)) {
    throw new TypeError(`Failed to execute '${method}': argument is not of type '${ctor.name}'.`);
  }
  return value;
}

// WebIDL nullable interface arguments accept null and undefined, and reject other types.
function webGlNullableObjectArg<T extends WebGLObject>(
  value: unknown,
  ctor: WebGlObjectClass<T>,
  method: string,
): T | null {
  if (value === null || value === undefined) return null;
  return webGlObjectArg(value, ctor, method);
}

// wasm-bindgen maps an `Option<i32>` `None` to undefined; null and undefined both mean null.
function optionalBridgeInt(value: unknown): number | null {
  if (value === null || value === undefined) return null;
  return typeof value === "number" ? value | 0 : null;
}

// WebIDL unsigned long canvas dimension: zero keeps its zero until the backing-size floor.
function canvasAxisDimension(value: unknown, fallback: number): number {
  const raw = Number(value);
  const dimension = Number.isFinite(raw) ? raw : fallback;
  return Math.max(1, Math.floor(dimension));
}

export class WebGLBuffer extends WebGLObject {
  constructor(token: symbol, name: number) {
    super(token, KIND_BUFFER, name);
  }
}

export class WebGLTexture extends WebGLObject {
  constructor(token: symbol, name: number) {
    super(token, KIND_TEXTURE, name);
  }
}

export class WebGLFramebuffer extends WebGLObject {
  constructor(token: symbol, name: number) {
    super(token, KIND_FRAMEBUFFER, name);
  }
}

export class WebGLRenderbuffer extends WebGLObject {
  constructor(token: symbol, name: number) {
    super(token, KIND_RENDERBUFFER, name);
  }
}

export class WebGLProgram extends WebGLObject {
  constructor(token: symbol, name: number) {
    super(token, KIND_PROGRAM, name);
  }
}

export class WebGLShader extends WebGLObject {
  constructor(token: symbol, name: number) {
    super(token, KIND_SHADER, name);
  }
}

export class WebGLVertexArrayObject extends WebGLObject {
  constructor(token: symbol, name: number) {
    super(token, KIND_VERTEX_ARRAY, name);
  }
}

export class WebGLSampler extends WebGLObject {
  constructor(token: symbol, name: number) {
    super(token, KIND_SAMPLER, name);
  }
}

// Query and sync objects have no wasm name: their state lives on the context.
export class WebGLQuery extends WebGLObject {
  constructor(token: symbol) {
    super(token, 0, 0);
  }
}

export class WebGLSync extends WebGLObject {
  constructor(token: symbol) {
    super(token, 0, 0);
  }
}

export class WebGLTransformFeedback extends WebGLObject {
  constructor(token: symbol, name: number) {
    super(token, KIND_TRANSFORM_FEEDBACK, name);
  }
}

export class WebGLUniformLocation {
  #location: number;
  #program: WebGLProgram | null;
  #linkGen: number;
  #context: WebGlContextBase | null;
  constructor(
    token: symbol,
    location: number,
    program: WebGLProgram | null = null,
    linkGen = 0,
    context: WebGlContextBase | null = null,
  ) {
    if (token !== CTOR) throw new TypeError("Illegal constructor");
    this.#location = location | 0;
    this.#program = program;
    this.#linkGen = linkGen;
    this.#context = context;
  }
  static locationOf(value: unknown): number {
    return value instanceof WebGLUniformLocation ? value.#location : -1;
  }
  static programOf(location: WebGLUniformLocation): WebGLProgram | null {
    return location.#program;
  }
  static linkGenOf(location: WebGLUniformLocation): number {
    return location.#linkGen;
  }
  static contextOf(location: WebGLUniformLocation): WebGlContextBase | null {
    return location.#context;
  }
}

export class WebGLActiveInfo {
  #name: string;
  #size: number;
  #type: number;
  constructor(token: symbol, name: string, size: number, type: number) {
    if (token !== CTOR) throw new TypeError("Illegal constructor");
    this.#name = name;
    this.#size = size | 0;
    this.#type = type | 0;
  }
  get name(): string {
    return this.#name;
  }
  get size(): number {
    return this.#size;
  }
  get type(): number {
    return this.#type;
  }
}

export class WebGLShaderPrecisionFormat {
  #rangeMin: number;
  #rangeMax: number;
  #precision: number;
  constructor(token: symbol, rangeMin: number, rangeMax: number, precision: number) {
    if (token !== CTOR) throw new TypeError("Illegal constructor");
    this.#rangeMin = rangeMin | 0;
    this.#rangeMax = rangeMax | 0;
    this.#precision = precision | 0;
  }
  get rangeMin(): number {
    return this.#rangeMin;
  }
  get rangeMax(): number {
    return this.#rangeMax;
  }
  get precision(): number {
    return this.#precision;
  }
}

export interface WebGLContextEventInit extends Idl.EventInit {
  statusMessage?: string;
}

function webGLContextEventArgs(
  type: string,
  init: WebGLContextEventInit | undefined,
  argc: number,
): [string, WebGLContextEventInit | undefined] {
  if (argc < 1) {
    throw new TypeError(
      "Failed to construct 'WebGLContextEvent': 1 argument required, but only 0 present.",
    );
  }
  if (init !== undefined && init !== null && typeof init !== "object") {
    throw new TypeError(
      "Failed to construct 'WebGLContextEvent': parameter 2 is not of type 'WebGLContextEventInit'.",
    );
  }
  return [type, init];
}

export class WebGLContextEvent extends KsEvent {
  #statusMessage: string;
  constructor(type: string, init?: WebGLContextEventInit) {
    super(...webGLContextEventArgs(type, init, arguments.length));
    this.#statusMessage = init && typeof init.statusMessage === "string" ? init.statusMessage : "";
  }
  get statusMessage(): string {
    return this.#statusMessage;
  }
}

/** The canvas members a context reads: its wasm node id and its current CSS pixel size. */
export interface WebGLCanvasHost {
  readonly _id: number;
  width: number;
  height: number;
  readonly isConnected?: boolean;
  dispatchEvent?(event: unknown): boolean;
}

/** The element size of a view, so `srcOffset`/`dstOffset` can be converted to bytes. */
function elementBytesOf(view: ArrayBufferView): number {
  const per: unknown = Reflect.get(view, "BYTES_PER_ELEMENT");
  return typeof per === "number" && per > 0 ? per : 1;
}

type GenericAttribKind = "f32" | "i32" | "u32";
type GenericAttribValue = Float32Array | Int32Array | Uint32Array;

type AttribState = {
  enabled: boolean;
  size: number;
  type: number;
  stride: number;
  offset: number;
  normalized: boolean;
  integer: boolean;
  divisor: number;
  buffer: WebGLBuffer | null;
  genericKind: GenericAttribKind;
  value: GenericAttribValue;
};

function newAttrib(): AttribState {
  return {
    enabled: false,
    size: 4,
    type: C1.FLOAT,
    stride: 0,
    offset: 0,
    normalized: false,
    integer: false,
    divisor: 0,
    buffer: null,
    genericKind: "f32",
    value: new Float32Array([0, 0, 0, 1]),
  };
}

function copyGenericAttrib(attrib: AttribState): GenericAttribValue {
  if (attrib.genericKind === "i32") return new Int32Array(attrib.value);
  if (attrib.genericKind === "u32") return new Uint32Array(attrib.value);
  return new Float32Array(attrib.value);
}

function hasAttribComponents(values: unknown, count: number): boolean {
  if (values === null || values === undefined) return false;
  const length = Number(Reflect.get(Object(values), "length"));
  return Number.isFinite(length) && length >= count;
}

type FramebufferAttachmentKind = "texture" | "renderbuffer";

type TrackedAttachment = {
  kind: FramebufferAttachmentKind;
  object: WebGLTexture | WebGLRenderbuffer;
  id: number;
};

// `CURRENT_VERTEX_ATTRIB` comes back as a typed array from Rust; accept an array-like too so an
// older bridge that serializes a plain list still yields the WebGL return type.
function floatArrayOf(raw: unknown): Float32Array {
  if (raw instanceof Float32Array) return raw;
  if (typeof raw === "object" && raw !== null && "length" in raw) {
    return Float32Array.from(raw as ArrayLike<number>);
  }
  return new Float32Array(0);
}

/** The bytes a Boa-backed buffer source views, or null for real views and unusable values. */
function unwrapBuffer(value: unknown): Uint8Array | null {
  if (typeof value !== "object" || value === null) return null;
  if (ArrayBuffer.isView(value) || Array.isArray(value)) return null;
  try {
    const raw = bridge().webglUnwrapBuffer?.(value);
    return raw instanceof Uint8Array ? raw : null;
  } catch {
    return null;
  }
}

type TypedArrayCtor<T extends ArrayBufferView> = new (
  buffer: ArrayBufferLike,
  byteOffset: number,
  length: number,
) => T;

// Boa hands typed arrays to the shim as proxies, so a matching element type can read the bytes
// once instead of looping over every index through the proxy.
function unwrappedView<T extends ArrayBufferView>(
  value: unknown,
  bytesPerElement: number,
  tag: string,
  make: TypedArrayCtor<T>,
): T | null {
  const raw = unwrapBuffer(value);
  if (!raw) return null;
  if ((Number(Reflect.get(value as object, "BYTES_PER_ELEMENT")) || 1) !== bytesPerElement) {
    return null;
  }
  let name = "";
  try {
    name = Object.prototype.toString.call(value);
  } catch {
    return null;
  }
  if (name !== `[object ${tag}]`) return null;
  if (raw.byteOffset % bytesPerElement !== 0) return null;
  try {
    return new make(raw.buffer, raw.byteOffset, Math.floor(raw.byteLength / bytesPerElement));
  } catch {
    return null;
  }
}

/**
 * True for an object that may be a Boa typed array: not a real view or array, and no property
 * read, so a matching Boa argument never crosses the bridge before the copy.
 */
function isBoaArgument(value: unknown): boolean {
  return (
    typeof value === "object" &&
    value !== null &&
    !ArrayBuffer.isView(value) &&
    !Array.isArray(value)
  );
}

// A compressed upload takes an ArrayBufferView; WebGL 2's PBO overload passes imageSize and
// a GLintptr offset, which converts null and undefined to zero like other WebIDL integers.
function isPboOffset(value: unknown): boolean {
  return value === null || value === undefined || typeof value === "number";
}

function validateCompressedData(
  webgl2: boolean,
  args: unknown[],
  dataIndex: number,
  name: string,
): void {
  const data = args[dataIndex];
  if (ArrayBuffer.isView(data) || isBoaArgument(data)) return;
  const pbo =
    webgl2 &&
    args.length === dataIndex + 2 &&
    typeof data === "number" &&
    isPboOffset(args[dataIndex + 1]);
  if (pbo) return;
  throw new TypeError(`Failed to execute '${name}': data is not of type 'ArrayBufferView'.`);
}

function compressedFormatExtension(format: number): string | null {
  switch (format >>> 0) {
    case 0x83f0:
    case 0x83f1:
    case 0x83f2:
    case 0x83f3:
      return "webgl_compressed_texture_s3tc";
    case 0x8c4c:
    case 0x8c4d:
    case 0x8c4e:
    case 0x8c4f:
      return "webgl_compressed_texture_s3tc_srgb";
    case 0x8dbb:
    case 0x8dbc:
    case 0x8dbd:
    case 0x8dbe:
      return "ext_texture_compression_rgtc";
    default:
      return null;
  }
}

type CompressedPayload =
  | { readonly kind: "pbo"; readonly imageSize: number; readonly offset: number }
  | { readonly kind: "bytes"; readonly bytes: Uint8Array }
  | { readonly kind: "error"; readonly code: number };

function toOptionalIndex(value: unknown): number | undefined {
  return value === undefined || value === null ? undefined : toIndex(value);
}

function toOptionalNonZeroLength(value: unknown): number | undefined {
  if (value === undefined || value === null) return undefined;
  const length = toIndex(value);
  return length === 0 ? undefined : length;
}

function resolveCompressedPayload(
  webgl2: boolean,
  args: unknown[],
  dataIndex: number,
  name: string,
): CompressedPayload {
  validateCompressedData(webgl2, args, dataIndex, name);
  const data = args[dataIndex];
  if (
    webgl2 &&
    args.length === dataIndex + 2 &&
    typeof data === "number" &&
    isPboOffset(args[dataIndex + 1])
  ) {
    const imageSize = toInt(data);
    const rawOffset = args[dataIndex + 1];
    const offset =
      rawOffset === null || rawOffset === undefined ? 0 : Math.trunc(Number(rawOffset));
    if (!Number.isFinite(offset) || offset < 0) {
      return { kind: "error", code: C1.INVALID_VALUE };
    }
    if (offset > 0xffff_ffff) {
      return { kind: "error", code: C1.INVALID_OPERATION };
    }
    return { kind: "pbo", imageSize, offset };
  }
  if (ArrayBuffer.isView(data)) {
    if (!webgl2) {
      return {
        kind: "bytes",
        bytes: new Uint8Array(data.buffer, data.byteOffset, data.byteLength),
      };
    }
    const per = elementBytesOf(data);
    const totalElems = Math.floor(data.byteLength / per);
    const rawOffsetArg = args[dataIndex + 1];
    const rawOffNum =
      rawOffsetArg === undefined || rawOffsetArg === null ? 0 : Math.trunc(Number(rawOffsetArg));
    const rawLengthArg = args[dataIndex + 2];
    const rawLenNum =
      rawLengthArg === undefined || rawLengthArg === null ? 0 : Math.trunc(Number(rawLengthArg));
    if (rawOffNum < 0 || rawOffNum > totalElems) {
      return { kind: "error", code: C1.INVALID_VALUE };
    }
    if (rawLenNum < 0) {
      return { kind: "error", code: C1.INVALID_VALUE };
    }
    const srcOffset = Number.isNaN(rawOffNum) ? 0 : rawOffNum;
    const lenOverride = Number.isNaN(rawLenNum) ? 0 : rawLenNum;
    if (srcOffset > totalElems || (lenOverride > 0 && srcOffset + lenOverride > totalElems)) {
      return { kind: "error", code: C1.INVALID_VALUE };
    }
    const byteStart = data.byteOffset + srcOffset * per;
    const byteLen = lenOverride > 0 ? lenOverride * per : data.byteLength - srcOffset * per;
    return { kind: "bytes", bytes: new Uint8Array(data.buffer, byteStart, byteLen) };
  }
  const srcOffset = webgl2 ? toOptionalIndex(args[dataIndex + 1]) : undefined;
  const srcLength = webgl2 ? toOptionalNonZeroLength(args[dataIndex + 2]) : undefined;
  const bytes = bytesOf(data, srcOffset, srcLength);
  if (bytes === null) return { kind: "error", code: C1.INVALID_VALUE };
  return { kind: "bytes", bytes };
}

/** `webglCopyBoaBuffer` through the bridge, or -1 when the handle has no such method. */
function copyBoaPayload(
  value: unknown,
  expectedKind: number,
  elemOffset: number,
  elemCount: number,
  dst: Uint8Array,
  dstByteOffset: number,
): number {
  const handle = bridge();
  const copy = handle.webglCopyBoaBuffer;
  if (typeof copy !== "function") return -1;
  try {
    return copy.call(handle, value, expectedKind, elemOffset, elemCount, dst, dstByteOffset) | 0;
  } catch {
    return -1;
  }
}

/** The element offset a Boa copy takes; WebGL counts `srcOffset` in elements of the view. */
function boaElemOffset(srcOffset?: number): number {
  return Math.max(0, toIndex(srcOffset));
}

/** The element count a Boa copy takes; -1 runs to the end of the view. */
function boaElemCount(srcLength?: number): number {
  return srcLength === undefined ? -1 : Math.max(0, toIndex(srcLength));
}

// One scratch for the bridge calls that take a typed array: the bytes are copied once, then
// viewed as the element type the call needs. It grows only when a copy asks for more room,
// and drops back to the base size after a large copy so it never pins megabytes on the heap.
const BOA_SCRATCH_BYTES = 4096;
const BOA_SCRATCH_MAX_BYTES = 64 * 1024;
let boaScratch = new Uint8Array(BOA_SCRATCH_BYTES);

/** Releases a large Boa copy buffer once the bridge call that needed it returns. */
function releaseBoaScratch(): void {
  if (boaScratch.byteLength > BOA_SCRATCH_MAX_BYTES) {
    boaScratch = new Uint8Array(BOA_SCRATCH_BYTES);
  }
}

/** Copies a Boa argument into the scratch and returns its byte count, or -1 for no direct copy. */
function copyBoaBytes(
  value: unknown,
  expectedKind: number,
  elemOffset: number,
  elemCount: number,
): number {
  let copied = copyBoaPayload(value, expectedKind, elemOffset, elemCount, boaScratch, 0);
  if (copied === -1) return -1;
  if (copied <= -2) {
    boaScratch = new Uint8Array(-(copied + 2));
    copied = copyBoaPayload(value, expectedKind, elemOffset, elemCount, boaScratch, 0);
  }
  return copied < 0 ? -1 : copied;
}

// Reusable element buffers for uniform uploads, so scalar calls and plain JS arrays never
// allocate a typed array per call. Each view is copied synchronously into the command buffer
// or bridge argument before the next call can reuse it.
const UNIFORM_SCRATCH_SIZE = 64;
const floatScratch = new Float32Array(UNIFORM_SCRATCH_SIZE);
const intScratch = new Int32Array(UNIFORM_SCRATCH_SIZE);
const uintScratch = new Uint32Array(UNIFORM_SCRATCH_SIZE);
const floatScratchViews: Float32Array[] = [];
const intScratchViews: Int32Array[] = [];
const uintScratchViews: Uint32Array[] = [];
const floatScratchBytes: Uint8Array[] = [];
const intScratchBytes: Uint8Array[] = [];
const uintScratchBytes: Uint8Array[] = [];
for (let i = 0; i <= UNIFORM_SCRATCH_SIZE; i++) {
  const fv = floatScratch.subarray(0, i);
  floatScratchViews.push(fv);
  floatScratchBytes.push(new Uint8Array(fv.buffer, fv.byteOffset, fv.byteLength));
  const iv = intScratch.subarray(0, i);
  intScratchViews.push(iv);
  intScratchBytes.push(new Uint8Array(iv.buffer, iv.byteOffset, iv.byteLength));
  const uv = uintScratch.subarray(0, i);
  uintScratchViews.push(uv);
  uintScratchBytes.push(new Uint8Array(uv.buffer, uv.byteOffset, uv.byteLength));
}
const EMPTY_FLOAT32 = floatScratchViews[0];
const EMPTY_INT32 = intScratchViews[0];
const EMPTY_UINT32 = uintScratchViews[0];
const EMPTY_UINT8 = new Uint8Array(0);
let floatScratchBusy = false;
let intScratchBusy = false;
let uintScratchBusy = false;

/** Copies a typed-array byte view straight into the command buffer for `tryUniform*`. */
function copyTypedBytes(
  value: unknown,
  _expectedKind: number,
  _elemOffset: number,
  _elemCount: number,
  dst: Uint8Array,
  dstByteOffset: number,
): number {
  if (!(value instanceof Uint8Array)) return -1;
  const bytes = value.byteLength;
  if (dstByteOffset + bytes > dst.length) return -(bytes + 2);
  dst.set(value, dstByteOffset);
  return bytes;
}

function copyFloats(list: ArrayLike<number>, offset: number, length: number): Float32Array {
  length = elementCount(length);
  if (length <= 0) return EMPTY_FLOAT32;
  if (length <= UNIFORM_SCRATCH_SIZE && !floatScratchBusy) {
    const out = floatScratchViews[length];
    floatScratchBusy = true;
    try {
      for (let i = 0; i < length; i++) out[i] = Number(list[offset + i]) || 0;
    } finally {
      floatScratchBusy = false;
    }
    return out;
  }
  const out = new Float32Array(length);
  for (let i = 0; i < length; i++) out[i] = Number(list[offset + i]) || 0;
  return out;
}

function copyInts(list: ArrayLike<number>, offset: number, length: number): Int32Array {
  length = elementCount(length);
  if (length <= 0) return EMPTY_INT32;
  if (length <= UNIFORM_SCRATCH_SIZE && !intScratchBusy) {
    const out = intScratchViews[length];
    intScratchBusy = true;
    try {
      for (let i = 0; i < length; i++) out[i] = toInt(list[offset + i]);
    } finally {
      intScratchBusy = false;
    }
    return out;
  }
  const out = new Int32Array(length);
  for (let i = 0; i < length; i++) out[i] = toInt(list[offset + i]);
  return out;
}

function copyUints(list: ArrayLike<number>, offset: number, length: number): Uint32Array {
  length = elementCount(length);
  if (length <= 0) return EMPTY_UINT32;
  if (length <= UNIFORM_SCRATCH_SIZE && !uintScratchBusy) {
    const out = uintScratchViews[length];
    uintScratchBusy = true;
    try {
      for (let i = 0; i < length; i++) out[i] = toInt(list[offset + i]) >>> 0;
    } finally {
      uintScratchBusy = false;
    }
    return out;
  }
  const out = new Uint32Array(length);
  for (let i = 0; i < length; i++) out[i] = toInt(list[offset + i]) >>> 0;
  return out;
}

/** A float view of a uniform argument, honoring WebGL 2's element-counted sub-range. */
function floatView(values: unknown, srcOffset?: number, srcLength?: number): Float32Array {
  const list = values as ArrayLike<number> | null | undefined;
  if (!list || typeof list.length !== "number") return EMPTY_FLOAT32;
  const offset = Math.max(0, toIndex(srcOffset));
  const length =
    srcLength === undefined
      ? Math.max(0, list.length - offset)
      : Math.min(Math.max(0, toIndex(srcLength)), Math.max(0, list.length - offset));
  if (list instanceof Float32Array && offset === 0 && length === list.length) return list;
  const direct = unwrappedView(values, 4, "Float32Array", Float32Array);
  if (direct) return direct.subarray(offset, offset + length);
  return copyFloats(list, offset, length);
}

function intView(values: unknown, srcOffset?: number, srcLength?: number): Int32Array {
  const list = values as ArrayLike<number> | null | undefined;
  if (!list || typeof list.length !== "number") return EMPTY_INT32;
  const offset = Math.max(0, toIndex(srcOffset));
  const length =
    srcLength === undefined
      ? Math.max(0, list.length - offset)
      : Math.min(Math.max(0, toIndex(srcLength)), Math.max(0, list.length - offset));
  if (list instanceof Int32Array && offset === 0 && length === list.length) return list;
  const direct = unwrappedView(values, 4, "Int32Array", Int32Array);
  if (direct) return direct.subarray(offset, offset + length);
  return copyInts(list, offset, length);
}

function uintView(values: unknown, srcOffset?: number, srcLength?: number): Uint32Array {
  const list = values as ArrayLike<number> | null | undefined;
  if (!list || typeof list.length !== "number") return EMPTY_UINT32;
  const offset = Math.max(0, toIndex(srcOffset));
  const length =
    srcLength === undefined
      ? Math.max(0, list.length - offset)
      : Math.min(Math.max(0, toIndex(srcLength)), Math.max(0, list.length - offset));
  if (list instanceof Uint32Array && offset === 0 && length === list.length) return list;
  const direct = unwrappedView(values, 4, "Uint32Array", Uint32Array);
  if (direct) return direct.subarray(offset, offset + length);
  return copyUints(list, offset, length);
}

/** The element count and element size of a BufferSource argument, or null for other values. */
function sourceExtent(data: unknown): { elements: number; per: number } | null {
  if (data instanceof ArrayBuffer) return { elements: data.byteLength, per: 1 };
  if (typeof SharedArrayBuffer !== "undefined" && data instanceof SharedArrayBuffer) {
    return { elements: data.byteLength, per: 1 };
  }
  if (ArrayBuffer.isView(data)) {
    const per = elementBytesOf(data);
    return { elements: Math.floor(data.byteLength / per), per };
  }
  if (typeof data !== "object" || data === null) return null;
  const raw = unwrapBuffer(data);
  if (!raw) return null;
  const per = Math.max(1, Number(Reflect.get(data, "BYTES_PER_ELEMENT")) || 1);
  return { elements: Math.floor(raw.byteLength / per), per };
}

/** Validates a BufferSource sub-range; returns false and latches INVALID_VALUE when bad. */
function validateSourceRange(
  data: unknown,
  srcOffset: number | undefined,
  srcLength: number | undefined,
): boolean {
  if (srcOffset === undefined && srcLength === undefined) return true;
  const extent = sourceExtent(data);
  if (!extent) return true;
  const offset = srcOffset === undefined ? 0 : toIndex(srcOffset);
  const length = srcLength === undefined ? extent.elements - offset : toIndex(srcLength);
  return (
    offset >= 0 &&
    length >= 0 &&
    offset <= extent.elements &&
    offset + length <= extent.elements
  );
}

/** Validates a uniform array sub-range and returns its element range, or null when invalid. */
function uniformArrayRange(
  data: unknown,
  srcOffset: number | undefined,
  srcLength: number | undefined,
  components: number,
): { offset: number; length: number } | null {
  if (typeof data !== "object" || data === null) {
    throw new TypeError("Failed to execute 'uniform*': data is not of type 'Float32List'.");
  }
  let total: number | null = null;
  if (Array.isArray(data)) total = data.length;
  else if (ArrayBuffer.isView(data)) total = Math.floor(data.byteLength / elementBytesOf(data));
  else {
    const extent = sourceExtent(data);
    if (extent) total = extent.elements;
    else {
      const length = Reflect.get(data, "length");
      if (typeof length === "number" && Number.isFinite(length) && length >= 0) {
        total = Math.floor(length);
      }
    }
  }
  if (total === null) {
    throw new TypeError("Failed to execute 'uniform*': data is not of type 'Float32List'.");
  }
  const offset = srcOffset === undefined ? 0 : toIndex(srcOffset);
  const length = srcLength === undefined || toIndex(srcLength) === 0
    ? total - offset
    : toIndex(srcLength);
  if (offset < 0 || length < 0 || offset > total || offset + length > total) return null;
  if (length === 0 || length % components !== 0) return null;
  return { offset, length };
}

/** The bytes of a buffer or pixel argument, or null for `null` and for unusable values. */
function bytesOf(data: unknown, srcOffset?: number, srcLength?: number): Uint8Array | null {
  if (data === null || data === undefined) return null;
  if (data instanceof ArrayBuffer) {
    const offset = srcOffset === undefined ? 0 : toIndex(srcOffset);
    const start = offset < 0 ? data.byteLength : Math.min(offset, data.byteLength);
    const available = Math.max(0, data.byteLength - start);
    const wanted =
      srcLength === undefined
        ? available
        : Math.min(available, Math.max(0, toIndex(srcLength)));
    return new Uint8Array(data, start, wanted);
  }
  if (typeof SharedArrayBuffer !== "undefined" && data instanceof SharedArrayBuffer) {
    const offset = srcOffset === undefined ? 0 : toIndex(srcOffset);
    const start = offset < 0 ? data.byteLength : Math.min(offset, data.byteLength);
    const available = Math.max(0, data.byteLength - start);
    const wanted =
      srcLength === undefined
        ? available
        : Math.min(available, Math.max(0, toIndex(srcLength)));
    return new Uint8Array(data, start, wanted);
  }
  if (ArrayBuffer.isView(data)) {
    const view = data;
    const per = elementBytesOf(view);
    const rawOffset = srcOffset === undefined ? 0 : toIndex(srcOffset);
    const offset = rawOffset < 0 ? view.byteLength : rawOffset * per;
    const safeOffset = Math.min(offset, view.byteLength);
    const available = Math.max(0, view.byteLength - safeOffset);
    const wanted =
      srcLength === undefined
        ? available
        : Math.min(available, Math.max(0, toIndex(srcLength)) * per);
    return new Uint8Array(view.buffer, view.byteOffset + safeOffset, wanted);
  }
  if (typeof data === "object" && data !== null) {
    const raw = unwrapBuffer(data);
    if (raw) {
      const per = Number(Reflect.get(data, "BYTES_PER_ELEMENT")) || 1;
      const rawOffset = srcOffset === undefined ? 0 : toIndex(srcOffset);
      const offset = rawOffset < 0 ? raw.byteLength : rawOffset * per;
      const safeOffset = Math.min(offset, raw.byteLength);
      const available = Math.max(0, raw.byteLength - safeOffset);
      const wanted =
        srcLength === undefined
          ? available
          : Math.min(available, Math.max(0, toIndex(srcLength)) * per);
      return raw.subarray(safeOffset, safeOffset + wanted);
    }
  }
  if (Array.isArray(data)) {
    const out = new Uint8Array(data.length);
    for (let i = 0; i < data.length; i++) out[i] = toInt(data[i]) & 0xff;
    return out;
  }
  return null;
}

type ImageDataLike = { readonly width: number; readonly height: number; readonly data: unknown };

function imageDataOf(value: unknown): ImageDataLike | null {
  if (typeof value !== "object" || value === null) return null;
  const source = Reflect.get(value, "data");
  let data: unknown = source;
  if (!ArrayBuffer.isView(source)) {
    const raw = typeof source === "object" && source !== null ? unwrapBuffer(source) : null;
    if (!raw) return null;
    data = raw;
  }
  const width = Reflect.get(value, "width");
  const height = Reflect.get(value, "height");
  if (typeof width !== "number" || typeof height !== "number") return null;
  if (!(width > 0) || !(height > 0)) return null;
  return { width, height, data };
}

// Only HTML image sources are valid TexImageSource nodes; other elements such as <b> or <div>
// carry an _id too, so the WebIDL argument check has to look at the element tag.
function isDomTexImageSource(value: unknown): boolean {
  const target = unwrapDomSource(value);
  if (typeof target !== "object" || target === null) return false;
  let id: unknown;
  try {
    id = Reflect.get(target, "_id");
  } catch {
    return false;
  }
  if (typeof id !== "number" || id < 0) return false;
  let local: unknown;
  try {
    local = Reflect.get(target, "localName");
  } catch {
    return false;
  }
  if (typeof local !== "string") return true;
  const tag = local.toLowerCase();
  return tag === "canvas" || tag === "img" || tag === "video";
}

function isTexImageSource(value: unknown): boolean {
  return isDomTexImageSource(value) || isImageBitmap(value) || imageDataOf(value) !== null;
}

const IMAGE_BITMAP_TAG = "[object ImageBitmap]";

/** True for a page-realm ImageBitmap: the shim's class, or an object tagged as one. */
function isImageBitmap(value: unknown): value is object {
  if (typeof value !== "object" || value === null) return false;
  const ctor = ksGlobalByKey.ImageBitmap;
  if (typeof ctor === "function") {
    try {
      if (value instanceof ctor) return true;
    } catch {}
  }
  try {
    return Object.prototype.toString.call(value) === IMAGE_BITMAP_TAG;
  } catch {
    return false;
  }
}

/**
 * The straight RGBA8 pixels of an ImageBitmap. Its bytes live behind canvas2d's module-private
 * state, so draw it into a scratch 2D canvas and read that back; the canvas is cleared after.
 */
function bitmapPixels(bitmap: object): { width: number; height: number; data: Uint8Array } | null {
  const direct = readImageBitmapPixels(bitmap);
  if (direct) return direct;
  const width = Math.trunc(Number(Reflect.get(bitmap, "width")));
  const height = Math.trunc(Number(Reflect.get(bitmap, "height")));
  if (!(width > 0) || !(height > 0)) return null;
  const doc: unknown = ksGlobalByKey.document;
  if (typeof doc !== "object" || doc === null) return null;
  const create: unknown = Reflect.get(doc, "createElement");
  if (typeof create !== "function") return null;
  let canvas: unknown;
  try {
    canvas = Reflect.apply(create, doc, ["canvas"]);
  } catch {
    return null;
  }
  const id = nodeIdOf(canvas);
  try {
    if (typeof canvas !== "object" || canvas === null) return null;
    Reflect.set(canvas, "width", width);
    Reflect.set(canvas, "height", height);
    const getContext: unknown = Reflect.get(canvas, "getContext");
    if (typeof getContext !== "function") return null;
    const ctx: unknown = Reflect.apply(getContext, canvas, ["2d"]);
    if (typeof ctx !== "object" || ctx === null) return null;
    const draw: unknown = Reflect.get(ctx, "drawImage");
    if (typeof draw !== "function") return null;
    Reflect.apply(draw, ctx, [bitmap, 0, 0]);
    const read: unknown = Reflect.get(ctx, "getImageData");
    if (typeof read !== "function") return null;
    const image = imageDataOf(Reflect.apply(read, ctx, [0, 0, width, height]));
    if (!image) return null;
    const data = image.data;
    if (!ArrayBuffer.isView(data)) return null;
    return {
      width: image.width,
      height: image.height,
      data: new Uint8Array(data.buffer, data.byteOffset, data.byteLength),
    };
  } catch {
    return null;
  } finally {
    if (id >= 0) {
      try {
        dom.clearCanvasPixels(id);
      } catch {}
    }
  }
}

function unwrapDomSource(value: unknown): unknown {
  if (typeof value !== "object" || value === null) return value;
  const backing = Reflect.get(value, "__ksBackingCanvas");
  return typeof backing === "object" && backing !== null ? backing : value;
}

function nodeIdOf(value: unknown): number {
  const target = unwrapDomSource(value);
  if (typeof target !== "object" || target === null) return -1;
  const id = Reflect.get(target, "_id");
  return typeof id === "number" && id >= 0 ? id : -1;
}

// The wrapper kinds the Rust fast path decodes from `(kind << 28) | name`.
const HANDLE_KIND_LOCATION = 1;
const HANDLE_KIND_PROGRAM = 2;
const HANDLE_KIND_BUFFER = 3;
const HANDLE_KIND_TEXTURE = 4;
const HANDLE_KIND_VERTEX_ARRAY = 5;
const HANDLE_SHIFT = 28;
const HANDLE_NAME_MASK = (1 << HANDLE_SHIFT) - 1;

function encodeHandle(kind: number, name: number): number {
  return (kind << HANDLE_SHIFT) | (name & HANDLE_NAME_MASK);
}

/** The `(kind << 28) | name` a wrapper argument carries: -1 inactive, -2 not a wrapper. */
function extractHandle(value: unknown): number {
  if (value === null || value === undefined) return -1;
  if (value instanceof WebGLUniformLocation) {
    const location = WebGLUniformLocation.locationOf(value);
    return location >= 0 ? encodeHandle(HANDLE_KIND_LOCATION, location) : -2;
  }
  if (value instanceof WebGLProgram) {
    return encodeHandle(HANDLE_KIND_PROGRAM, WebGLObject.nameOf(value));
  }
  if (value instanceof WebGLBuffer)
    return encodeHandle(HANDLE_KIND_BUFFER, WebGLObject.nameOf(value));
  if (value instanceof WebGLTexture) {
    return encodeHandle(HANDLE_KIND_TEXTURE, WebGLObject.nameOf(value));
  }
  if (value instanceof WebGLVertexArrayObject) {
    return encodeHandle(HANDLE_KIND_VERTEX_ARRAY, WebGLObject.nameOf(value));
  }
  return -2;
}

// The extensions this shim answers with a real object; the wasm side may report more.
const EXTENSION_NAMES = [
  "OES_vertex_array_object",
  "ANGLE_instanced_arrays",
  "WEBGL_draw_buffers",
  "OES_texture_float",
  "OES_texture_half_float",
  "OES_texture_float_linear",
  "OES_texture_half_float_linear",
  "OES_element_index_uint",
  "OES_standard_derivatives",
  "EXT_shader_texture_lod",
  "EXT_frag_depth",
  "EXT_sRGB",
  "EXT_blend_minmax",
  "EXT_float_blend",
  "EXT_color_buffer_float",
  "EXT_color_buffer_half_float",
  "WEBGL_color_buffer_float",
  "WEBGL_depth_texture",
  "WEBGL_lose_context",
  "WEBGL_debug_renderer_info",
  "EXT_texture_filter_anisotropic",
  "WEBGL_compressed_texture_s3tc",
  "WEBGL_compressed_texture_s3tc_srgb",
  "EXT_texture_compression_rgtc",
];

// WebGL 2 promotes these to core, so a WebGL 2 context answers null for them.
const WEBGL1_ONLY_EXTENSIONS = new Set([
  "oes_vertex_array_object",
  "angle_instanced_arrays",
  "webgl_draw_buffers",
  "oes_texture_float",
  "oes_texture_half_float",
  "oes_texture_half_float_linear",
  "oes_element_index_uint",
  "oes_standard_derivatives",
  "ext_shader_texture_lod",
  "ext_frag_depth",
  "ext_srgb",
  "ext_blend_minmax",
  "webgl_depth_texture",
  "webgl_color_buffer_float",
]);

// The one extension WebGL 2 adds; a WebGL 1 context answers null for it.
const WEBGL2_ONLY_EXTENSIONS = new Set(["ext_color_buffer_float"]);

/** Whether `name` exists in this WebGL version; both sets hold lowercase names. */
function extensionAllowed(name: string, webgl2: boolean): boolean {
  const key = name.toLowerCase();
  return webgl2 ? !WEBGL1_ONLY_EXTENSIONS.has(key) : !WEBGL2_ONLY_EXTENSIONS.has(key);
}

interface QueryState {
  target: number;
  active: boolean;
  available: boolean;
  result: number;
}

interface SyncState {
  signaled: boolean;
  deleted: boolean;
}

// The state and primitives both context interfaces share. WebGL 2 is a separate class, which
// cannot read this class's #private fields, so it reaches them through this record.
interface WebGlShared {
  readonly id: number;
  readonly cmd: WebGlCmdBuf;
  readonly lost: boolean;
  readonly live: Set<object>;
  readonly everBound: WeakSet<object>;
  readonly samplers: Map<number, WebGLSampler | null>;
  readonly samplerState: WeakMap<WebGLSampler, Map<number, number>>;
  readonly uniformBuffers: Map<number, WebGLBuffer | null>;
  readonly bufferSizes: WeakMap<WebGLBuffer, number>;
  hasExt(name: string): boolean;
  boundBufferFor(target: number): WebGLBuffer | null;
  allowBufferBinding(buffer: WebGLBuffer | null, targetKind: "element" | "other"): boolean;
  recordBufferBinding(target: number, id: number): void;
  ensureSize(): void;
  attribBuffer(): WebGLBuffer | null;
  vertexArray: WebGLVertexArrayObject | null;
  transformFeedback: WebGLTransformFeedback | null;
  syncReady(): boolean;
  markDrawn(): void;
  create(kind: number, extra: number): number;
  destroy(object: unknown, kind: number): void;
  deleteTarget<T extends WebGLObject>(
    value: unknown,
    ctor: WebGlObjectClass<T>,
    method: string,
  ): T | null;
  register<T extends object>(object: T): T;
  track<T extends WebGLObject>(object: T): T;
  destroyChecked(object: unknown, kind: number): boolean;
  objectForId(id: number): WebGLObject | null;
  requireOwned(object: WebGLObject): boolean;
  linkedProgram(program: unknown, method: string): WebGLProgram | null;
  beginQuery(target: number, query: WebGLQuery): void;
  endQuery(target: number): void;
  queryParameter(query: WebGLQuery, pname: number): unknown;
  deleteQuery(query: WebGLQuery): void;
  getQuery(target: number, pname: number): WebGLQuery | null;
  isQueryLive(query: WebGLQuery): boolean;
  fenceSync(condition: number, flags: number): WebGLSync | null;
  deleteSync(sync: WebGLSync): void;
  isSync(sync: WebGLSync): boolean;
  clientWaitSync(sync: WebGLSync, flags: number, timeout: number): number;
  waitSync(sync: WebGLSync, flags: number, timeout: number): void;
  getSyncParameter(sync: WebGLSync, pname: number): unknown;
  attrib(index: number): AttribState | null;
  recordAttachment(
    target: number,
    attachment: number,
    kind: FramebufferAttachmentKind,
    object: WebGLTexture | WebGLRenderbuffer | null,
  ): void;
  attachmentRecord(target: number, attachment: number): TrackedAttachment | null;
  noteTextureAllocation(
    target: number,
    width: number,
    height: number,
    depth?: number,
    levels?: number,
  ): void;
  forget(object: unknown): void;
  createVertexArray(): WebGLVertexArrayObject | null;
  deleteVertexArray(array: unknown): void;
  isVertexArray(array: unknown): boolean;
  bindVertexArray(array: unknown): void;
  drawArraysInstanced(mode: number, first: number, count: number, instanceCount: number): void;
  drawElementsInstanced(
    mode: number,
    count: number,
    type: number,
    offset: number,
    instanceCount: number,
  ): void;
  vertexAttribDivisor(index: number, divisor: number): void;
  drawBuffers(buffers: ArrayLike<number>): void;
  validateUniformLocation(location: unknown): number | null;
  upload(
    target: number,
    level: number,
    internalFormat: number,
    format: number,
    type: number,
    sub: boolean,
    x: number,
    y: number,
    source: unknown,
    width?: number,
    height?: number,
    depth?: number,
    z?: number,
    is3d?: boolean,
  ): void;
  texPbo(
    is3d: boolean,
    isSub: boolean,
    target: number,
    level: number,
    internalFormat: number,
    x: number,
    y: number,
    z: number,
    width: number,
    height: number,
    depth: number,
    format: number,
    type: number,
    offset: number,
  ): void;
  recordError(code: number): void;
}

// Reads a context's private shared state for WebGL 2. Contexts are built from the base class, so
// a private member of the WebGL 2 class would be missing on them.
let stateOf: (context: WebGlContextBase) => WebGlShared;

// The shared implementation: every WebGL 1 method and the state both interfaces need. The WebGL 2
// interface is a sibling that adds the methods WebGL 1 only exposes through extensions.
class WebGlContextBase {
  static {
    stateOf = (context) => (context.#shared ??= context.#makeShared());
  }

  #id: number;
  #canvas: WebGLCanvasHost;
  #webgl2: boolean;
  #cmd: WebGlCmdBuf;
  #width = 0;
  #height = 0;
  #lost = false;
  #restoreAllowed = false;
  #restoreQueued = false;
  #drawn = false;
  #maxBackingSideValue = 0;
  #mipmapHint: number = C1.DONT_CARE;
  #derivativeHint: number = C1.DONT_CARE;
  // One CONTEXT_LOST_WEBGL is owed to the page after the context dies, then getError is clean.
  #lostErrorPending = false;
  // First GL error latched on the shim side before reaching Rust (e.g. non-zero border).
  #pendingError = 0;
  #attrs: Record<string, unknown>;
  #extensions = new Map<string, object | null>();
  #live = new Set<object>();
  // Wrappers this context deleted, so a repeat delete stays quiet and reuse reports an error.
  #deleted = new WeakSet<object>();
  // Handles bound at least once, matching GL's IsBuffer/IsTexture/IsFramebuffer/IsRenderbuffer.
  #everBound = new WeakSet<object>();
  #textureSlots = new WeakMap<WebGLTexture, number>();
  #timer: ReturnType<typeof setTimeout> | null = null;
  // The wrappers this context created, so a GL name read back from Rust maps to its object.
  #handlesById = new Map<number, WebGLObject>();
  // Texture and renderbuffer GL names overlap, so each kind keeps its own handle index.
  #textures = new Map<number, WebGLTexture>();
  #renderbuffers = new Map<number, WebGLRenderbuffer>();
  // Attachments kept per framebuffer so a deleted object's wrapper survives while attached.
  #attachments = new Map<WebGLFramebuffer, Map<number, TrackedAttachment>>();
  // Deleted objects Rust must keep alive until the last framebuffer detaches them.
  #pendingDeletes = new Map<WebGLObject, number>();
  // Approximate storage bytes of each texture, for the deferred-delete budget.
  #textureBytes = new WeakMap<WebGLTexture, number>();
  #pendingDeleteBytes = 0;
  #framebuffer: WebGLFramebuffer | null = null;
  #readFramebuffer: WebGLFramebuffer | null = null;
  #defaultDrawBuffer: number = C1.BACK;
  #renderbuffer: WebGLRenderbuffer | null = null;
  #vertexArray: WebGLVertexArrayObject | null = null;
  #transformFeedback: WebGLTransformFeedback | null = null;
  #activeQueries = new Map<number, WebGLQuery>();
  #queryTarget = new WeakMap<WebGLQuery, number>();
  #queryStates = new WeakMap<WebGLQuery, QueryState>();
  #syncState = new WeakMap<WebGLSync, SyncState>();
  #samplers = new Map<number, WebGLSampler | null>();
  #samplerState = new WeakMap<WebGLSampler, Map<number, number>>();
  #uniformBuffers = new Map<number, WebGLBuffer | null>();
  #bufferKind = new WeakMap<WebGLBuffer, "element" | "other">();
  #bufferSizes = new WeakMap<WebGLBuffer, number>();
  // The ARRAY_BUFFER binding this context saw. getVertexAttrib reads live Rust state, so the
  // shadow only backs a mock bridge that lacks webglGetVertexAttrib.
  #arrayBuffer: WebGLBuffer | null = null;
  #attribs: AttribState[] = [];
  #clearColorValue = [0, 0, 0, 0];
  #blendColorValue = [0, 0, 0, 0];
  #depthRangeValue = [0, 1];
  // Shadow GL state for skipping redundant commands. Rust holds the authoritative copy; the
  // Boa fast-path flush and context loss invalidate these so a stale shadow can never skip.
  #capsKnown: number = 0;
  #capsEnabled: number = 0;
  #viewportX = SHADOW_UNKNOWN;
  #viewportY = SHADOW_UNKNOWN;
  #viewportW = SHADOW_UNKNOWN;
  #viewportH = SHADOW_UNKNOWN;
  #scissorX = SHADOW_UNKNOWN;
  #scissorY = SHADOW_UNKNOWN;
  #scissorW = SHADOW_UNKNOWN;
  #scissorH = SHADOW_UNKNOWN;
  #colorMask: number = 0xf;
  #depthMask: boolean | null = true;
  #depthFunc: number = C1.LESS;
  #cullFace: number = C1.BACK;
  #frontFace: number = C1.CCW;
  #blendSrcRgb: number = C1.ONE;
  #blendDstRgb: number = C1.ZERO;
  #blendSrcAlpha: number = C1.ONE;
  #blendDstAlpha: number = C1.ZERO;
  #blendEqRgb: number = C1.FUNC_ADD;
  #blendEqAlpha: number = C1.FUNC_ADD;
  #activeTexture: number = C1.TEXTURE0;
  #program: number = 0;
  #vaoId: number = 0;
  #boundTextures = new Map<number, number>();
  #boundBuffers = new Map<number, number>();
  #bufferUsage = new WeakMap<WebGLBuffer, number>();
  #pixelStore = new Map<number, number>();
  #linkedPrograms = new WeakSet<object>();
  #programLinkGen = new WeakMap<WebGLProgram, number>();
  #ownedPrograms = new WeakSet<WebGLProgram>();
  #linkGeneration = 0;
  #currentProgram: WebGLProgram | null = null;
  #shaderSources = new WeakMap<object, string>();
  #shaderTypes = new WeakMap<object, number>();
  #programShaders = new WeakMap<WebGLProgram, Set<WebGLShader>>();
  #shaderPrograms = new WeakMap<WebGLShader, Set<WebGLProgram>>();
  #deletedShaders = new WeakSet<WebGLShader>();
  #deletedPrograms = new WeakSet<WebGLProgram>();
  #unpackColorspaceConversion: number = C1.BROWSER_DEFAULT_WEBGL;
  #drawingBufferColorSpace: WebGLColorSpace = "srgb";
  #unpackColorSpace: WebGLColorSpace = "srgb";
  #drawingBufferFormatValue: number = C2.RGBA8;
  #storageWidth: number | null = null;
  #storageHeight: number | null = null;
  #pushNow: () => void;
  #fastFlush: () => void;
  #fastMarkDrawn: () => void;
  #shared: WebGlShared | null = null;

  constructor(
    token: symbol,
    canvas: WebGLCanvasHost,
    attrs: Record<string, unknown>,
    webgl2: boolean,
  ) {
    if (token !== CTOR) throw new TypeError("Illegal constructor");
    this.#canvas = canvas;
    this.#id = canvas._id;
    this.#webgl2 = webgl2;
    this.#attrs = attrs;
    this.#drawingBufferFormatValue = attrs.alpha === false ? C2.RGB8 : C2.RGBA8;
    this.#cmd = new WebGlCmdBuf((bytes) => {
      if (this.#lost) return;
      let rc = 0;
      try {
        rc = bridge().webglExec(this.#id, bytes) | 0;
      } catch {
        return;
      }
      // -1: Rust no longer holds the context; -3: it dropped it after a panic or a bad command.
      if (rc === -1 || rc === -3) this.#loseContext();
    });
    this.#pushNow = () => {
      if (this.#timer !== null) {
        try {
          clearTimeout(this.#timer);
        } catch {}
        this.#timer = null;
      }
      getInternalState().pendingCanvasPushes.delete(this.#pushNow);
      if (!this.#drawn) return;
      this.#present();
    };
    // The Boa fast path runs whitelisted calls directly in wasm, flushing V8's queued bytes
    // and resizing first. Keep the closures on `this` so Rust's WeakRefs outlive minor GCs.
    this.#fastFlush = () => {
      this.#invalidateStateShadows();
      this.#ensureSize();
      this.#flush();
    };
    this.#fastMarkDrawn = () => this.#markDrawn();
    try {
      bridge().webglBindFastPath?.(
        this,
        this.#id,
        this.#fastFlush,
        this.#fastMarkDrawn,
        extractHandle,
      );
    } catch {}
  }

  /** The canvas this context draws into. */
  get canvas(): WebGLCanvasHost {
    return this.#canvas;
  }

  get drawingBufferWidth(): number {
    this.#ensureSize();
    return this.#width;
  }

  get drawingBufferHeight(): number {
    this.#ensureSize();
    return this.#height;
  }

  get drawingBufferFormat(): number {
    return this.#drawingBufferFormatValue;
  }

  get drawingBufferColorSpace(): WebGLColorSpace {
    return this.#drawingBufferColorSpace;
  }

  set drawingBufferColorSpace(value: string) {
    this.#drawingBufferColorSpace = webGLColorSpaceOf(value);
  }

  get unpackColorSpace(): WebGLColorSpace {
    return this.#unpackColorSpace;
  }

  set unpackColorSpace(value: string) {
    this.#unpackColorSpace = webGLColorSpaceOf(value);
  }

  // Sized-format drawing buffer allocation; unsupported formats are INVALID_ENUM.
  drawingBufferStorage(sizedFormat: number, width: number, height: number): void {
    const lost = this.#lost;
    const maxSide = this.#maxBackingSide();
    const format = toInt(sizedFormat);
    const floatFormat = DRAWING_BUFFER_FLOAT_FORMATS.has(format);
    const allowed =
      (DRAWING_BUFFER_STORAGE_FORMATS.has(format) &&
        (format !== C2.SRGB8_ALPHA8 || this.#webgl2 || this.#hasExt("ext_srgb"))) ||
      (floatFormat && this.#hasExt("ext_color_buffer_float"));
    if (!allowed) {
      this.#setError(C1.INVALID_ENUM);
      return;
    }
    if (this.#attrs.alpha === false && format !== C2.RGB8) {
      this.#setError(C1.INVALID_OPERATION);
      return;
    }
    const rawWidth = Number(width);
    const rawHeight = Number(height);
    if (
      !Number.isFinite(rawWidth) ||
      !Number.isFinite(rawHeight) ||
      rawWidth < 0 ||
      rawHeight < 0
    ) {
      this.#setError(C1.INVALID_VALUE);
      return;
    }
    const storageWidth = Math.trunc(rawWidth);
    const storageHeight = Math.trunc(rawHeight);
    if (storageWidth > maxSide || storageHeight > maxSide) {
      this.#setError(C1.INVALID_VALUE);
      return;
    }
    if (lost) return;
    this.#flush();
    this.#drawingBufferFormatValue = format;
    this.#storageWidth = Math.max(1, storageWidth);
    this.#storageHeight = Math.max(1, storageHeight);
    this.#width = this.#storageWidth;
    this.#height = this.#storageHeight;
    this.#invalidateSizedShadows();
    try {
      const handle = bridge();
      if (typeof handle.webglDrawingBufferStorage === "function") {
        handle.webglDrawingBufferStorage(this.#id, format, this.#width, this.#height);
      } else {
        handle.webglResize(this.#id, this.#width, this.#height);
      }
    } catch {}
  }

  // ---- internals --------------------------------------------------------

  // The largest backing side Rust's `MAX_VIEWPORT_DIMS` allows, queried once per context.
  #maxBackingSide(): number {
    if (this.#maxBackingSideValue > 0) return this.#maxBackingSideValue;
    let side = MAX_DRAWING_BUFFER_DIM;
    try {
      const raw = bridge().webglGetParameter(this.#id, C1.MAX_RENDERBUFFER_SIZE);
      const value = typeof raw === "number" ? raw | 0 : 0;
      if (value > 0) side = Math.min(MAX_DRAWING_BUFFER_DIM, value);
    } catch {}
    this.#maxBackingSideValue = side;
    return side;
  }

  #ensureSize(): void {
    const maxSide = this.#maxBackingSide();
    const width =
      this.#storageWidth ?? Math.min(maxSide, canvasAxisDimension(this.#canvas.width, 300));
    const height =
      this.#storageHeight ?? Math.min(maxSide, canvasAxisDimension(this.#canvas.height, 150));
    if (width === this.#width && height === this.#height) return;
    this.#width = width;
    this.#height = height;
    if (this.#lost) return;
    this.#invalidateSizedShadows();
    try {
      bridge().webglResize(this.#id, width, height);
    } catch {}
  }

  // Rust `resize` resets the viewport and scissor boxes to the new drawing-buffer size.
  #invalidateSizedShadows(): void {
    this.#viewportX = SHADOW_UNKNOWN;
    this.#viewportY = SHADOW_UNKNOWN;
    this.#viewportW = SHADOW_UNKNOWN;
    this.#viewportH = SHADOW_UNKNOWN;
    this.#scissorX = SHADOW_UNKNOWN;
    this.#scissorY = SHADOW_UNKNOWN;
    this.#scissorW = SHADOW_UNKNOWN;
    this.#scissorH = SHADOW_UNKNOWN;
  }

  // Drops every cached state shadow so the next call of each kind re-emits to Rust.
  #invalidateStateShadows(): void {
    this.#capsKnown = 0;
    this.#invalidateSizedShadows();
    this.#colorMask = -1;
    this.#depthMask = null;
    this.#depthFunc = SHADOW_UNKNOWN;
    this.#cullFace = SHADOW_UNKNOWN;
    this.#frontFace = SHADOW_UNKNOWN;
    this.#blendSrcRgb = SHADOW_UNKNOWN;
    this.#blendDstRgb = SHADOW_UNKNOWN;
    this.#blendSrcAlpha = SHADOW_UNKNOWN;
    this.#blendDstAlpha = SHADOW_UNKNOWN;
    this.#blendEqRgb = SHADOW_UNKNOWN;
    this.#blendEqAlpha = SHADOW_UNKNOWN;
    this.#activeTexture = SHADOW_UNKNOWN;
    this.#program = SHADOW_UNKNOWN;
    this.#currentProgram = null;
    this.#vaoId = SHADOW_UNKNOWN;
    this.#arrayBuffer = null;
    if (this.#boundTextures.size > 0) this.#boundTextures.clear();
    if (this.#boundBuffers.size > 0) this.#boundBuffers.clear();
    if (this.#pixelStore.size > 0) this.#pixelStore.clear();
  }

  #activeUnit(): number {
    const unit = this.#activeTexture - C1.TEXTURE0;
    return unit >= 0 && unit < MAX_SAMPLERS ? unit : -1;
  }

  #flush(): void {
    if (this.#lost) {
      this.#cmd.reset();
      return;
    }
    this.#cmd.flush();
  }

  #flushSized(): void {
    this.#ensureSize();
    this.#flush();
  }

  // Flushes queued commands before a call that reads wasm state or bypasses the queue.
  #syncReady(): boolean {
    this.#ensureSize();
    if (this.#lost) {
      this.#cmd.reset();
      return false;
    }
    this.#cmd.flush();
    return true;
  }

  #b(): WebGlCmdBuf {
    return this.#cmd;
  }

  // The Boa fast path for a uniform vector or matrix: the proxy's bytes go straight into the
  // command buffer, so no element is ever read through a property trap.
  #boaFloats(
    op: number,
    location: number,
    transpose: number,
    data: unknown,
    srcOffset?: number,
    srcLength?: number,
  ): boolean {
    if (!isBoaArgument(data)) return false;
    return this.#b().tryUniformFloats(
      copyBoaPayload,
      op,
      location,
      transpose,
      data,
      boaElemOffset(srcOffset),
      boaElemCount(srcLength),
    );
  }

  // The same fast path for the integer vectors, whose elements are Int32Array values.
  #boaInts(
    op: number,
    location: number,
    data: unknown,
    srcOffset?: number,
    srcLength?: number,
  ): boolean {
    if (!isBoaArgument(data)) return false;
    return this.#b().tryUniformInts(
      copyBoaPayload,
      op,
      location,
      data,
      boaElemOffset(srcOffset),
      boaElemCount(srcLength),
    );
  }

  // The record a WebGL 2 context reads the shared state through. Every member stays lazy, so the
  // record is built on first use and always reads the live field.
  #makeShared(): WebGlShared {
    const self = this;
    return {
      get id() {
        return self.#id;
      },
      get cmd() {
        return self.#b();
      },
      get lost() {
        return self.#lost;
      },
      ensureSize: () => self.#ensureSize(),
      get live() {
        return self.#live;
      },
      get everBound() {
        return self.#everBound;
      },
      get samplers() {
        return self.#samplers;
      },
      get samplerState() {
        return self.#samplerState;
      },
      get uniformBuffers() {
        return self.#uniformBuffers;
      },
      get bufferSizes() {
        return self.#bufferSizes;
      },
      hasExt: (name) => self.#hasExt(name),
      boundBufferFor: (target) => self.#boundBufferFor(target),
      allowBufferBinding: (buffer, targetKind) => self.#allowBufferBinding(buffer, targetKind),
      recordBufferBinding: (target, id) => {
        self.#boundBuffers.set(target >>> 0, id | 0);
      },
      attribBuffer: () => self.#attribBuffer(),
      get vertexArray() {
        return self.#vertexArray;
      },
      set vertexArray(value) {
        self.#vertexArray = value;
      },
      get transformFeedback() {
        return self.#transformFeedback;
      },
      set transformFeedback(value) {
        self.#transformFeedback = value;
      },
      syncReady: () => self.#syncReady(),
      markDrawn: () => self.#markDrawn(),
      create: (kind, extra) => self.#create(kind, extra),
      destroy: (object, kind) => self.#destroy(object, kind),
      deleteTarget: <T extends WebGLObject>(
        value: unknown,
        ctor: WebGlObjectClass<T>,
        method: string,
      ) => self.#deleteTarget(value, ctor, method),
      register: <T extends object>(object: T) => self.#register(object),
      track: <T extends WebGLObject>(object: T) => self.#track(object),
      destroyChecked: (object, kind) => self.#destroyChecked(object, kind),
      objectForId: (id) => self.#handlesById.get(id) ?? null,
      requireOwned: (object) => self.#requireOwned(object),
      linkedProgram: (program, method) => self.#linkedProgram(program, method),
      beginQuery: (target, query) => self.#beginQuery(target, query),
      endQuery: (target) => self.#endQuery(target),
      queryParameter: (query, pname) => self.#queryParameter(query, pname),
      deleteQuery: (query) => self.#deleteQuery(query),
      getQuery: (target, pname) => self.#getQuery(target, pname),
      isQueryLive: (query) =>
        self.#live.has(query) && !self.#deleted.has(query) && self.#queryTarget.has(query),
      fenceSync: (condition, flags) => self.#fenceSync(condition, flags),
      deleteSync: (sync) => self.#deleteSync(sync),
      isSync: (sync) => self.#isSync(sync),
      clientWaitSync: (sync, flags, timeout) => self.#clientWaitSync(sync, flags, timeout),
      waitSync: (sync, flags, timeout) => self.#waitSync(sync, flags, timeout),
      getSyncParameter: (sync, pname) => self.#getSyncParameter(sync, pname),
      attrib: (index) => self.#attrib(index),
      recordAttachment: (target, attachment, kind, object) =>
        self.#recordAttachment(target, attachment, kind, object),
      attachmentRecord: (target, attachment) => self.#attachmentRecordFor(target, attachment),
      noteTextureAllocation: (target, width, height, depth, levels) =>
        self.#noteTextureAllocation(target, width, height, depth, levels),
      forget: (object) => self.#forget(object),
      createVertexArray: () => self.#createVertexArray(),
      deleteVertexArray: (array) => self.#deleteVertexArray(array),
      isVertexArray: (array) => self.#isVertexArray(array),
      bindVertexArray: (array) => self.#bindVertexArray(array),
      drawArraysInstanced: (mode, first, count, instanceCount) =>
        self.#drawArraysInstanced(mode, first, count, instanceCount),
      drawElementsInstanced: (mode, count, type, offset, instanceCount) =>
        self.#drawElementsInstanced(mode, count, type, offset, instanceCount),
      vertexAttribDivisor: (index, divisor) => self.#vertexAttribDivisor(index, divisor),
      drawBuffers: (buffers) => self.#drawBuffers(buffers),
      validateUniformLocation: (location) => self.#validateUniformLocation(location),
      upload: (
        target,
        level,
        internalFormat,
        format,
        type,
        sub,
        x,
        y,
        source,
        width,
        height,
        depth,
        z,
        is3d,
      ) =>
        self.#upload(
          target,
          level,
          internalFormat,
          format,
          type,
          sub,
          x,
          y,
          source,
          width,
          height,
          depth,
          z,
          is3d,
        ),
      texPbo: (
        is3d,
        isSub,
        target,
        level,
        internalFormat,
        x,
        y,
        z,
        width,
        height,
        depth,
        format,
        type,
        offset,
      ) =>
        self.#texPbo(
          is3d,
          isSub,
          target,
          level,
          internalFormat,
          x,
          y,
          z,
          width,
          height,
          depth,
          format,
          type,
          offset,
        ),
      recordError: (code) => self.#setError(code),
    };
  }

  #isLive(): boolean {
    const entry = canvas2dCache.get(this.#id);
    return !!entry && entry.deref() === this.#canvas;
  }

  #present(): void {
    this.#ensureSize();
    this.#flush();
    if (this.#lost) return;
    let rc = 0;
    try {
      rc = bridge().webglPresent(this.#id, false) | 0;
      if (rc === -3) {
        this.#loseContext();
      } else {
        // Only a connected canvas is composited; a detached one keeps its drawing buffer.
        if (this.#canvas.isConnected !== false) bridge().webglEndFrame(this.#id);
        this.#drawn = false;
      }
    } catch {}
    if (this.#lost) return;
    bumpPaintNeutral(this.#id);
  }

  #markDrawn(): void {
    if (this.#drawn && this.#timer !== null) return;
    this.#drawn = true;
    try {
      const pending = getInternalState().pendingCanvasPushes;
      if (!pending.has(this.#pushNow)) {
        pending.add(this.#pushNow);
        bumpPaintNeutral();
      }
    } catch {}
    if (this.#timer !== null) return;
    const wait = pushMinIntervalMs();
    try {
      this.#timer = setTimeout(() => {
        this.#timer = null;
        this.#pushNow();
      }, wait);
    } catch {
      this.#pushNow();
    }
  }

  #create(kind: number, extra: number): number {
    if (!this.#syncReady()) return 0;
    try {
      return bridge().webglCreateObject(this.#id, kind, extra) | 0;
    } catch {
      return 0;
    }
  }

  #register<T extends object>(object: T): T {
    this.#live.add(object);
    return object;
  }

  // Registers a named wrapper in the live set and in the GL-name index Rust queries use.
  #track<T extends WebGLObject>(object: T): T {
    const name = WebGLObject.nameOf(object);
    if (name > 0) this.#handlesById.set(name, object);
    return this.#register(object);
  }

  // Textures and renderbuffers answer framebuffer-attachment queries by their own GL name.
  #trackTexture(texture: WebGLTexture): WebGLTexture {
    const name = WebGLObject.nameOf(texture);
    if (name > 0) this.#textures.set(name, texture);
    return this.#track(texture);
  }

  #trackRenderbuffer(renderbuffer: WebGLRenderbuffer): WebGLRenderbuffer {
    const name = WebGLObject.nameOf(renderbuffer);
    if (name > 0) this.#renderbuffers.set(name, renderbuffer);
    return this.#register(renderbuffer);
  }

  // Foreign objects are INVALID_OPERATION; same-context deleted ones keep their GL name.
  #requireOwned(object: WebGLObject): boolean {
    if (this.#live.has(object) || this.#deleted.has(object)) return true;
    this.#setError(C1.INVALID_OPERATION);
    return false;
  }

  // A linked, live program owned by this context, or null with the GL error it implies.
  #linkedProgram(program: unknown, method: string): WebGLProgram | null {
    const owned = webGlObjectArg(program, WebGLProgram, method);
    if (!this.#syncReady()) return null;
    if (!this.#requireOwned(owned)) return null;
    if (!this.#live.has(owned)) {
      this.#setError(C1.INVALID_VALUE);
      return null;
    }
    if (!this.#linkedPrograms.has(owned)) {
      this.#setError(C1.INVALID_OPERATION);
      return null;
    }
    return owned;
  }

  // Shared getActiveAttrib/getActiveUniform lookup; out-of-range indices and unlinked or deleted
  // programs report INVALID_VALUE per GLES 3.0 §2.11.4.
  #activeInfo(
    program: unknown,
    index: number,
    method: "getActiveAttrib" | "getActiveUniform",
  ): WebGLActiveInfo | null {
    const ownedProgram = webGlObjectArg(program, WebGLProgram, method);
    if (!this.#syncReady()) return null;
    if (!this.#requireOwned(ownedProgram)) return null;
    if (!this.#live.has(ownedProgram) || !this.#linkedPrograms.has(ownedProgram)) {
      this.#setError(C1.INVALID_VALUE);
      return null;
    }
    const at = toInt(index);
    if (at < 0) {
      this.#setError(C1.INVALID_VALUE);
      return null;
    }
    const handle = bridge();
    try {
      const info =
        method === "getActiveAttrib"
          ? handle.webglGetActiveAttrib(this.#id, WebGLObject.nameOf(ownedProgram), at)
          : handle.webglGetActiveUniform(this.#id, WebGLObject.nameOf(ownedProgram), at);
      if (info) return new WebGLActiveInfo(CTOR, info.name, info.size, info.type);
    } catch {
      return null;
    }
    this.#setError(C1.INVALID_VALUE);
    return null;
  }

  // The object a nullable `delete*` call owns, or null for null, undefined, and repeat deletes.
  #deleteTarget<T extends WebGLObject>(
    value: unknown,
    ctor: WebGlObjectClass<T>,
    method: string,
  ): T | null {
    const object = webGlNullableObjectArg(value, ctor, method);
    if (object === null) return null;
    if (!this.#live.has(object)) {
      if (!this.#deleted.has(object)) this.#setError(C1.INVALID_OPERATION);
      return null;
    }
    return object;
  }

  // Drops a wrapper from the live set and the GL-name indexes without a wasm delete call.
  #forget(object: unknown): void {
    if (!(object instanceof WebGLObject)) return;
    this.#live.delete(object);
    this.#deleted.add(object);
    const name = WebGLObject.nameOf(object);
    if (name <= 0) return;
    if (this.#handlesById.get(name) === object) this.#handlesById.delete(name);
    if (object instanceof WebGLTexture && this.#textures.get(name) === object) {
      this.#textures.delete(name);
    }
    if (object instanceof WebGLRenderbuffer && this.#renderbuffers.get(name) === object) {
      this.#renderbuffers.delete(name);
    }
  }

  #isAttached(object: WebGLObject): boolean {
    for (const entries of this.#attachments.values()) {
      for (const record of entries.values()) {
        if (record.object === object) return true;
      }
    }
    return false;
  }

  #deleteFromBackend(object: WebGLObject, kind: number): void {
    const name = WebGLObject.nameOf(object);
    if (name <= 0) return;
    try {
      bridge().webglDeleteObject(this.#id, kind, name);
    } catch {}
  }

  #textureByteCost(object: WebGLObject): number {
    if (!(object instanceof WebGLTexture)) return 0;
    return this.#textureBytes.get(object) ?? 0;
  }

  #estimateTextureBytes(width: number, height: number, depth: number, levels = 1): number {
    const w = Math.max(0, toInt(width));
    const h = Math.max(0, toInt(height));
    const d = Math.max(0, toInt(depth));
    const count = Math.max(1, toInt(levels));
    const bytes = w * h * d * 4 * count;
    return Number.isFinite(bytes) && bytes > 0 ? Math.min(bytes, Number.MAX_SAFE_INTEGER) : 0;
  }

  // Tracks an upload's estimated storage on the bound texture for the deferred-delete budget.
  #noteTextureAllocation(
    target: number,
    width: number,
    height: number,
    depth = 1,
    levels = 1,
  ): void {
    const slot = uploadTextureSlot(target);
    if (slot < 0) return;
    const unit = this.#activeUnit();
    if (unit < 0) return;
    const id = this.#boundTextures.get(unit * 4 + slot);
    if (!id) return;
    const texture = this.#textures.get(id);
    if (!texture) return;
    const bytes = this.#estimateTextureBytes(width, height, depth, levels);
    if (bytes > (this.#textureBytes.get(texture) ?? 0)) {
      this.#textureBytes.set(texture, bytes);
    }
  }

  #removeAttachmentRecords(object: WebGLObject): void {
    for (const [fbo, entries] of [...this.#attachments]) {
      let removed = false;
      for (const [key, record] of [...entries]) {
        if (record.object !== object) continue;
        entries.delete(key);
        removed = true;
      }
      if (removed && entries.size === 0) this.#attachments.delete(fbo);
    }
  }

  // Releases the oldest deferred texture when deferred attachment storage passes the budget.
  #trimPendingDeletes(keep: WebGLObject): void {
    while (this.#pendingDeletes.size > 1 && this.#pendingDeleteBytes > DEFERRED_DELETE_BYTES) {
      let victim: WebGLObject | null = null;
      let kind = 0;
      let cost = 0;
      for (const [object, objectKind] of this.#pendingDeletes) {
        if (object === keep) continue;
        const objectCost = this.#textureByteCost(object);
        if (objectCost === 0) continue;
        victim = object;
        kind = objectKind;
        cost = objectCost;
        break;
      }
      if (victim === null) return;
      this.#pendingDeletes.delete(victim);
      this.#pendingDeleteBytes = Math.max(0, this.#pendingDeleteBytes - cost);
      this.#removeAttachmentRecords(victim);
      if (this.#syncReady()) this.#deleteFromBackend(victim, kind);
    }
  }

  // An attached deleted object stays usable by its container until the last detach.
  #flushPendingDeletes(): void {
    if (this.#pendingDeletes.size === 0) return;
    for (const [object, kind] of [...this.#pendingDeletes]) {
      if (this.#isAttached(object)) continue;
      this.#pendingDeletes.delete(object);
      this.#pendingDeleteBytes = Math.max(
        0,
        this.#pendingDeleteBytes - this.#textureByteCost(object),
      );
      if (!this.#syncReady()) continue;
      this.#deleteFromBackend(object, kind);
    }
  }

  #destroy(object: unknown, kind: number): void {
    if (!(object instanceof WebGLObject)) return;
    if (!this.#live.has(object)) return;
    this.#forget(object);
    if (!this.#syncReady()) return;
    if (this.#isAttached(object)) {
      if (!this.#pendingDeletes.has(object)) {
        this.#pendingDeletes.set(object, kind);
        this.#pendingDeleteBytes += this.#textureByteCost(object);
      }
      this.#trimPendingDeletes(object);
      return;
    }
    this.#deleteFromBackend(object, kind);
  }

  // Deletes only after Rust accepts; a refused delete leaves the wrapper live.
  #destroyChecked(object: unknown, kind: number): boolean {
    if (!(object instanceof WebGLObject)) return false;
    if (!this.#live.has(object)) return false;
    const name = WebGLObject.nameOf(object);
    if (!this.#syncReady()) return false;
    let accepted = true;
    try {
      const rc: unknown = bridge().webglDeleteObject(this.#id, kind, name);
      accepted = rc !== false;
    } catch {}
    if (!accepted) return false;
    this.#forget(object);
    return true;
  }

  // Sends a delete to Rust without dropping the wrapper, for objects Rust keeps alive.
  #sendDelete(object: WebGLObject, kind: number): void {
    if (!this.#syncReady()) return;
    try {
      bridge().webglDeleteObject(this.#id, kind, WebGLObject.nameOf(object));
    } catch {}
  }

  #addAttachment(program: WebGLProgram, shader: WebGLShader): void {
    let shaders = this.#programShaders.get(program);
    if (!shaders) {
      shaders = new Set();
      this.#programShaders.set(program, shaders);
    }
    shaders.add(shader);
    let programs = this.#shaderPrograms.get(shader);
    if (!programs) {
      programs = new Set();
      this.#shaderPrograms.set(shader, programs);
    }
    programs.add(program);
  }

  #dropAttachment(program: WebGLProgram, shader: WebGLShader): void {
    this.#programShaders.get(program)?.delete(shader);
    const programs = this.#shaderPrograms.get(shader);
    if (!programs) return;
    programs.delete(program);
    if (this.#deletedShaders.has(shader) && programs.size === 0) {
      this.#shaderPrograms.delete(shader);
      this.#forget(shader);
    }
  }

  #releaseAttachments(program: WebGLProgram): void {
    const shaders = this.#programShaders.get(program);
    if (!shaders) return;
    this.#programShaders.delete(program);
    for (const shader of shaders) {
      const programs = this.#shaderPrograms.get(shader);
      if (!programs) continue;
      programs.delete(program);
      if (this.#deletedShaders.has(shader) && programs.size === 0) {
        this.#shaderPrograms.delete(shader);
        this.#forget(shader);
      }
    }
  }

  #bufferTargetKind(target: number): "element" | "other" | "copy" {
    if (target === C1.ELEMENT_ARRAY_BUFFER) return "element";
    if (target === C2.COPY_READ_BUFFER || target === C2.COPY_WRITE_BUFFER) return "copy";
    return "other";
  }

  #allowBufferBinding(
    buffer: WebGLBuffer | null,
    targetKind: "element" | "other" | "copy",
  ): boolean {
    if (buffer === null) return true;
    const existing = this.#bufferKind.get(buffer);
    if (targetKind === "copy") {
      if (existing === undefined) this.#bufferKind.set(buffer, "other");
      return true;
    }
    if (existing === undefined) {
      this.#bufferKind.set(buffer, targetKind);
      return true;
    }
    if (existing !== targetKind) {
      this.#setError(C1.INVALID_OPERATION);
      return false;
    }
    return true;
  }

  #validQueryTarget(target: number): boolean {
    return (
      target === C2.TRANSFORM_FEEDBACK_PRIMITIVES_WRITTEN ||
      target === C2.ANY_SAMPLES_PASSED ||
      target === C2.ANY_SAMPLES_PASSED_CONSERVATIVE
    );
  }

  // ANY_SAMPLES_PASSED and ANY_SAMPLES_PASSED_CONSERVATIVE share one active occlusion slot.
  #occlusionConflict(target: number): boolean {
    if (target === C2.ANY_SAMPLES_PASSED) {
      return this.#activeQueries.has(C2.ANY_SAMPLES_PASSED_CONSERVATIVE);
    }
    if (target === C2.ANY_SAMPLES_PASSED_CONSERVATIVE) {
      return this.#activeQueries.has(C2.ANY_SAMPLES_PASSED);
    }
    return false;
  }

  #beginQuery(target: number, query: WebGLQuery): void {
    if (!this.#validQueryTarget(target)) {
      this.#setError(C1.INVALID_ENUM);
      return;
    }
    if (!this.#live.has(query) || this.#deleted.has(query)) {
      this.#setError(C1.INVALID_OPERATION);
      return;
    }
    const boundTarget = this.#queryTarget.get(query);
    if (boundTarget !== undefined && boundTarget !== target) {
      this.#setError(C1.INVALID_OPERATION);
      return;
    }
    if (this.#activeQueries.has(target) || this.#occlusionConflict(target)) {
      this.#setError(C1.INVALID_OPERATION);
      return;
    }
    const previous = this.#queryStates.get(query);
    if (previous?.active) {
      this.#setError(C1.INVALID_OPERATION);
      return;
    }
    if (!this.#syncReady()) return;
    try {
      bridge().webglBeginQuery?.(this.#id, target);
    } catch {}
    this.#queryTarget.set(query, target);
    this.#activeQueries.set(target, query);
    this.#queryStates.set(query, { target, active: true, available: false, result: 0 });
  }

  #endQuery(target: number): void {
    if (!this.#validQueryTarget(target)) {
      this.#setError(C1.INVALID_ENUM);
      return;
    }
    const query = this.#activeQueries.get(target);
    if (!query) {
      this.#setError(C1.INVALID_OPERATION);
      return;
    }
    if (!this.#syncReady()) return;
    this.#activeQueries.delete(target);
    let result = 0;
    try {
      bridge().webglEndQuery?.(this.#id, target);
      result = Number(bridge().webglGetQueryResult?.(this.#id, target) ?? 0) | 0;
    } catch {}
    const state = this.#queryStates.get(query);
    if (state) {
      state.active = false;
      state.available = false;
      state.result = result;
    }
    const markAvailable = () => {
      if (state && this.#live.has(query)) state.available = true;
    };
    try {
      setTimeout(markAvailable, 0);
    } catch {
      markAvailable();
    }
    if (this.#deleted.has(query)) this.#forget(query);
  }

  #queryParameter(query: WebGLQuery, pname: number): unknown {
    if (!this.#live.has(query) || this.#deleted.has(query)) {
      this.#setError(C1.INVALID_OPERATION);
      return null;
    }
    const state = this.#queryStates.get(query);
    if (!state || state.active) {
      this.#setError(C1.INVALID_OPERATION);
      return null;
    }
    const name = pname >>> 0;
    if (name !== C2.QUERY_RESULT_AVAILABLE && name !== C2.QUERY_RESULT) {
      this.#setError(C1.INVALID_ENUM);
      return null;
    }
    if (name === C2.QUERY_RESULT_AVAILABLE) return state.available;
    if (!state.available) {
      this.#setError(C1.INVALID_OPERATION);
      return null;
    }
    return state.result >>> 0;
  }

  #deleteQuery(query: WebGLQuery): void {
    if (!this.#live.has(query)) {
      if (!this.#deleted.has(query)) this.#setError(C1.INVALID_OPERATION);
      return;
    }
    const state = this.#queryStates.get(query);
    if (state?.active) {
      const target = this.#queryTarget.get(query) ?? state.target;
      if (this.#activeQueries.get(target) === query) this.#activeQueries.delete(target);
      state.active = false;
      if (this.#syncReady()) {
        try {
          bridge().webglEndQuery?.(this.#id, target);
        } catch {}
      }
    }
    this.#forget(query);
  }

  #getQuery(target: number, pname: number): WebGLQuery | null {
    if (!this.#validQueryTarget(target) || (pname >>> 0) !== C2.CURRENT_QUERY) {
      this.#setError(C1.INVALID_ENUM);
      return null;
    }
    return this.#activeQueries.get(target) ?? null;
  }

  #fenceSync(condition: number, flags: number): WebGLSync | null {
    if (this.#lost) return null;
    if (toInt(condition) !== C2.SYNC_GPU_COMMANDS_COMPLETE) {
      this.#setError(C1.INVALID_ENUM);
      return null;
    }
    if (toInt(flags) !== 0) {
      this.#setError(C1.INVALID_VALUE);
      return null;
    }
    const sync = this.#register(new WebGLSync(CTOR));
    const state: SyncState = { signaled: false, deleted: false };
    this.#syncState.set(sync, state);
    // A fence cannot signal during the JS turn that created it.
    try {
      setTimeout(() => {
        state.signaled = true;
      }, 0);
    } catch {}
    return sync;
  }

  #deleteSync(sync: WebGLSync): void {
    if (!this.#live.has(sync)) return;
    const state = this.#syncState.get(sync);
    if (state) state.deleted = true;
    this.#forget(sync);
  }

  #isSync(sync: WebGLSync): boolean {
    if (this.isContextLost()) return false;
    const state = this.#syncState.get(sync);
    return state !== undefined && !state.deleted && this.#live.has(sync);
  }

  #clientWaitSync(sync: WebGLSync, flags: number, timeout: number): number {
    if (this.#lost) return C2.WAIT_FAILED;
    if (!this.#live.has(sync)) {
      this.#setError(C1.INVALID_OPERATION);
      return C2.WAIT_FAILED;
    }
    const bits = toInt(flags) >>> 0;
    if ((bits & ~C2.SYNC_FLUSH_COMMANDS_BIT) !== 0) {
      this.#setError(C1.INVALID_VALUE);
      return C2.WAIT_FAILED;
    }
    const ns = Number(timeout);
    if (ns < 0) {
      this.#setError(C1.INVALID_VALUE);
      return C2.WAIT_FAILED;
    }
    if (ns > MAX_CLIENT_WAIT_TIMEOUT_NANOS) {
      this.#setError(C1.INVALID_OPERATION);
      return C2.WAIT_FAILED;
    }
    if (bits & C2.SYNC_FLUSH_COMMANDS_BIT) this.#flush();
    const state = this.#syncState.get(sync);
    return state?.signaled ? C2.ALREADY_SIGNALED : C2.TIMEOUT_EXPIRED;
  }

  #waitSync(sync: WebGLSync, flags: number, timeout: number): void {
    if (this.#lost) return;
    if (!this.#live.has(sync)) {
      this.#setError(C1.INVALID_OPERATION);
      return;
    }
    if (toInt(flags) !== 0 || Number(timeout) !== C2.TIMEOUT_IGNORED) {
      this.#setError(C1.INVALID_VALUE);
    }
  }

  #getSyncParameter(sync: WebGLSync, pname: number): unknown {
    if (this.#lost) return null;
    if (!this.#live.has(sync)) {
      this.#setError(C1.INVALID_OPERATION);
      return null;
    }
    const state = this.#syncState.get(sync);
    const name = toInt(pname);
    if (name === C2.OBJECT_TYPE) return C2.SYNC_FENCE;
    if (name === C2.SYNC_STATUS) return state?.signaled ? C2.SIGNALED : C2.UNSIGNALED;
    if (name === C2.SYNC_CONDITION) return C2.SYNC_GPU_COMMANDS_COMPLETE;
    if (name === C2.SYNC_FLAGS) return 0;
    this.#setError(C1.INVALID_ENUM);
    return null;
  }

  // The live integer state Rust holds, which the fast path may have updated without V8.
  #glParameter(pname: number): number {
    try {
      return Number(bridge().webglGetParameter(this.#id, pname)) | 0;
    } catch {
      return 0;
    }
  }

  // The wrapper Rust's live handle names, without checking whether it is still live.
  #bindingObject(pname: number): WebGLObject | null {
    return this.#handlesById.get(this.#glParameter(pname)) ?? null;
  }

  // The wrapper bound to a handle parameter, read back from Rust's live GL name.
  #binding(pname: number): WebGLObject | null {
    const object = this.#bindingObject(pname);
    return object !== null && this.#live.has(object) ? object : null;
  }

  // Inactive VAOs keep deleted buffers bound; Rust still reports their name until the VAO goes.
  #elementArrayBufferBinding(): WebGLBuffer | null {
    const object = this.#bindingObject(C1.ELEMENT_ARRAY_BUFFER_BINDING);
    return object instanceof WebGLBuffer ? object : null;
  }

  // Live Rust binding when the bridge reports a numeric handle id, or undefined for stubs.
  #liveBinding(pname: number): WebGLObject | null | undefined {
    try {
      const raw = bridge().webglGetParameter(this.#id, pname);
      if (typeof raw !== "number") return undefined;
      const object = this.#handlesById.get(raw | 0) ?? null;
      return object !== null && this.#live.has(object) ? object : null;
    } catch {
      return undefined;
    }
  }

  // Live Rust float-vector parameter, falling back to undefined when a mock bridge returns null.
  #liveFloatParameter(pname: number): Float32Array | null {
    try {
      const raw = bridge().webglGetParameter(this.#id, pname);
      if (raw instanceof Float32Array) return raw;
      if (Array.isArray(raw)) return new Float32Array(raw.map((v) => Number(v)));
    } catch {}
    return null;
  }

  // The ARRAY_BUFFER binding this context saw, without flushing the queued draw state.
  #attribBuffer(): WebGLBuffer | null {
    return this.#arrayBuffer;
  }

  // The shadow record for one attribute index, or null outside MAX_VERTEX_ATTRIBS so an
  // out-of-range index reaches Rust, which latches INVALID_VALUE.
  #attrib(index: number): AttribState | null {
    const at = toInt(index);
    if (at < 0 || at >= MAX_VERTEX_ATTRIBS) return null;
    while (this.#attribs.length <= at) this.#attribs.push(newAttrib());
    return this.#attribs[at];
  }

  #boundFramebufferFor(target: number): WebGLFramebuffer | null | undefined {
    const t = toInt(target);
    if (t === C1.FRAMEBUFFER) return this.#framebuffer;
    if (t === C2.DRAW_FRAMEBUFFER) return this.#webgl2 ? this.#framebuffer : undefined;
    if (t === C2.READ_FRAMEBUFFER) return this.#webgl2 ? this.#readFramebuffer : undefined;
    return undefined;
  }

  #recordAttachment(
    target: number,
    attachment: number,
    kind: FramebufferAttachmentKind,
    object: WebGLTexture | WebGLRenderbuffer | null,
  ): void {
    const fbo = this.#boundFramebufferFor(target);
    if (!(fbo instanceof WebGLFramebuffer)) return;
    const key = toInt(attachment) >>> 0;
    const known =
      (key >= C1.COLOR_ATTACHMENT0 && key <= C2.COLOR_ATTACHMENT15) ||
      key === C1.DEPTH_ATTACHMENT ||
      key === C1.STENCIL_ATTACHMENT ||
      key === C2.DEPTH_STENCIL_ATTACHMENT;
    if (!known) return;
    const entries = this.#attachments.get(fbo);
    if (object === null) {
      if (!entries) return;
      if (this.#webgl2 && key === C2.DEPTH_STENCIL_ATTACHMENT) {
        entries.delete(C1.DEPTH_ATTACHMENT);
        entries.delete(C1.STENCIL_ATTACHMENT);
      } else {
        entries.delete(key);
      }
      if (entries.size === 0) this.#attachments.delete(fbo);
      this.#flushPendingDeletes();
      return;
    }
    const id = WebGLObject.nameOf(object);
    if (id <= 0) return;
    const record: TrackedAttachment = { kind, object, id };
    let map = entries;
    if (!map) {
      map = new Map();
      this.#attachments.set(fbo, map);
    }
    if (this.#webgl2 && key === C2.DEPTH_STENCIL_ATTACHMENT) {
      map.set(C1.DEPTH_ATTACHMENT, record);
      map.set(C1.STENCIL_ATTACHMENT, record);
    } else {
      map.set(key, record);
    }
    this.#flushPendingDeletes();
  }

  #attachmentRecordFor(target: number, attachment: number): TrackedAttachment | null {
    const fbo = this.#boundFramebufferFor(target);
    if (!(fbo instanceof WebGLFramebuffer)) return null;
    const entries = this.#attachments.get(fbo);
    if (!entries) return null;
    const key = toInt(attachment) >>> 0;
    if (this.#webgl2 && key === C2.DEPTH_STENCIL_ATTACHMENT) {
      const depth = entries.get(C1.DEPTH_ATTACHMENT);
      const stencil = entries.get(C1.STENCIL_ATTACHMENT);
      if (depth && stencil && depth.kind === stencil.kind && depth.id === stencil.id) {
        return depth;
      }
      return null;
    }
    return entries.get(key) ?? null;
  }

  // Deleting an object detaches it only from the framebuffer bound at delete time, and the
  // backend must see that detach even when another framebuffer keeps the object alive.
  #detachFromBoundFramebuffers(object: WebGLObject): void {
    const seen = new Set<WebGLFramebuffer>();
    for (const fbo of [this.#framebuffer, this.#readFramebuffer]) {
      if (!(fbo instanceof WebGLFramebuffer) || seen.has(fbo)) continue;
      seen.add(fbo);
      const entries = this.#attachments.get(fbo);
      if (!entries) continue;
      let target: number = C1.FRAMEBUFFER;
      if (this.#webgl2 && fbo !== this.#readFramebuffer) target = C2.DRAW_FRAMEBUFFER;
      else if (this.#webgl2 && fbo !== this.#framebuffer) target = C2.READ_FRAMEBUFFER;
      let removed = false;
      for (const [key, record] of [...entries]) {
        if (record.object !== object) continue;
        entries.delete(key);
        if (record.kind === "renderbuffer") {
          this.#b().framebufferRenderbuffer(target, key, C1.RENDERBUFFER, 0);
        } else {
          this.#b().framebufferTexture2D(target, key, C1.TEXTURE_2D, 0, 0);
        }
        removed = true;
      }
      if (removed && entries.size === 0) this.#attachments.delete(fbo);
    }
  }

  #validBufferUsage(usage: number): boolean {
    switch (usage) {
      case C1.STREAM_DRAW:
      case C1.STATIC_DRAW:
      case C1.DYNAMIC_DRAW:
        return true;
      case C2.STREAM_READ:
      case C2.STREAM_COPY:
      case C2.STATIC_READ:
      case C2.STATIC_COPY:
      case C2.DYNAMIC_READ:
      case C2.DYNAMIC_COPY:
        return this.#webgl2;
      default:
        return false;
    }
  }

  #boundBufferFor(target: number): WebGLBuffer | null {
    const key = target >>> 0;
    if (key === C1.ARRAY_BUFFER) return this.#arrayBuffer;
    if (this.#webgl2) {
      const tracked = this.#uniformBuffers.get(key);
      if (tracked !== undefined) return tracked;
    }
    const id = this.#boundBuffers.get(key);
    if (id === undefined || id === 0) return null;
    const bound = this.#handlesById.get(id);
    return bound instanceof WebGLBuffer ? bound : null;
  }

  #recordBufferUsage(target: number, usage: number, size?: number): void {
    const bound = this.#boundBufferFor(target);
    if (bound === null) return;
    this.#bufferUsage.set(bound, usage);
    if (size !== undefined) this.#bufferSizes.set(bound, size);
    else this.#bufferSizes.delete(bound);
  }

  #isCurrentProgram(program: WebGLProgram): boolean {
    if (this.#currentProgram === program) return true;
    // `SHADOW_UNKNOWN` is `NaN`, so `===` would never trigger the live-binding fallback.
    if (Number.isNaN(this.#program)) {
      return this.#binding(C1.CURRENT_PROGRAM) === program;
    }
    return false;
  }

  // A deleted current program may have been unbound by the Boa fast path without the shim
  // seeing useProgram, so reconcile it against the live binding when it is queried.
  #reapDeletedProgramIfInactive(program: WebGLProgram): void {
    if (!this.#deletedPrograms.has(program) || !this.#live.has(program)) return;
    if (this.#isCurrentProgram(program)) return;
    this.#forget(program);
    this.#releaseAttachments(program);
  }

  // Null and undefined locations are silent no-ops; other primitives throw like WebIDL.
  #validateUniformLocation(location: unknown): number | null {
    if (location === null || location === undefined) return null;
    if (!(location instanceof WebGLUniformLocation)) {
      if (typeof location !== "object") {
        throw new TypeError(
          "Failed to execute 'uniform*': argument is not of type 'WebGLUniformLocation'.",
        );
      }
      return WebGLUniformLocation.locationOf(location);
    }
    if (WebGLUniformLocation.contextOf(location) !== this) {
      this.#setError(C1.INVALID_OPERATION);
      return null;
    }
    const program = WebGLUniformLocation.programOf(location);
    if (program === null || !this.#isCurrentProgram(program)) {
      this.#setError(C1.INVALID_OPERATION);
      return null;
    }
    if (WebGLUniformLocation.linkGenOf(location) !== (this.#programLinkGen.get(program) ?? 0)) {
      this.#setError(C1.INVALID_OPERATION);
      return null;
    }
    const loc = WebGLUniformLocation.locationOf(location);
    return loc >= 0 ? loc : null;
  }

  // A <canvas> source may still hold queued 2D or WebGL commands; drain them before the read.
  #flushSourceForRead(source: unknown): void {
    const target = unwrapDomSource(source);
    if (target === this.#canvas) return;
    flushCanvasSource(target);
  }

  // Rejects an <img> or <canvas> source whose pixels are not origin-clean before upload.
  #checkSourceOriginClean(id: number): void {
    const handle = bridge();
    let info: { kind: "canvas" | "img"; src: string } | null = null;
    try {
      info = handle.canvasSourceInfo?.(id) ?? null;
    } catch {
      info = null;
    }
    if (!info) return;
    if (info.kind === "canvas") {
      let clean = false;
      try {
        clean = handle.canvasIsOriginClean?.(id) !== false;
      } catch {}
      if (!clean) {
        throw securityError();
      }
      return;
    }
    if (info.kind === "img" && !isImageOriginClean(id, info.src)) {
      throw securityError();
    }
  }

  #setError(code: number): void {
    if (!this.#lost && this.#pendingError === 0) {
      this.#pendingError = code;
    }
  }

  // Extension calls still report errors on a lost context, after CONTEXT_LOST_WEBGL is consumed.
  #setLostError(code: number): void {
    if (this.#pendingError === 0) this.#pendingError = code;
  }

  #hasExt(name: string): boolean {
    const entry = this.#extensions.get(name);
    return entry !== undefined && entry !== null;
  }

  // eslint-disable-next-line max-params -- WebGL keeps its WebIDL positional signature.
  #upload(
    target: number,
    level: number,
    internalFormat: number,
    format: number,
    type: number,
    sub: boolean,
    x: number,
    y: number,
    source: unknown,
    width?: number,
    height?: number,
    depth = 1,
    z = 0,
    is3d = false,
  ): void {
    if (this.#webgl2 && this.#uniformBuffers.get(C2.PIXEL_UNPACK_BUFFER)) {
      this.#setError(C1.INVALID_OPERATION);
      return;
    }
    const id = nodeIdOf(source);
    if (id >= 0) {
      if (!this.#syncReady()) return;
      // Flush pending 2D or WebGL commands on a <canvas> source before Rust reads its pixels.
      this.#flushSourceForRead(source);
      this.#checkSourceOriginClean(id);
      try {
        const handle = bridge();
        if (typeof handle.webglUploadDomImageRect === "function") {
          handle.webglUploadDomImageRect(
            this.#id,
            target,
            level,
            internalFormat,
            width,
            height,
            depth,
            format,
            type,
            sub,
            is3d,
            x,
            y,
            z,
            id,
          );
        } else if (!is3d) {
          handle.webglUploadDomImage(
            this.#id,
            target,
            level,
            internalFormat,
            format,
            type,
            sub,
            x,
            y,
            id,
          );
        }
      } catch {}
      return;
    }
    if (isImageBitmap(source)) {
      if (!isImageBitmapOriginClean(source)) {
        throw securityError();
      }
      const pixels = bitmapPixels(source);
      const cmd = this.#b();
      if (pixels) {
        const w = width ?? pixels.width;
        const h = height ?? pixels.height;
        const handle = bridge();
        if (typeof handle.webglUploadRgba8 === "function") {
          if (!this.#syncReady()) return;
          try {
            handle.webglUploadRgba8(
              this.#id,
              target,
              level,
              internalFormat,
              w,
              h,
              depth,
              format,
              type,
              sub,
              is3d,
              x,
              y,
              z,
              pixels.width,
              pixels.height,
              pixels.data,
              true,
            );
          } catch {}
          return;
        }
        if (is3d) {
          if (sub) {
            cmd.texSubImage3D(
              target,
              level,
              x,
              y,
              z,
              w,
              h,
              depth,
              format,
              type,
              pixels.data,
            );
          } else {
            cmd.texImage3D(target, level, internalFormat, w, h, depth, format, type, pixels.data);
          }
          return;
        }
        if (sub) {
          cmd.texSubImage2D(target, level, x, y, w, h, format, type, pixels.data);
        } else {
          cmd.texImage2D(target, level, internalFormat, w, h, format, type, pixels.data);
        }
        return;
      }
      // A closed or unreadable bitmap uploads no pixels rather than a blank level.
      if (sub || is3d) return;
      cmd.texImage2D(target, level, internalFormat, 0, 0, format, type, null);
      return;
    }
    const image = imageDataOf(source);
    const cmd = this.#b();
    if (image) {
      const data = image.data as ArrayBufferView;
      const bytes = new Uint8Array(data.buffer, data.byteOffset, data.byteLength);
      const w = width ?? image.width;
      const h = height ?? image.height;
      const handle = bridge();
      if (typeof handle.webglUploadRgba8 === "function") {
        if (!this.#syncReady()) return;
        try {
          handle.webglUploadRgba8(
            this.#id,
            target,
            level,
            internalFormat,
            w,
            h,
            depth,
            format,
            type,
            sub,
            is3d,
            x,
            y,
            z,
            image.width,
            image.height,
            bytes,
            false,
          );
        } catch {}
        return;
      }
      if (is3d) {
        if (sub) {
          cmd.texSubImage3D(target, level, x, y, z, w, h, depth, format, type, bytes);
        } else {
          cmd.texImage3D(target, level, internalFormat, w, h, depth, format, type, bytes);
        }
        return;
      }
      if (sub) {
        cmd.texSubImage2D(target, level, x, y, w, h, format, type, bytes);
      } else {
        cmd.texImage2D(target, level, internalFormat, w, h, format, type, bytes);
      }
      return;
    }
    if (sub) return;
    cmd.texImage2D(target, level, internalFormat, 0, 0, format, type, null);
  }

  // eslint-disable-next-line max-params -- WebGL keeps its WebIDL positional signature.
  #texPbo(
    is3d: boolean,
    isSub: boolean,
    target: number,
    level: number,
    internalFormat: number,
    x: number,
    y: number,
    z: number,
    width: number,
    height: number,
    depth: number,
    format: number,
    type: number,
    offset: number,
  ): void {
    if (!this.#syncReady()) return;
    try {
      bridge().webglTexPbo?.(
        this.#id,
        is3d,
        isSub,
        target,
        level,
        internalFormat,
        x,
        y,
        z,
        width,
        height,
        depth,
        format,
        type,
        offset,
      );
    } catch {}
  }

  // eslint-disable-next-line max-params -- WebGL keeps its WebIDL positional signature.
  #texImage2DBoa(
    target: number,
    level: number,
    internalFormat: number,
    width: number,
    height: number,
    format: number,
    type: number,
    data: unknown,
    srcOffset: number,
  ): boolean {
    if (!isBoaArgument(data)) return false;
    const handle = bridge();
    const upload = handle.webglTexImage2DBoa;
    if (typeof upload !== "function") return false;
    this.#flushSized();
    if (this.#lost) return true;
    let rc = 0;
    try {
      rc =
        upload.call(
          handle,
          this.#id,
          target,
          level,
          internalFormat,
          width,
          height,
          format,
          type,
          data,
          srcOffset,
        ) | 0;
    } catch {
      return false;
    }
    if (rc === 1) return true;
    if (rc === 0) return false;
    if (rc === -1 || rc === -3) this.#loseContext();
    return true;
  }

  // eslint-disable-next-line max-params -- WebGL keeps its WebIDL positional signature.
  #texSubImage2DBoa(
    target: number,
    level: number,
    x: number,
    y: number,
    width: number,
    height: number,
    format: number,
    type: number,
    data: unknown,
    srcOffset: number,
  ): boolean {
    if (!isBoaArgument(data)) return false;
    const handle = bridge();
    const upload = handle.webglTexSubImage2DBoa;
    if (typeof upload !== "function") return false;
    this.#flushSized();
    if (this.#lost) return true;
    let rc = 0;
    try {
      rc =
        upload.call(
          handle,
          this.#id,
          target,
          level,
          x,
          y,
          width,
          height,
          format,
          type,
          data,
          srcOffset,
        ) | 0;
    } catch {
      return false;
    }
    if (rc === 1) return true;
    if (rc === 0) return false;
    if (rc === -1 || rc === -3) this.#loseContext();
    return true;
  }

  // ---- WebGL 1: context -------------------------------------------------

  getContextAttributes(): Record<string, unknown> | null {
    if (this.#lost) return null;
    let attrs: Record<string, unknown> | null = null;
    try {
      attrs = bridge().webglGetContextAttributes(this.#id);
    } catch {}
    const result = attrs ? { ...attrs } : { ...this.#attrs };
    // WebGL 2 conformance requires the requested antialias value; the software backbuffer
    // cannot multisample, so WebGL 1 keeps the bridge's actual false value.
    if (this.#webgl2) result.antialias = this.#attrs.antialias === true;
    return result;
  }

  isContextLost(): boolean {
    if (this.#lost) return true;
    try {
      return !!bridge().webglIsContextLost(this.#id);
    } catch {
      return false;
    }
  }

  getSupportedExtensions(): string[] | null {
    if (this.#lost) return null;
    // Canonical mixed-case names, filtered to the extensions this WebGL version has.
    const names = new Set<string>();
    for (const name of EXTENSION_NAMES) {
      if (extensionAllowed(name, this.#webgl2)) names.add(name);
    }
    try {
      for (const name of bridge().webglGetSupportedExtensions(this.#id)) {
        if (extensionAllowed(name, this.#webgl2)) names.add(name);
      }
    } catch {}
    return [...names];
  }

  getExtension(name: unknown): object | null {
    if (this.#lost) return null;
    // WebGL matches extension names ASCII case-insensitively, and one object backs every case.
    const key = String(name ?? "").toLowerCase();
    if (key === "") return null;
    const cached = this.#extensions.get(key);
    if (cached !== undefined) return cached;
    const extension = this.#makeExtension(key);
    this.#extensions.set(key, extension);
    if (extension !== null && this.#syncReady()) {
      try {
        bridge().webglEnableExtension?.(this.#id, key);
      } catch {}
    }
    return extension;
  }

  #makeExtension(name: string): object | null {
    if (!extensionAllowed(name, this.#webgl2)) return null;
    const self = this;
    const empty = (): object => ({});
    switch (name) {
      case "oes_vertex_array_object":
        return {
          VERTEX_ARRAY_BINDING_OES: 0x85b5,
          createVertexArrayOES(): object | null {
            return self.#createVertexArray();
          },
          deleteVertexArrayOES(array: unknown): void {
            self.#deleteVertexArray(array);
          },
          isVertexArrayOES(array: unknown): boolean {
            return self.#isVertexArray(array);
          },
          bindVertexArrayOES(array: unknown): void {
            self.#bindVertexArray(array);
          },
        };
      case "angle_instanced_arrays":
        return {
          VERTEX_ATTRIB_ARRAY_DIVISOR_ANGLE,
          drawArraysInstancedANGLE(
            mode: number,
            first: number,
            count: number,
            instances: number,
          ): void {
            self.#drawArraysInstanced(mode, first, count, instances);
          },
          drawElementsInstancedANGLE(
            mode: number,
            count: number,
            type: number,
            offset: number,
            instances: number,
          ): void {
            self.#drawElementsInstanced(mode, count, type, offset, instances);
          },
          vertexAttribDivisorANGLE(index: number, divisor: number): void {
            self.#vertexAttribDivisor(index, divisor);
          },
        };
      case "webgl_draw_buffers": {
        const ext: Record<string, number | ((buffers: unknown) => void)> = {
          MAX_COLOR_ATTACHMENTS_WEBGL,
          MAX_DRAW_BUFFERS_WEBGL,
          drawBuffersWEBGL(buffers: unknown): void {
            self.#drawBuffers(buffers as ArrayLike<number>);
          },
        };
        for (let i = 0; i < MAX_DRAW_BUFFERS; i++) {
          ext[`COLOR_ATTACHMENT${i}_WEBGL`] = COLOR_ATTACHMENT0_WEBGL + i;
          ext[`DRAW_BUFFER${i}_WEBGL`] = DRAW_BUFFER0_WEBGL + i;
        }
        return ext;
      }
      case "webgl_lose_context":
        return {
          loseContext(): void {
            self.forceContextLoss();
          },
          restoreContext(): void {
            self.restoreContext();
          },
        };
      case "webgl_debug_renderer_info":
        return { UNMASKED_VENDOR_WEBGL, UNMASKED_RENDERER_WEBGL };
      case "ext_texture_filter_anisotropic":
        return { MAX_TEXTURE_MAX_ANISOTROPY_EXT, TEXTURE_MAX_ANISOTROPY_EXT };
      case "ext_blend_minmax":
        return { MIN_EXT: 0x8007, MAX_EXT: 0x8008 };
      case "webgl_color_buffer_float":
        return {
          RGBA32F_EXT: 0x8814,
          RGB32F_EXT: 0x8815,
          FRAMEBUFFER_ATTACHMENT_COMPONENT_TYPE_EXT: 0x8211,
          UNSIGNED_NORMALIZED_EXT: 0x8c17,
        };
      case "ext_color_buffer_half_float":
        return {
          RGBA16F_EXT: 0x881a,
          RGB16F_EXT: 0x881b,
          FRAMEBUFFER_ATTACHMENT_COMPONENT_TYPE_EXT: 0x8211,
          UNSIGNED_NORMALIZED_EXT: 0x8c17,
        };
      case "ext_float_blend":
        return empty();
      case "oes_standard_derivatives":
        return { FRAGMENT_SHADER_DERIVATIVE_HINT_OES: 0x8b8b };
      case "ext_srgb":
        return {
          SRGB_EXT: 0x8c40,
          SRGB_ALPHA_EXT: 0x8c42,
          SRGB8_ALPHA8_EXT: 0x8c43,
          FRAMEBUFFER_ATTACHMENT_COLOR_ENCODING_EXT: 0x8210,
        };
      case "webgl_depth_texture":
        return { UNSIGNED_INT_24_8_WEBGL: 0x84fa };
      case "webgl_compressed_texture_s3tc":
        return {
          COMPRESSED_RGB_S3TC_DXT1_EXT: 0x83f0,
          COMPRESSED_RGBA_S3TC_DXT1_EXT: 0x83f1,
          COMPRESSED_RGBA_S3TC_DXT3_EXT: 0x83f2,
          COMPRESSED_RGBA_S3TC_DXT5_EXT: 0x83f3,
        };
      case "webgl_compressed_texture_s3tc_srgb":
        return {
          COMPRESSED_SRGB_S3TC_DXT1_EXT: 0x8c4c,
          COMPRESSED_SRGB_ALPHA_S3TC_DXT1_EXT: 0x8c4d,
          COMPRESSED_SRGB_ALPHA_S3TC_DXT3_EXT: 0x8c4e,
          COMPRESSED_SRGB_ALPHA_S3TC_DXT5_EXT: 0x8c4f,
        };
      case "ext_texture_compression_rgtc":
        return {
          COMPRESSED_RED_RGTC1_EXT: 0x8dbb,
          COMPRESSED_SIGNED_RED_RGTC1_EXT: 0x8dbc,
          COMPRESSED_RED_GREEN_RGTC2_EXT: 0x8dbd,
          COMPRESSED_SIGNED_RED_GREEN_RGTC2_EXT: 0x8dbe,
        };
      case "oes_texture_half_float":
        return { HALF_FLOAT_OES: 0x8d61 };
      case "oes_texture_float":
      case "oes_texture_float_linear":
      case "oes_texture_half_float_linear":
      case "oes_element_index_uint":
      case "ext_shader_texture_lod":
      case "ext_frag_depth":
      case "ext_color_buffer_float":
        return empty();
      default:
        return null;
    }
  }

  // Rust dropped the context under us: report it once and tell the page, like forceContextLoss.
  #loseContext(): void {
    if (this.#lost) return;
    this.#lost = true;
    this.#lostErrorPending = true;
    this.#cmd.reset();
    this.#invalidateStateShadows();
    this.#queueContextLost();
  }

  forceContextLoss(): void {
    if (this.#lost) {
      this.#setLostError(C1.INVALID_OPERATION);
      return;
    }
    this.#lost = true;
    this.#lostErrorPending = true;
    this.#cmd.reset();
    this.#invalidateStateShadows();
    try {
      bridge().webglForceContextLoss(this.#id);
    } catch {}
    this.#queueContextLost();
  }

  // The lost event is queued as a macrotask so synchronous code still sees the lost context.
  #queueContextLost(): void {
    try {
      setTimeout(() => {
        if (!this.#lost) return;
        this.#restoreAllowed = this.#dispatch("webglcontextlost", true);
      }, 0);
    } catch {
      this.#restoreAllowed = this.#dispatch("webglcontextlost", true);
    }
  }

  restoreContext(): void {
    if (!this.#lost) {
      this.#setError(C1.INVALID_OPERATION);
      return;
    }
    if (!this.#restoreAllowed) {
      this.#setLostError(C1.INVALID_OPERATION);
      return;
    }
    if (this.#restoreQueued) return;
    this.#restoreQueued = true;
    try {
      setTimeout(() => this.#finishRestore(), 0);
    } catch {
      this.#finishRestore();
    }
  }

  #finishRestore(): void {
    this.#restoreQueued = false;
    if (!this.#lost || !this.#restoreAllowed) return;
    // A crash or an eviction dropped the context, so there is nothing to restore: it stays lost.
    if (!this.#restoreBridge()) return;
    this.#lost = false;
    this.#restoreAllowed = false;
    this.#lostErrorPending = false;
    this.#pendingError = 0;
    this.#mipmapHint = C1.DONT_CARE;
    this.#derivativeHint = C1.DONT_CARE;
    this.#invalidateStateShadows();
    this.#invalidateRestoredResources();
    this.#dispatch("webglcontextrestored", false);
  }

  #restoreBridge(): boolean {
    try {
      return bridge().webglRestoreContext(this.#id);
    } catch {
      return false;
    }
  }

  // Objects and extensions from before the loss do not survive the restore.
  #invalidateRestoredResources(): void {
    this.#live.clear();
    this.#everBound = new WeakSet<object>();
    this.#handlesById.clear();
    this.#textures.clear();
    this.#renderbuffers.clear();
    this.#attachments.clear();
    this.#pendingDeletes.clear();
    this.#pendingDeleteBytes = 0;
    this.#textureBytes = new WeakMap<WebGLTexture, number>();
    this.#textureSlots = new WeakMap<WebGLTexture, number>();
    this.#bufferUsage = new WeakMap<WebGLBuffer, number>();
    this.#bufferKind = new WeakMap<WebGLBuffer, "element" | "other">();
    this.#bufferSizes = new WeakMap<WebGLBuffer, number>();
    this.#samplerState = new WeakMap<WebGLSampler, Map<number, number>>();
    this.#unpackColorspaceConversion = C1.BROWSER_DEFAULT_WEBGL;
    this.#shaderSources = new WeakMap<object, string>();
    this.#shaderTypes = new WeakMap<object, number>();
    this.#programShaders = new WeakMap<WebGLProgram, Set<WebGLShader>>();
    this.#shaderPrograms = new WeakMap<WebGLShader, Set<WebGLProgram>>();
    this.#deletedShaders = new WeakSet<WebGLShader>();
    this.#deletedPrograms = new WeakSet<WebGLProgram>();
    this.#linkedPrograms = new WeakSet<object>();
    this.#ownedPrograms = new WeakSet<WebGLProgram>();
    this.#programLinkGen = new WeakMap<WebGLProgram, number>();
    this.#samplers.clear();
    this.#uniformBuffers.clear();
    this.#activeQueries = new Map();
    this.#queryTarget = new WeakMap();
    this.#queryStates = new WeakMap();
    this.#syncState = new WeakMap();
    this.#attribs = [];
    this.#arrayBuffer = null;
    this.#currentProgram = null;
    this.#framebuffer = null;
    this.#readFramebuffer = null;
    this.#defaultDrawBuffer = C1.BACK;
    this.#renderbuffer = null;
    this.#vertexArray = null;
    this.#transformFeedback = null;
    for (const key of [...this.#extensions.keys()]) {
      if (key !== "webgl_lose_context") this.#extensions.delete(key);
    }
  }

  #dispatch(type: string, cancelable: boolean): boolean {
    const target = this.#canvas;
    if (typeof target.dispatchEvent !== "function") return false;
    const event = new WebGLContextEvent(type, { cancelable });
    try {
      target.dispatchEvent(event);
    } catch {}
    return event.defaultPrevented;
  }

  // ---- WebGL 1: state ---------------------------------------------------

  activeTexture(texture: number): void {
    const unit = texture >>> 0;
    if (unit === this.#activeTexture) return;
    this.#b().activeTexture(unit);
    if (unit >= C1.TEXTURE0 && unit < C1.TEXTURE0 + MAX_SAMPLERS) {
      this.#activeTexture = unit;
    }
  }

  attachShader(program: unknown, shader: unknown): void {
    const ownedProgram = webGlObjectArg(program, WebGLProgram, "attachShader");
    const ownedShader = webGlObjectArg(shader, WebGLShader, "attachShader");
    if (!this.#syncReady()) return;
    if (!this.#requireOwned(ownedProgram) || !this.#requireOwned(ownedShader)) return;
    const attached = this.#programShaders.get(ownedProgram);
    if (attached?.has(ownedShader)) {
      this.#setError(C1.INVALID_OPERATION);
      return;
    }
    const shaderType = this.#shaderTypes.get(ownedShader);
    if (attached !== undefined && shaderType !== undefined) {
      for (const other of attached) {
        if (this.#shaderTypes.get(other) === shaderType) {
          this.#setError(C1.INVALID_OPERATION);
          return;
        }
      }
    }
    try {
      bridge().webglAttachShader(
        this.#id,
        WebGLObject.nameOf(ownedProgram),
        WebGLObject.nameOf(ownedShader),
      );
    } catch {}
    this.#addAttachment(ownedProgram, ownedShader);
  }

  bindAttribLocation(program: unknown, index: number, name: string): void {
    const ownedProgram = webGlObjectArg(program, WebGLProgram, "bindAttribLocation");
    if (!this.#syncReady()) return;
    if (!this.#requireOwned(ownedProgram)) return;
    const text = String(name);
    if (text.startsWith("gl_") || text.startsWith("webgl_") || text.startsWith("_webgl_")) {
      this.#setError(C1.INVALID_OPERATION);
      return;
    }
    if (!isAttribNameValid(text, this.#webgl2)) {
      this.#setError(C1.INVALID_VALUE);
      return;
    }
    try {
      bridge().webglBindAttribLocation(
        this.#id,
        WebGLObject.nameOf(ownedProgram),
        toInt(index),
        text,
      );
    } catch {}
  }

  bindBuffer(target: number, buffer: unknown): void {
    const value = webGlNullableObjectArg(buffer, WebGLBuffer, "bindBuffer");
    if (value !== null && !this.#live.has(value)) {
      this.#setError(C1.INVALID_OPERATION);
      return;
    }
    const name = toInt(target);
    const key = name >>> 0;
    const targetAllowed = isBufferTarget(key) && (this.#webgl2 || key === C1.ARRAY_BUFFER || key === C1.ELEMENT_ARRAY_BUFFER);
    if (targetAllowed && !this.#allowBufferBinding(value, this.#bufferTargetKind(key))) return;
    if (name === C1.ARRAY_BUFFER) this.#arrayBuffer = value;
    if (this.#webgl2 && name !== C1.ARRAY_BUFFER && name !== C1.ELEMENT_ARRAY_BUFFER) {
      this.#uniformBuffers.set(name, value);
    }
    const id = nameOf(value);
    const valid = isBufferTarget(key) && (id === 0 || value !== null);
    if (valid && this.#boundBuffers.get(key) === id) return;
    this.#b().bindBuffer(name, id);
    if (valid) {
      this.#boundBuffers.set(key, id);
      if (value !== null) this.#everBound.add(value);
    }
  }

  bindFramebuffer(target: number, framebuffer: unknown): void {
    const value = webGlNullableObjectArg(framebuffer, WebGLFramebuffer, "bindFramebuffer");
    if (value !== null && !this.#live.has(value)) {
      this.#setError(C1.INVALID_OPERATION);
      return;
    }
    const t = toInt(target);
    const validTarget =
      t === C1.FRAMEBUFFER ||
      (this.#webgl2 && (t === C2.READ_FRAMEBUFFER || t === C2.DRAW_FRAMEBUFFER));
    if (!validTarget) {
      this.#setError(C1.INVALID_ENUM);
      return;
    }
    if (this.#webgl2 && t === C2.READ_FRAMEBUFFER) this.#readFramebuffer = value;
    else if (this.#webgl2 && t === C2.DRAW_FRAMEBUFFER) this.#framebuffer = value;
    else {
      this.#framebuffer = value;
      this.#readFramebuffer = value;
    }
    if (value !== null) this.#everBound.add(value);
    this.#b().bindFramebuffer(t, nameOf(value));
  }

  bindRenderbuffer(target: number, renderbuffer: unknown): void {
    const value = webGlNullableObjectArg(renderbuffer, WebGLRenderbuffer, "bindRenderbuffer");
    if (value !== null && !this.#live.has(value)) {
      this.#setError(C1.INVALID_OPERATION);
      return;
    }
    const t = toInt(target);
    if (t === C1.RENDERBUFFER) {
      this.#renderbuffer = value;
      if (value !== null) this.#everBound.add(value);
    }
    this.#b().bindRenderbuffer(t, nameOf(value));
  }

  bindTexture(target: number, texture: unknown): void {
    const value = webGlNullableObjectArg(texture, WebGLTexture, "bindTexture");
    if (value !== null && !this.#live.has(value)) {
      this.#setError(C1.INVALID_OPERATION);
      return;
    }
    const id = nameOf(value);
    const key = target >>> 0;
    const slot = textureSlot(key);
    const validTarget =
      slot >= 0 && (this.#webgl2 || key === C1.TEXTURE_2D || key === C1.TEXTURE_CUBE_MAP);
    if (!validTarget) {
      this.#setError(C1.INVALID_ENUM);
      return;
    }
    const unit = this.#activeUnit();
    const prevSlot = value !== null ? this.#textureSlots.get(value) : undefined;
    const targetOk = prevSlot === undefined || prevSlot === slot;
    if (value !== null && !targetOk) {
      this.#setError(C1.INVALID_OPERATION);
      return;
    }
    const valid = id === 0 || value !== null;
    if (unit >= 0) {
      const boundKey = unit * 4 + slot;
      if (valid && this.#boundTextures.get(boundKey) === id) return;
      this.#b().bindTexture(key, id);
      if (valid) this.#boundTextures.set(boundKey, id);
    } else {
      this.#b().bindTexture(key, id);
    }
    if (valid && value !== null) {
      this.#everBound.add(value);
      this.#textureSlots.set(value, slot);
    }
  }

  blendColor(red: number, green: number, blue: number, alpha: number): void {
    const color = [Number(red), Number(green), Number(blue), Number(alpha)];
    this.#blendColorValue = color;
    this.#b().blendColor(color[0], color[1], color[2], color[3]);
  }

  #blendEquationAllowed(value: number): boolean {
    if (value === C2.MIN || value === C2.MAX) {
      return this.#webgl2 || this.#hasExt("ext_blend_minmax");
    }
    return isBlendEquation(value);
  }

  blendEquation(mode: number): void {
    const value = mode >>> 0;
    if ((value === C2.MIN || value === C2.MAX) && !this.#blendEquationAllowed(value)) {
      this.#setError(C1.INVALID_ENUM);
      return;
    }
    const valid = isBlendEquation(value);
    if (valid && value === this.#blendEqRgb && value === this.#blendEqAlpha) return;
    this.#b().blendEquation(value);
    if (valid) {
      this.#blendEqRgb = value;
      this.#blendEqAlpha = value;
    }
  }

  blendEquationSeparate(modeRgb: number, modeAlpha: number): void {
    const rgb = modeRgb >>> 0;
    const alpha = modeAlpha >>> 0;
    if (
      ((rgb === C2.MIN || rgb === C2.MAX) && !this.#blendEquationAllowed(rgb)) ||
      ((alpha === C2.MIN || alpha === C2.MAX) && !this.#blendEquationAllowed(alpha))
    ) {
      this.#setError(C1.INVALID_ENUM);
      return;
    }
    const valid = isBlendEquation(rgb) && isBlendEquation(alpha);
    if (valid && rgb === this.#blendEqRgb && alpha === this.#blendEqAlpha) return;
    this.#b().blendEquationSeparate(rgb, alpha);
    if (valid) {
      this.#blendEqRgb = rgb;
      this.#blendEqAlpha = alpha;
    }
  }

  blendFunc(sfactor: number, dfactor: number): void {
    const src = sfactor >>> 0;
    const dst = dfactor >>> 0;
    const valid = isBlendFactor(src) && isBlendFactor(dst) && dst !== C1.SRC_ALPHA_SATURATE;
    if (
      valid &&
      src === this.#blendSrcRgb &&
      dst === this.#blendDstRgb &&
      src === this.#blendSrcAlpha &&
      dst === this.#blendDstAlpha
    ) {
      return;
    }
    this.#b().blendFunc(src, dst);
    if (valid) {
      this.#blendSrcRgb = src;
      this.#blendDstRgb = dst;
      this.#blendSrcAlpha = src;
      this.#blendDstAlpha = dst;
    }
  }

  blendFuncSeparate(srcRgb: number, dstRgb: number, srcAlpha: number, dstAlpha: number): void {
    const sr = srcRgb >>> 0;
    const dr = dstRgb >>> 0;
    const sa = srcAlpha >>> 0;
    const da = dstAlpha >>> 0;
    const valid =
      isBlendFactor(sr) &&
      isBlendFactor(dr) &&
      isBlendFactor(sa) &&
      isBlendFactor(da) &&
      dr !== C1.SRC_ALPHA_SATURATE &&
      da !== C1.SRC_ALPHA_SATURATE;
    if (
      valid &&
      sr === this.#blendSrcRgb &&
      dr === this.#blendDstRgb &&
      sa === this.#blendSrcAlpha &&
      da === this.#blendDstAlpha
    ) {
      return;
    }
    this.#b().blendFuncSeparate(sr, dr, sa, da);
    if (valid) {
      this.#blendSrcRgb = sr;
      this.#blendDstRgb = dr;
      this.#blendSrcAlpha = sa;
      this.#blendDstAlpha = da;
    }
  }

  bufferData(
    target: number,
    data: unknown,
    usage?: number,
    srcOffset?: number,
    srcLength?: number,
  ): void {
    const targetValue = toInt(target);
    const usageValue = (usage ?? 0) >>> 0;
    if (!this.#validBufferUsage(usageValue)) {
      this.#setError(C1.INVALID_ENUM);
      return;
    }
    if (data === null || data === undefined) {
      this.#setError(C1.INVALID_VALUE);
      return;
    }
    if (!validateSourceRange(data, srcOffset, srcLength)) {
      this.#setError(C1.INVALID_VALUE);
      return;
    }
    const cmd = this.#b();
    if (typeof data === "number") {
      if (data < 0 || !Number.isFinite(data)) {
        this.#setError(C1.INVALID_VALUE);
        return;
      }
      const size = Math.trunc(data);
      cmd.bufferDataZeroed(targetValue, size);
      this.#recordBufferUsage(targetValue, usageValue, size);
      return;
    }
    if (typeof data === "string" || typeof data === "boolean" || Array.isArray(data)) {
      const converted = Number(data);
      if (!Number.isFinite(converted)) {
        cmd.bufferDataZeroed(targetValue, 0);
        this.#recordBufferUsage(targetValue, usageValue, 0);
        return;
      }
      const size = Math.trunc(converted);
      if (size < 0) {
        this.#setError(C1.INVALID_VALUE);
        return;
      }
      cmd.bufferDataZeroed(targetValue, size);
      this.#recordBufferUsage(targetValue, usageValue, size);
      return;
    }
    const direct =
      isBoaArgument(data) &&
      cmd.tryBufferData(
        copyBoaPayload,
        targetValue,
        data,
        boaElemOffset(srcOffset),
        boaElemCount(srcLength),
      );
    if (direct) {
      this.#recordBufferUsage(targetValue, usageValue);
      return;
    }
    const bytes =
      isBufferSourceData(data) &&
      !ArrayBuffer.isView(data) &&
      (srcOffset !== undefined || srcLength !== undefined)
        ? new Uint8Array(
            data,
            srcOffset === undefined ? 0 : toIndex(srcOffset),
            srcLength === undefined
              ? data.byteLength - (srcOffset === undefined ? 0 : toIndex(srcOffset))
              : toIndex(srcLength),
          )
        : bytesOf(data, srcOffset, srcLength);
    if (!bytes) {
      cmd.bufferDataZeroed(targetValue, 0);
      this.#recordBufferUsage(targetValue, usageValue, 0);
      return;
    }
    cmd.bufferData(targetValue, bytes);
    this.#recordBufferUsage(targetValue, usageValue, bytes.length);
  }

  bufferSubData(
    target: number,
    offset: number,
    data: unknown,
    srcOffset?: number,
    srcLength?: number,
  ): void {
    const targetValue = toInt(target);
    const at = toIndex(offset);
    if (at < 0) {
      this.#setError(C1.INVALID_VALUE);
      return;
    }
    if (!validateSourceRange(data, srcOffset, srcLength)) {
      this.#setError(C1.INVALID_VALUE);
      return;
    }
    const cmd = this.#b();
    const direct =
      isBoaArgument(data) &&
      cmd.tryBufferSubData(
        copyBoaPayload,
        targetValue,
        at,
        data,
        boaElemOffset(srcOffset),
        boaElemCount(srcLength),
      );
    if (direct) return;
    if (!isBufferSourceData(data) && unwrapBuffer(data) === null) {
      throw new TypeError(
        "Failed to execute 'bufferSubData': parameter 3 is not of type 'ArrayBufferView'.",
      );
    }
    const bytes =
      isBufferSourceData(data) &&
      !ArrayBuffer.isView(data) &&
      (srcOffset !== undefined || srcLength !== undefined)
        ? new Uint8Array(
            data,
            srcOffset === undefined ? 0 : toIndex(srcOffset),
            srcLength === undefined
              ? data.byteLength - (srcOffset === undefined ? 0 : toIndex(srcOffset))
              : toIndex(srcLength),
          )
        : bytesOf(data, srcOffset, srcLength);
    if (!bytes) return;
    cmd.bufferSubData(targetValue, at, bytes);
  }

  checkFramebufferStatus(target: number): number {
    if (!this.#syncReady()) return C1.FRAMEBUFFER_UNSUPPORTED;
    try {
      return bridge().webglCheckFramebufferStatus(this.#id, toInt(target));
    } catch {
      return C1.FRAMEBUFFER_COMPLETE;
    }
  }

  clear(mask: number): void {
    this.#ensureSize();
    this.#b().clear(toInt(mask));
    this.#markDrawn();
  }

  clearColor(red: number, green: number, blue: number, alpha: number): void {
    const color = [Number(red), Number(green), Number(blue), Number(alpha)];
    this.#clearColorValue = color;
    this.#b().clearColor(color[0], color[1], color[2], color[3]);
  }

  clearDepth(depth: number): void {
    this.#b().clearDepth(Number(depth));
  }

  clearStencil(stencil: number): void {
    this.#b().clearStencil(toInt(stencil));
  }

  colorMask(red: unknown, green: unknown, blue: unknown, alpha: unknown): void {
    const mask = (red ? 1 : 0) | (green ? 2 : 0) | (blue ? 4 : 0) | (alpha ? 8 : 0);
    if (mask === this.#colorMask) return;
    this.#b().colorMask(!!red, !!green, !!blue, !!alpha);
    this.#colorMask = mask;
  }

  compileShader(shader: unknown): void {
    const ownedShader = webGlObjectArg(shader, WebGLShader, "compileShader");
    if (!this.#syncReady()) return;
    if (!this.#requireOwned(ownedShader)) return;
    try {
      bridge().webglCompileShader(this.#id, WebGLObject.nameOf(ownedShader));
    } catch {}
  }

  compressedTexImage2D(...args: unknown[]): void {
    if (args.length < 7) {
      throw new TypeError("Failed to execute 'compressedTexImage2D': 7 arguments required");
    }
    const payload = resolveCompressedPayload(this.#webgl2, args, 6, "compressedTexImage2D");
    if (this.#lost) return;
    const target = toInt(args[0]);
    const level = toInt(args[1]);
    const internalFormat = toInt(args[2]);
    const width = toInt(args[3]);
    const height = toInt(args[4]);
    const border = toInt(args[5]);
    const ext = compressedFormatExtension(internalFormat);
    if (!ext || !this.#hasExt(ext)) {
      this.#setError(C1.INVALID_ENUM);
      return;
    }
    if (payload.kind === "error") {
      this.#setError(payload.code);
      return;
    }
    this.#ensureSize();
    this.#noteTextureAllocation(target, width, height);
    const cmd = this.#b();
    if (payload.kind === "pbo") {
      cmd.compressedTexImage2DPbo(
        target,
        level,
        internalFormat,
        width,
        height,
        border,
        payload.imageSize,
        payload.offset,
      );
      return;
    }
    cmd.compressedTexImage2D(target, level, internalFormat, width, height, border, payload.bytes);
  }

  compressedTexSubImage2D(...args: unknown[]): void {
    if (args.length < 8) {
      throw new TypeError("Failed to execute 'compressedTexSubImage2D': 8 arguments required");
    }
    const payload = resolveCompressedPayload(this.#webgl2, args, 7, "compressedTexSubImage2D");
    if (this.#lost) return;
    const target = toInt(args[0]);
    const level = toInt(args[1]);
    const x = toInt(args[2]);
    const y = toInt(args[3]);
    const width = toInt(args[4]);
    const height = toInt(args[5]);
    const format = toInt(args[6]);
    const ext = compressedFormatExtension(format);
    if (!ext || !this.#hasExt(ext)) {
      this.#setError(C1.INVALID_ENUM);
      return;
    }
    if (payload.kind === "error") {
      this.#setError(payload.code);
      return;
    }
    this.#ensureSize();
    const cmd = this.#b();
    if (payload.kind === "pbo") {
      cmd.compressedTexSubImage2DPbo(
        target,
        level,
        x,
        y,
        width,
        height,
        format,
        payload.imageSize,
        payload.offset,
      );
      return;
    }
    cmd.compressedTexSubImage2D(target, level, x, y, width, height, format, payload.bytes);
  }

  // eslint-disable-next-line max-params -- WebGL keeps its WebIDL positional signature.
  copyTexImage2D(
    target: number,
    level: number,
    internalFormat: number,
    x: number,
    y: number,
    width: number,
    height: number,
    border: number,
  ): void {
    const borderValue = toInt(border);
    if (borderValue !== 0) {
      this.#setError(C1.INVALID_VALUE);
      return;
    }
    if (!this.#syncReady()) return;
    try {
      bridge().webglCopyTexImage2D(
        this.#id,
        toInt(target),
        toInt(level),
        toInt(internalFormat),
        toInt(x),
        toInt(y),
        toInt(width),
        toInt(height),
        borderValue,
      );
    } catch {}
    this.#markDrawn();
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
    this.#ensureSize();
    this.#b().copyTexSubImage2D(
      toInt(target),
      toInt(level),
      toInt(xoffset),
      toInt(yoffset),
      toInt(x),
      toInt(y),
      toInt(width),
      toInt(height),
    );
    this.#markDrawn();
  }

  createBuffer(): WebGLBuffer | null {
    return this.#track(new WebGLBuffer(CTOR, this.#create(KIND_BUFFER, 0)));
  }

  createFramebuffer(): WebGLFramebuffer | null {
    return this.#register(new WebGLFramebuffer(CTOR, this.#create(KIND_FRAMEBUFFER, 0)));
  }

  createProgram(): WebGLProgram | null {
    const program = new WebGLProgram(CTOR, this.#create(KIND_PROGRAM, 0));
    this.#ownedPrograms.add(program);
    return this.#track(program);
  }

  createRenderbuffer(): WebGLRenderbuffer | null {
    return this.#trackRenderbuffer(new WebGLRenderbuffer(CTOR, this.#create(KIND_RENDERBUFFER, 0)));
  }

  createShader(type: number): WebGLShader | null {
    const kind = toInt(type);
    if (kind !== C1.VERTEX_SHADER && kind !== C1.FRAGMENT_SHADER) {
      this.#setError(C1.INVALID_ENUM);
      return null;
    }
    const shader = new WebGLShader(CTOR, this.#create(KIND_SHADER, kind));
    this.#shaderTypes.set(shader, kind);
    return this.#register(shader);
  }

  createTexture(): WebGLTexture | null {
    return this.#trackTexture(new WebGLTexture(CTOR, this.#create(KIND_TEXTURE, 0)));
  }

  cullFace(mode: number): void {
    const value = mode >>> 0;
    const valid = value === C1.FRONT || value === C1.BACK || value === C1.FRONT_AND_BACK;
    if (valid && value === this.#cullFace) return;
    this.#b().cullFace(value);
    if (valid) this.#cullFace = value;
  }

  deleteBuffer(buffer: unknown): void {
    const owned = this.#deleteTarget(buffer, WebGLBuffer, "deleteBuffer");
    if (owned === null) return;
    const name = WebGLObject.nameOf(owned);
    if (owned === this.#arrayBuffer) this.#arrayBuffer = null;
    this.#boundBuffers.clear();
    for (const [key, bound] of this.#uniformBuffers) {
      if (bound === owned) this.#uniformBuffers.delete(key);
    }
    for (const attrib of this.#attribs) {
      if (attrib.buffer === owned) attrib.buffer = null;
    }
    this.#destroy(owned, KIND_BUFFER);
    // An unbound transform feedback object may still hold the buffer alive.
    if (name > 0) this.#handlesById.set(name, owned);
  }

  deleteFramebuffer(framebuffer: unknown): void {
    const owned = this.#deleteTarget(framebuffer, WebGLFramebuffer, "deleteFramebuffer");
    if (owned === null) return;
    this.#attachments.delete(owned);
    if (owned === this.#framebuffer) this.#framebuffer = null;
    if (owned === this.#readFramebuffer) this.#readFramebuffer = null;
    this.#destroy(owned, KIND_FRAMEBUFFER);
    this.#flushPendingDeletes();
  }

  deleteProgram(program: unknown): void {
    const owned = this.#deleteTarget(program, WebGLProgram, "deleteProgram");
    if (owned === null) return;
    this.#deletedPrograms.add(owned);
    if (owned === this.#currentProgram || this.#isCurrentProgram(owned)) {
      this.#currentProgram = owned;
      this.#program = SHADOW_UNKNOWN;
      this.#sendDelete(owned, KIND_PROGRAM);
      return;
    }
    this.#linkedPrograms.delete(owned);
    this.#destroy(owned, KIND_PROGRAM);
    this.#releaseAttachments(owned);
  }

  deleteRenderbuffer(renderbuffer: unknown): void {
    const owned = this.#deleteTarget(renderbuffer, WebGLRenderbuffer, "deleteRenderbuffer");
    if (owned === null) return;
    this.#detachFromBoundFramebuffers(owned);
    if (owned === this.#renderbuffer) this.#renderbuffer = null;
    this.#destroy(owned, KIND_RENDERBUFFER);
  }

  deleteShader(shader: unknown): void {
    const owned = this.#deleteTarget(shader, WebGLShader, "deleteShader");
    if (owned === null) return;
    this.#deletedShaders.add(owned);
    const programs = this.#shaderPrograms.get(owned);
    if (programs && programs.size > 0) {
      this.#sendDelete(owned, KIND_SHADER);
      return;
    }
    this.#destroy(owned, KIND_SHADER);
  }

  deleteTexture(texture: unknown): void {
    const owned = this.#deleteTarget(texture, WebGLTexture, "deleteTexture");
    if (owned === null) return;
    this.#detachFromBoundFramebuffers(owned);
    this.#boundTextures.clear();
    this.#destroy(owned, KIND_TEXTURE);
  }

  depthFunc(func: number): void {
    const value = func >>> 0;
    const valid = value >= C1.NEVER && value <= C1.ALWAYS;
    if (valid && value === this.#depthFunc) return;
    this.#b().depthFunc(value);
    if (valid) this.#depthFunc = value;
  }

  depthMask(flag: unknown): void {
    const value = !!flag;
    if (value === this.#depthMask) return;
    this.#b().depthMask(value);
    this.#depthMask = value;
  }

  depthRange(zNear: number, zFar: number): void {
    const range = [Number(zNear), Number(zFar)];
    this.#depthRangeValue = range;
    this.#b().depthRange(range[0], range[1]);
  }

  detachShader(program: unknown, shader: unknown): void {
    const ownedProgram = webGlObjectArg(program, WebGLProgram, "detachShader");
    const ownedShader = webGlObjectArg(shader, WebGLShader, "detachShader");
    if (!this.#syncReady()) return;
    if (!this.#requireOwned(ownedProgram) || !this.#requireOwned(ownedShader)) return;
    const attached = this.#programShaders.get(ownedProgram);
    if (!attached || !attached.has(ownedShader)) {
      this.#setError(C1.INVALID_OPERATION);
      return;
    }
    try {
      bridge().webglDetachShader(
        this.#id,
        WebGLObject.nameOf(ownedProgram),
        WebGLObject.nameOf(ownedShader),
      );
    } catch {}
    this.#dropAttachment(ownedProgram, ownedShader);
  }

  disable(cap: number): void {
    const value = cap >>> 0;
    const bit = capBit(value);
    if (bit !== 0 && (this.#capsKnown & bit) !== 0 && (this.#capsEnabled & bit) === 0) {
      return;
    }
    this.#b().disable(value);
    if (bit !== 0) {
      this.#capsEnabled &= ~bit;
      this.#capsKnown |= bit;
    }
  }

  disableVertexAttribArray(index: number): void {
    const at = toInt(index);
    const attrib = this.#attrib(at);
    if (attrib) attrib.enabled = false;
    this.#b().disableVertexAttribArray(at);
  }

  drawArrays(mode: number, first: number, count: number): void {
    this.#ensureSize();
    this.#b().drawArrays(toInt(mode), toInt(first), toInt(count));
    this.#markDrawn();
  }

  drawElements(mode: number, count: number, type: number, offset: number): void {
    const modeValue = toInt(mode);
    const countValue = toInt(count);
    const typeValue = toInt(type);
    const at = Number(offset);
    if (!Number.isFinite(at) || at < 0) {
      this.#setError(C1.INVALID_VALUE);
      return;
    }
    this.#ensureSize();
    this.#b().drawElements(modeValue, countValue, typeValue, at);
    this.#markDrawn();
  }

  enable(cap: number): void {
    const value = cap >>> 0;
    const bit = capBit(value);
    if (bit !== 0 && (this.#capsKnown & bit) !== 0 && (this.#capsEnabled & bit) !== 0) {
      return;
    }
    this.#b().enable(value);
    if (bit !== 0) {
      this.#capsEnabled |= bit;
      this.#capsKnown |= bit;
    }
  }

  enableVertexAttribArray(index: number): void {
    const at = toInt(index);
    const attrib = this.#attrib(at);
    if (attrib) attrib.enabled = true;
    this.#b().enableVertexAttribArray(at);
  }

  finish(): void {
    // Commands execute synchronously in Rust; ending the frame here would clear the buffer.
    this.#flushSized();
  }

  flush(): void {
    this.#flushSized();
  }

  #colorAttachmentAllowed(attachment: number): boolean {
    const value = attachment >>> 0;
    if (value >= C2.COLOR_ATTACHMENT1 && value <= C2.COLOR_ATTACHMENT15) {
      return this.#webgl2 || this.#hasExt("webgl_draw_buffers");
    }
    return true;
  }

  framebufferRenderbuffer(
    target: number,
    attachment: number,
    renderbufferTarget: number,
    renderbuffer: unknown,
  ): void {
    const t = toInt(target);
    const att = toInt(attachment);
    const rt = toInt(renderbufferTarget);
    const value = webGlNullableObjectArg(
      renderbuffer,
      WebGLRenderbuffer,
      "framebufferRenderbuffer",
    );
    if (value !== null && !this.#live.has(value)) {
      this.#setError(C1.INVALID_OPERATION);
      return;
    }
    if (!this.#colorAttachmentAllowed(att)) {
      this.#setError(C1.INVALID_ENUM);
      return;
    }
    if (rt === C1.RENDERBUFFER) {
      this.#recordAttachment(t, att, "renderbuffer", value);
    }
    this.#b().framebufferRenderbuffer(t, att, rt, nameOf(value));
  }

  framebufferTexture2D(
    target: number,
    attachment: number,
    textarget: number,
    texture: unknown,
    level: number,
  ): void {
    const t = toInt(target);
    const att = toInt(attachment);
    const texTarget = toInt(textarget);
    const lvl = toInt(level);
    const value = webGlNullableObjectArg(texture, WebGLTexture, "framebufferTexture2D");
    if (value !== null && !this.#live.has(value)) {
      this.#setError(C1.INVALID_OPERATION);
      return;
    }
    if (!this.#colorAttachmentAllowed(att)) {
      this.#setError(C1.INVALID_ENUM);
      return;
    }
    this.#recordAttachment(t, att, "texture", value);
    this.#b().framebufferTexture2D(t, att, texTarget, nameOf(value), lvl);
  }

  frontFace(mode: number): void {
    const value = mode >>> 0;
    const valid = value === C1.CW || value === C1.CCW;
    if (valid && value === this.#frontFace) return;
    this.#b().frontFace(value);
    if (valid) this.#frontFace = value;
  }

  generateMipmap(target: number): void {
    this.#b().generateMipmap(toInt(target));
  }

  getActiveAttrib(program: unknown, index: number): WebGLActiveInfo | null {
    return this.#activeInfo(program, index, "getActiveAttrib");
  }

  getActiveUniform(program: unknown, index: number): WebGLActiveInfo | null {
    return this.#activeInfo(program, index, "getActiveUniform");
  }

  getAttachedShaders(program: unknown): WebGLShader[] | null {
    const ownedProgram = webGlObjectArg(program, WebGLProgram, "getAttachedShaders");
    if (this.#lost) return null;
    if (!this.#requireOwned(ownedProgram)) return null;
    const set = this.#programShaders.get(ownedProgram);
    if (!set) return [];
    const out: WebGLShader[] = [];
    for (const shader of set) {
      if (this.#live.has(shader) || this.#deleted.has(shader)) out.push(shader);
    }
    return out;
  }

  getAttribLocation(program: unknown, name: string): number {
    const ownedProgram = webGlObjectArg(program, WebGLProgram, "getAttribLocation");
    if (!this.#syncReady()) return -1;
    if (!this.#requireOwned(ownedProgram)) return -1;
    if (!this.#live.has(ownedProgram)) {
      this.#setError(C1.INVALID_VALUE);
      return -1;
    }
    if (!this.#linkedPrograms.has(ownedProgram)) {
      this.#setError(C1.INVALID_OPERATION);
      return -1;
    }
    const text = String(name);
    if (!isAttribNameValid(text, this.#webgl2)) {
      this.#setError(C1.INVALID_VALUE);
      return -1;
    }
    try {
      return bridge().webglGetAttribLocation(this.#id, WebGLObject.nameOf(ownedProgram), text) | 0;
    } catch {
      return -1;
    }
  }

  getBufferParameter(target: number, pname: number): number | null {
    if (!this.#syncReady()) return null;
    const t = toInt(target);
    const key = t >>> 0;
    const validTarget =
      isBufferTarget(key) &&
      (this.#webgl2 || key === C1.ARRAY_BUFFER || key === C1.ELEMENT_ARRAY_BUFFER);
    if (!validTarget) {
      this.#setError(C1.INVALID_ENUM);
      return null;
    }
    const name = toInt(pname);
    if (name !== C1.BUFFER_SIZE && name !== C1.BUFFER_USAGE) {
      this.#setError(C1.INVALID_ENUM);
      return null;
    }
    const bound = this.#boundBufferFor(key);
    if (bound === null) {
      this.#setError(C1.INVALID_OPERATION);
      return null;
    }
    if (name === C1.BUFFER_USAGE) {
      return this.#bufferUsage.get(bound) ?? C1.STATIC_DRAW;
    }
    try {
      const value = optionalBridgeInt(bridge().webglGetBufferParameter(this.#id, t, name));
      return this.#lost ? null : value;
    } catch {
      return null;
    }
  }

  getError(): number {
    if (!this.#lost) {
      // The flush itself can discover the loss, so `#lost` is read again before Rust answers.
      this.#ensureSize();
      this.#cmd.flush();
    }
    if (this.#lost) {
      this.#cmd.reset();
      if (this.#lostErrorPending) {
        this.#lostErrorPending = false;
        return C1.CONTEXT_LOST_WEBGL;
      }
      const lostError = this.#pendingError;
      this.#pendingError = 0;
      return lostError !== 0 ? lostError : C1.NO_ERROR;
    }
    try {
      const rustErr = bridge().webglGetError(this.#id) | 0;
      const shimErr = this.#pendingError;
      this.#pendingError = 0;
      return rustErr !== 0 ? rustErr : shimErr;
    } catch {
      const shimErr = this.#pendingError;
      this.#pendingError = 0;
      return shimErr;
    }
  }

  getFramebufferAttachmentParameter(
    target: number,
    attachment: number,
    pname: number,
  ): number | WebGLTexture | WebGLRenderbuffer | null {
    const name = toInt(pname);
    const objectName = name === C1.FRAMEBUFFER_ATTACHMENT_OBJECT_NAME;
    if (!this.#syncReady()) return null;
    const targetName = toInt(target);
    if (
      !this.#webgl2 &&
      (targetName === C2.READ_FRAMEBUFFER || targetName === C2.DRAW_FRAMEBUFFER)
    ) {
      this.#setError(C1.INVALID_ENUM);
      return null;
    }
    if (!this.#colorAttachmentAllowed(attachment)) {
      this.#setError(C1.INVALID_ENUM);
      return null;
    }
    const tracked = this.#attachmentRecordFor(targetName, attachment);
    const deletedTracked =
      tracked !== null && this.#deleted.has(tracked.object) ? tracked : null;
    try {
      const handle = optionalBridgeInt(
        bridge().webglGetFramebufferAttachmentParameter(
          this.#id,
          toInt(target),
          toInt(attachment),
          name,
        ),
      );
      if (handle === null) {
        // WebGL 1 keeps DEPTH_STENCIL_ATTACHMENT independent, so Rust reports an error when
        // depth and stencil hold other images; the tracked attachment point still answers.
        if (
          name === C1.FRAMEBUFFER_ATTACHMENT_OBJECT_TYPE &&
          !this.#webgl2 &&
          tracked !== null
        ) {
          return tracked.kind === "texture" ? C1.TEXTURE : C1.RENDERBUFFER;
        }
        return null;
      }
      if (!objectName) {
        if (
          name === C1.FRAMEBUFFER_ATTACHMENT_OBJECT_TYPE &&
          handle === C1.NONE &&
          deletedTracked !== null
        ) {
          return deletedTracked.kind === "texture" ? C1.TEXTURE : C1.RENDERBUFFER;
        }
        return handle;
      }
      if (handle === 0) {
        if (!this.#webgl2) {
          const type = optionalBridgeInt(
            bridge().webglGetFramebufferAttachmentParameter(
              this.#id,
              toInt(target),
              toInt(attachment),
              C1.FRAMEBUFFER_ATTACHMENT_OBJECT_TYPE,
            ),
          );
          if (type === C1.NONE) {
            this.#setError(C1.INVALID_ENUM);
          } else if (type === null && tracked !== null) {
            return tracked.object;
          }
        }
        return deletedTracked !== null ? deletedTracked.object : null;
      }
      const type = optionalBridgeInt(
        bridge().webglGetFramebufferAttachmentParameter(
          this.#id,
          toInt(target),
          toInt(attachment),
          C1.FRAMEBUFFER_ATTACHMENT_OBJECT_TYPE,
        ),
      );
      if (type === C1.TEXTURE) {
        const texture = this.#textures.get(handle);
        if (texture !== undefined) return texture;
        if (
          deletedTracked !== null &&
          deletedTracked.kind === "texture" &&
          deletedTracked.id === handle
        ) {
          return deletedTracked.object;
        }
        return null;
      }
      if (type === C1.RENDERBUFFER) {
        const renderbuffer = this.#renderbuffers.get(handle);
        if (renderbuffer !== undefined) return renderbuffer;
        if (
          deletedTracked !== null &&
          deletedTracked.kind === "renderbuffer" &&
          deletedTracked.id === handle
        ) {
          return deletedTracked.object;
        }
        return null;
      }
      return deletedTracked !== null && type === null ? deletedTracked.object : null;
    } catch {
      return null;
    }
  }

  getParameter(pname: number): unknown {
    if (!this.#syncReady()) return null;
    const name = toInt(pname);
    if (name === C1.CURRENT_PROGRAM) return this.#binding(name);
    if (name === C1.ARRAY_BUFFER_BINDING) return this.#binding(name);
    if (name === C1.ELEMENT_ARRAY_BUFFER_BINDING) return this.#elementArrayBufferBinding();
    if (name === C1.FRAMEBUFFER_BINDING) return this.#framebuffer;
    if (name === C1.RENDERBUFFER_BINDING) return this.#renderbuffer;
    if (
      name >= DRAW_BUFFER0_WEBGL &&
      name < DRAW_BUFFER0_WEBGL + MAX_DRAW_BUFFERS &&
      this.#framebuffer === null &&
      (this.#webgl2 || this.#hasExt("webgl_draw_buffers"))
    ) {
      return name === DRAW_BUFFER0_WEBGL ? this.#defaultDrawBuffer : C1.NONE;
    }
    if (name === C1.TEXTURE_BINDING_2D) return this.#binding(name);
    if (name === C1.TEXTURE_BINDING_CUBE_MAP) return this.#binding(name);
    if (name === C1.VENDOR) return "Kitesurf";
    if (name === C1.RENDERER) return "Kitesurf Software WebGL";
    if (name === C1.VERSION) return this.#webgl2 ? "WebGL 2.0 (Kitesurf)" : "WebGL 1.0 (Kitesurf)";
    if (name === C1.COLOR_CLEAR_VALUE) {
      const live = this.#liveFloatParameter(name);
      return live ?? new Float32Array(this.#clearColorValue);
    }
    if (name === C1.BLEND_COLOR) {
      const live = this.#liveFloatParameter(name);
      return live ?? new Float32Array(this.#blendColorValue);
    }
    if (name === C1.DEPTH_RANGE) {
      const live = this.#liveFloatParameter(name);
      return live ?? new Float32Array(this.#depthRangeValue);
    }
    if (name === C1.SHADING_LANGUAGE_VERSION) {
      return this.#webgl2 ? "WebGL GLSL ES 3.00" : "WebGL GLSL ES 1.00";
    }
    if (name === C1.UNPACK_COLORSPACE_CONVERSION_WEBGL) {
      return this.#unpackColorspaceConversion;
    }
    if (name === C1.GENERATE_MIPMAP_HINT) return this.#mipmapHint;
    if (name === C2.FRAGMENT_SHADER_DERIVATIVE_HINT) {
      if (this.#webgl2 || this.#hasExt("oes_standard_derivatives")) return this.#derivativeHint;
      this.#setError(C1.INVALID_ENUM);
      return null;
    }
    if (name === UNMASKED_VENDOR_WEBGL) {
      if (!this.#hasExt("webgl_debug_renderer_info")) {
        this.#setError(C1.INVALID_ENUM);
        return null;
      }
      return "Kitesurf";
    }
    if (name === UNMASKED_RENDERER_WEBGL) {
      if (!this.#hasExt("webgl_debug_renderer_info")) {
        this.#setError(C1.INVALID_ENUM);
        return null;
      }
      return "Kitesurf Software WebGL";
    }
    if (name === C2.VERTEX_ARRAY_BINDING) {
      if (!this.#webgl2 && !this.#hasExt("oes_vertex_array_object")) {
        this.#setError(C1.INVALID_ENUM);
        return null;
      }
      const live = this.#liveBinding(name);
      return live !== undefined ? live : this.#vertexArray;
    }
    if (this.#webgl2) {
      if (name === C2.MAX_CLIENT_WAIT_TIMEOUT_WEBGL) return MAX_CLIENT_WAIT_TIMEOUT_NANOS;
      if (name === C2.DRAW_FRAMEBUFFER_BINDING) return this.#framebuffer;
      if (name === C2.READ_FRAMEBUFFER_BINDING) return this.#readFramebuffer;
      if (name === C2.TEXTURE_BINDING_3D) return this.#binding(name);
      if (name === C2.TEXTURE_BINDING_2D_ARRAY) return this.#binding(name);
      if (name === C2.SAMPLER_BINDING) {
        return this.#samplers.get(this.#glParameter(C2.ACTIVE_TEXTURE) - C1.TEXTURE0) ?? null;
      }
      if (name === C2.UNIFORM_BUFFER_BINDING) {
        return this.#uniformBuffers.get(C2.UNIFORM_BUFFER) ?? null;
      }
      if (name === C2.COPY_READ_BUFFER_BINDING) {
        return this.#uniformBuffers.get(C2.COPY_READ_BUFFER) ?? null;
      }
      if (name === C2.COPY_WRITE_BUFFER_BINDING) {
        return this.#uniformBuffers.get(C2.COPY_WRITE_BUFFER) ?? null;
      }
      if (name === C2.PIXEL_PACK_BUFFER_BINDING) {
        return this.#uniformBuffers.get(C2.PIXEL_PACK_BUFFER) ?? null;
      }
      if (name === C2.PIXEL_UNPACK_BUFFER_BINDING) {
        return this.#uniformBuffers.get(C2.PIXEL_UNPACK_BUFFER) ?? null;
      }
      if (name === C2.TRANSFORM_FEEDBACK_BINDING) {
        const live = this.#liveBinding(name);
        return live !== undefined ? live : this.#transformFeedback;
      }
      if (name === C2.TRANSFORM_FEEDBACK_BUFFER_BINDING) {
        return this.#uniformBuffers.get(C2.TRANSFORM_FEEDBACK_BUFFER) ?? null;
      }
    }
    if (
      name === C2.IMPLEMENTATION_COLOR_READ_FORMAT ||
      name === C2.IMPLEMENTATION_COLOR_READ_TYPE
    ) {
      try {
        const value = bridge().webglGetParameter(this.#id, name);
        return value === null || value === undefined ? null : value;
      } catch {
        return null;
      }
    }
    try {
      return bridge().webglGetParameter(this.#id, name);
    } catch {
      return null;
    }
  }

  getProgramInfoLog(program: unknown): string | null {
    const ownedProgram = webGlObjectArg(program, WebGLProgram, "getProgramInfoLog");
    if (!this.#syncReady()) return null;
    if (!this.#requireOwned(ownedProgram)) return null;
    try {
      const log = bridge().webglGetProgramInfoLog(this.#id, WebGLObject.nameOf(ownedProgram));
      return typeof log === "string" ? log : null;
    } catch {
      return null;
    }
  }

  getProgramParameter(program: unknown, pname: number): unknown {
    const ownedProgram = webGlObjectArg(program, WebGLProgram, "getProgramParameter");
    if (!this.#syncReady()) return null;
    if (!this.#requireOwned(ownedProgram)) return null;
    const name = toInt(pname);
    if (name === COMPLETION_STATUS_KHR) {
      if (!this.#hasExt("khr_parallel_shader_compile")) {
        this.#setError(C1.INVALID_ENUM);
        return null;
      }
      return true;
    }
    const valid =
      name === C1.DELETE_STATUS ||
      name === C1.LINK_STATUS ||
      name === C1.VALIDATE_STATUS ||
      name === C1.ATTACHED_SHADERS ||
      name === C1.ACTIVE_UNIFORMS ||
      name === C1.ACTIVE_ATTRIBUTES ||
      (this.#webgl2 &&
        (name === C2.ACTIVE_UNIFORM_BLOCKS ||
          name === C2.TRANSFORM_FEEDBACK_VARYINGS ||
          name === C2.TRANSFORM_FEEDBACK_BUFFER_MODE));
    if (!valid) {
      this.#setError(C1.INVALID_ENUM);
      return null;
    }
    if (name === C1.ATTACHED_SHADERS) {
      return this.#programShaders.get(ownedProgram)?.size ?? 0;
    }
    if (name === C1.DELETE_STATUS && this.#deletedPrograms.has(ownedProgram)) return true;
    try {
      const value = optionalBridgeInt(
        bridge().webglGetProgramParameter(this.#id, WebGLObject.nameOf(ownedProgram), name),
      );
      if (value === null) return null;
      if (name === C1.LINK_STATUS || name === C1.VALIDATE_STATUS || name === C1.DELETE_STATUS) {
        return !!value;
      }
      return value;
    } catch {
      return null;
    }
  }

  getRenderbufferParameter(target: number, pname: number): number | null {
    if (!this.#syncReady()) return null;
    const targetName = toInt(target);
    const name = toInt(pname);
    if (targetName !== C1.RENDERBUFFER) {
      this.#setError(C1.INVALID_ENUM);
      return null;
    }
    if (!this.#webgl2 && name === C2.RENDERBUFFER_SAMPLES) {
      this.#setError(C1.INVALID_ENUM);
      return null;
    }
    try {
      return optionalBridgeInt(
        bridge().webglGetRenderbufferParameter(this.#id, targetName, name),
      );
    } catch {
      return null;
    }
  }

  getShaderInfoLog(shader: unknown): string | null {
    const ownedShader = webGlObjectArg(shader, WebGLShader, "getShaderInfoLog");
    if (!this.#syncReady()) return null;
    if (!this.#requireOwned(ownedShader)) return null;
    try {
      const log = bridge().webglGetShaderInfoLog(this.#id, WebGLObject.nameOf(ownedShader));
      return typeof log === "string" ? log : null;
    } catch {
      return null;
    }
  }

  getShaderParameter(shader: unknown, pname: number): unknown {
    const ownedShader = webGlObjectArg(shader, WebGLShader, "getShaderParameter");
    if (!this.#syncReady()) return null;
    if (!this.#requireOwned(ownedShader)) return null;
    const name = toInt(pname);
    if (name === C1.SHADER_TYPE) {
      return this.#shaderTypes.get(ownedShader) ?? 0;
    }
    if (name === COMPLETION_STATUS_KHR) {
      if (!this.#hasExt("khr_parallel_shader_compile")) {
        this.#setError(C1.INVALID_ENUM);
        return null;
      }
      return true;
    }
    if (name !== C1.DELETE_STATUS && name !== C1.COMPILE_STATUS) {
      this.#setError(C1.INVALID_ENUM);
      return null;
    }
    if (name === C1.DELETE_STATUS && this.#deletedShaders.has(ownedShader)) return true;
    try {
      const value = optionalBridgeInt(
        bridge().webglGetShaderParameter(this.#id, WebGLObject.nameOf(ownedShader), name),
      );
      if (value === null) return null;
      if (name === C1.COMPILE_STATUS || name === C1.DELETE_STATUS) return !!value;
      return value;
    } catch {
      return null;
    }
  }

  getShaderPrecisionFormat(
    shaderType: number,
    precisionType: number,
  ): WebGLShaderPrecisionFormat | null {
    if (!this.#syncReady()) return null;
    try {
      const info = bridge().webglGetShaderPrecisionFormat(
        this.#id,
        toInt(shaderType),
        toInt(precisionType),
      );
      if (info)
        return new WebGLShaderPrecisionFormat(CTOR, info.rangeMin, info.rangeMax, info.precision);
    } catch {}
    return new WebGLShaderPrecisionFormat(CTOR, 127, 127, 23);
  }

  getShaderSource(shader: unknown): string | null {
    const ownedShader = webGlObjectArg(shader, WebGLShader, "getShaderSource");
    if (!this.#syncReady()) return null;
    if (!this.#requireOwned(ownedShader)) return null;
    const source = this.#shaderSources.get(ownedShader);
    if (typeof source === "string") return source;
    try {
      const text = bridge().webglGetShaderSource(this.#id, WebGLObject.nameOf(ownedShader));
      return typeof text === "string" ? text : null;
    } catch {
      return null;
    }
  }

  getTexParameter(target: number, pname: number): number | boolean | null {
    if (!this.#syncReady()) return null;
    const targetName = toInt(target);
    if (
      !this.#webgl2 &&
      targetName !== C1.TEXTURE_2D &&
      targetName !== C1.TEXTURE_CUBE_MAP
    ) {
      this.#setError(C1.INVALID_ENUM);
      return null;
    }
    const name = toInt(pname);
    try {
      const raw = bridge().webglGetTexParameter(this.#id, targetName, name);
      if (Number.isNaN(raw)) return null;
      if (name === C2.TEXTURE_IMMUTABLE_FORMAT) return raw !== 0;
      return raw;
    } catch {
      return null;
    }
  }

  getUniform(program: unknown, location: unknown): unknown {
    if (program === null || program === undefined) {
      throw new TypeError(
        "Failed to execute 'getUniform': argument is not of type 'WebGLProgram'.",
      );
    }
    if (!(program instanceof WebGLProgram)) {
      if (typeof program !== "object") {
        throw new TypeError(
          "Failed to execute 'getUniform': argument is not of type 'WebGLProgram'.",
        );
      }
      return null;
    }
    if (location === null || location === undefined) {
      throw new TypeError(
        "Failed to execute 'getUniform': argument is not of type 'WebGLUniformLocation'.",
      );
    }
    if (!(location instanceof WebGLUniformLocation)) {
      if (typeof location !== "object") {
        throw new TypeError(
          "Failed to execute 'getUniform': argument is not of type 'WebGLUniformLocation'.",
        );
      }
      return null;
    }
    const ownedProgram = program;
    if (this.#lost) return null;
    if (!this.#requireOwned(ownedProgram)) return null;
    if (
      WebGLUniformLocation.contextOf(location) !== this ||
      WebGLUniformLocation.programOf(location) !== ownedProgram
    ) {
      this.#setError(C1.INVALID_OPERATION);
      return null;
    }
    if (
      WebGLUniformLocation.linkGenOf(location) !== (this.#programLinkGen.get(ownedProgram) ?? 0)
    ) {
      this.#setError(C1.INVALID_OPERATION);
      return null;
    }
    const loc = WebGLUniformLocation.locationOf(location);
    if (loc < 0) return null;
    const handle = bridge();
    if (typeof handle.webglGetUniform !== "function") return null;
    this.#flushSized();
    try {
      return handle.webglGetUniform(this.#id, WebGLObject.nameOf(ownedProgram), loc);
    } catch {
      return null;
    }
  }

  getUniformLocation(program: unknown, name: string): WebGLUniformLocation | null {
    const ownedProgram = webGlObjectArg(program, WebGLProgram, "getUniformLocation");
    if (!this.#syncReady()) return null;
    if (!this.#ownedPrograms.has(ownedProgram)) {
      this.#setError(C1.INVALID_OPERATION);
      return null;
    }
    if (!this.#live.has(ownedProgram)) {
      this.#setError(C1.INVALID_VALUE);
      return null;
    }
    if (!this.#linkedPrograms.has(ownedProgram)) {
      this.#setError(C1.INVALID_OPERATION);
      return null;
    }
    const text = String(name);
    if (!isUniformNameValid(text, this.#webgl2)) {
      this.#setError(C1.INVALID_VALUE);
      return null;
    }
    if (text.startsWith("gl_")) return null;
    try {
      const location = bridge().webglGetUniformLocation(
        this.#id,
        WebGLObject.nameOf(ownedProgram),
        text,
      );
      return location >= 0
        ? new WebGLUniformLocation(
            CTOR,
            location,
            ownedProgram,
            this.#programLinkGen.get(ownedProgram) ?? 0,
            this,
          )
        : null;
    } catch {
      return null;
    }
  }

  getVertexAttrib(index: number, pname: number): unknown {
    const name = toInt(pname);
    if (name === C2.VERTEX_ATTRIB_ARRAY_DIVISOR) {
      if (!this.#webgl2 && !this.#hasExt("angle_instanced_arrays")) {
        this.#setError(C1.INVALID_ENUM);
        return null;
      }
    }
    const handle = bridge();
    if (typeof handle.webglGetVertexAttrib === "function") {
      this.#flushSized();
      try {
        const raw = handle.webglGetVertexAttrib(this.#id, toInt(index) >>> 0, name >>> 0);
        if (name === C1.VERTEX_ATTRIB_ARRAY_BUFFER_BINDING) {
          const id = typeof raw === "number" ? raw | 0 : 0;
          if (id <= 0) return null;
          const bound = this.#handlesById.get(id);
          return bound instanceof WebGLBuffer ? bound : null;
        }
        if (name === C1.CURRENT_VERTEX_ATTRIB) {
          const attrib = this.#attrib(index);
          if (attrib && attrib.genericKind !== "f32") return copyGenericAttrib(attrib);
          const source = raw ?? (attrib ? attrib.value : null);
          return new Float32Array(floatArrayOf(source));
        }
        return raw;
      } catch {}
    }
    const attrib = this.#attrib(index);
    if (!attrib) return null;
    switch (name) {
      case C1.VERTEX_ATTRIB_ARRAY_ENABLED:
        return attrib.enabled;
      case C1.VERTEX_ATTRIB_ARRAY_SIZE:
        return attrib.size;
      case C1.VERTEX_ATTRIB_ARRAY_TYPE:
        return attrib.type;
      case C1.VERTEX_ATTRIB_ARRAY_STRIDE:
        return attrib.stride;
      case C1.VERTEX_ATTRIB_ARRAY_NORMALIZED:
        return attrib.normalized;
      case C1.VERTEX_ATTRIB_ARRAY_POINTER:
        return attrib.offset;
      case C1.VERTEX_ATTRIB_ARRAY_BUFFER_BINDING:
        return attrib.buffer;
      case C1.CURRENT_VERTEX_ATTRIB:
        return copyGenericAttrib(attrib);
      case C2.VERTEX_ATTRIB_ARRAY_DIVISOR:
        return attrib.divisor;
      case C2.VERTEX_ATTRIB_ARRAY_INTEGER:
        return attrib.integer;
      default:
        return null;
    }
  }

  getVertexAttribOffset(index: number, pname: number): number {
    const name = toInt(pname);
    const handle = bridge();
    if (typeof handle.webglGetVertexAttribOffset === "function") {
      this.#flushSized();
      try {
        return handle.webglGetVertexAttribOffset(this.#id, toInt(index) >>> 0, name >>> 0) | 0;
      } catch {}
    }
    if (name !== C1.VERTEX_ATTRIB_ARRAY_POINTER) return 0;
    return this.#attrib(index)?.offset ?? 0;
  }

  hint(target: number, mode: number): void {
    if (this.#lost) return;
    const value = toInt(mode);
    if (value !== C1.FASTEST && value !== C1.NICEST && value !== C1.DONT_CARE) {
      this.#setError(C1.INVALID_ENUM);
      return;
    }
    const name = toInt(target);
    if (name === C1.GENERATE_MIPMAP_HINT) {
      this.#mipmapHint = value;
      return;
    }
    if (name === C2.FRAGMENT_SHADER_DERIVATIVE_HINT) {
      if (this.#webgl2 || this.#hasExt("oes_standard_derivatives")) {
        this.#derivativeHint = value;
        return;
      }
    }
    this.#setError(C1.INVALID_ENUM);
  }

  isBuffer(buffer: unknown): boolean {
    void this.#lost;
    if (buffer === null || buffer === undefined) return false;
    if (!(buffer instanceof WebGLBuffer)) {
      throw new TypeError("Failed to execute 'isBuffer': argument is not of type 'WebGLBuffer'.");
    }
    if (this.#lost) return false;
    return this.#live.has(buffer) && this.#everBound.has(buffer);
  }

  isEnabled(cap: number): boolean {
    if (!this.#syncReady()) return false;
    try {
      return !!bridge().webglIsEnabled(this.#id, toInt(cap));
    } catch {
      return false;
    }
  }

  isFramebuffer(framebuffer: unknown): boolean {
    void this.#lost;
    if (framebuffer === null || framebuffer === undefined) return false;
    if (!(framebuffer instanceof WebGLFramebuffer)) {
      throw new TypeError(
        "Failed to execute 'isFramebuffer': argument is not of type 'WebGLFramebuffer'.",
      );
    }
    if (this.#lost) return false;
    return this.#live.has(framebuffer) && this.#everBound.has(framebuffer);
  }

  isProgram(program: unknown): boolean {
    void this.#lost;
    if (program === null || program === undefined) return false;
    if (!(program instanceof WebGLProgram)) {
      throw new TypeError("Failed to execute 'isProgram': argument is not of type 'WebGLProgram'.");
    }
    if (this.#lost) return false;
    this.#reapDeletedProgramIfInactive(program);
    return this.#live.has(program);
  }

  isRenderbuffer(renderbuffer: unknown): boolean {
    void this.#lost;
    if (renderbuffer === null || renderbuffer === undefined) return false;
    if (!(renderbuffer instanceof WebGLRenderbuffer)) {
      throw new TypeError(
        "Failed to execute 'isRenderbuffer': argument is not of type 'WebGLRenderbuffer'.",
      );
    }
    if (this.#lost) return false;
    return this.#live.has(renderbuffer) && this.#everBound.has(renderbuffer);
  }

  isShader(shader: unknown): boolean {
    void this.#lost;
    if (shader === null || shader === undefined) return false;
    if (!(shader instanceof WebGLShader)) {
      throw new TypeError("Failed to execute 'isShader': argument is not of type 'WebGLShader'.");
    }
    if (this.#lost) return false;
    if (this.#deletedShaders.has(shader)) {
      const programs = this.#shaderPrograms.get(shader);
      if (programs) {
        for (const program of [...programs]) this.#reapDeletedProgramIfInactive(program);
      }
    }
    return this.#live.has(shader);
  }

  isTexture(texture: unknown): boolean {
    void this.#lost;
    if (texture === null || texture === undefined) return false;
    if (!(texture instanceof WebGLTexture)) {
      throw new TypeError("Failed to execute 'isTexture': argument is not of type 'WebGLTexture'.");
    }
    if (this.#lost) return false;
    return this.#live.has(texture) && this.#everBound.has(texture);
  }

  lineWidth(width: number): void {
    this.#b().lineWidth(Number(width));
  }

  linkProgram(program: unknown): void {
    const ownedProgram = webGlObjectArg(program, WebGLProgram, "linkProgram");
    if (!this.#syncReady()) return;
    if (!this.#requireOwned(ownedProgram)) return;
    this.#linkGeneration += 1;
    this.#programLinkGen.set(ownedProgram, this.#linkGeneration);
    const name = WebGLObject.nameOf(ownedProgram);
    try {
      bridge().webglLinkProgram(this.#id, name);
    } catch {}
    let linked = false;
    try {
      linked = !!bridge().webglGetProgramParameter(this.#id, name, C1.LINK_STATUS);
    } catch {}
    if (linked) this.#linkedPrograms.add(ownedProgram);
    else this.#linkedPrograms.delete(ownedProgram);
    if (name === this.#program) this.#program = SHADOW_UNKNOWN;
  }

  pixelStorei(pname: number, param: number): void {
    const name = pname >>> 0;
    const value = toInt(param);
    if (name === C1.UNPACK_COLORSPACE_CONVERSION_WEBGL) {
      if (value !== C1.NONE && value !== C1.BROWSER_DEFAULT_WEBGL) {
        this.#setError(C1.INVALID_VALUE);
        return;
      }
      if (value === this.#unpackColorspaceConversion) return;
      this.#unpackColorspaceConversion = value;
      this.#b().pixelStorei(name, value);
      return;
    }
    const valid = validPixelStore(name, value);
    if (valid && this.#pixelStore.get(name) === value) return;
    this.#b().pixelStorei(name, value);
    if (valid) this.#pixelStore.set(name, value);
  }

  polygonOffset(factor: number, units: number): void {
    this.#b().polygonOffset(Number(factor), Number(units));
  }

  // eslint-disable-next-line max-params -- WebGL keeps its WebIDL positional signature.
  readPixels(
    x: number,
    y: number,
    width: number,
    height: number,
    format: number,
    type: number,
    pixels: unknown,
    dstOffset = 0,
  ): void {
    if (!this.#syncReady()) return;
    if (this.#webgl2 && (this.#uniformBuffers.get(C2.PIXEL_PACK_BUFFER) ?? null) !== null) {
      if (typeof pixels !== "number") {
        this.#setError(C1.INVALID_OPERATION);
        return;
      }
      if (!Number.isFinite(pixels) || pixels < 0) {
        this.#setError(C1.INVALID_VALUE);
        return;
      }
      try {
        bridge().webglReadPixelsToPbo(
          this.#id,
          toInt(x),
          toInt(y),
          toInt(width),
          toInt(height),
          toInt(format),
          toInt(type),
          pixels >>> 0,
        );
      } catch {}
      return;
    }
    if (typeof pixels === "number") {
      this.#setError(C1.INVALID_OPERATION);
      return;
    }
    if (pixels === null) {
      this.#setError(C1.INVALID_VALUE);
      return;
    }
    if (typeof pixels !== "object") return;
    const destinationOffset = toIndex(dstOffset);
    const view = ArrayBuffer.isView(pixels) ? pixels : null;
    const glType = toInt(type);
    // Color reads never accept the combined depth-stencil types, whatever the view.
    if (glType === C2.UNSIGNED_INT_24_8 || glType === C2.FLOAT_32_UNSIGNED_INT_24_8_REV) {
      this.#setError(C1.INVALID_ENUM);
      return;
    }
    if (view !== null && !viewMatchesGlType(view, glType, this.#webgl2)) {
      this.#setError(C1.INVALID_OPERATION);
      return;
    }
    let target: Uint8Array;
    let raw: Uint8Array | null = null;
    let start = 0;
    if (view !== null) {
      const per = elementBytesOf(view);
      const totalElements = Math.floor(view.byteLength / per);
      if (destinationOffset < 0 || destinationOffset > totalElements) {
        this.#setError(C1.INVALID_VALUE);
        return;
      }
      start = destinationOffset * per;
      target =
        start < view.byteLength
          ? new Uint8Array(view.buffer, view.byteOffset + start, view.byteLength - start)
          : EMPTY_UINT8;
    } else {
      raw = unwrapBuffer(pixels);
      if (raw === null) {
        let bytes: Uint8Array;
        try {
          bytes = bridge().webglReadPixels(
            this.#id,
            toInt(x),
            toInt(y),
            toInt(width),
            toInt(height),
            toInt(format),
            toInt(type),
          );
        } catch {
          return;
        }
        if (!bytes || bytes.length === 0) return;
        const per = Number(Reflect.get(pixels, "BYTES_PER_ELEMENT")) || 1;
        const byteLength = Number(Reflect.get(pixels, "byteLength"));
        if (!Number.isFinite(byteLength) || byteLength <= 0) return;
        const totalElements = Math.floor(byteLength / per);
        if (destinationOffset < 0 || destinationOffset > totalElements) {
          this.#setError(C1.INVALID_VALUE);
          return;
        }
        const offset = destinationOffset * per;
        if (offset >= byteLength) {
          this.#setError(C1.INVALID_OPERATION);
          return;
        }
        try {
          bridge().webglWriteBuffer?.(
            pixels,
            offset,
            bytes.subarray(0, Math.min(bytes.length, byteLength - offset)),
          );
        } catch {}
        return;
      }
      const per = Math.max(1, Number(Reflect.get(pixels, "BYTES_PER_ELEMENT")) || 1);
      const totalElements = Math.floor(raw.byteLength / per);
      if (destinationOffset < 0 || destinationOffset > totalElements) {
        this.#setError(C1.INVALID_VALUE);
        return;
      }
      start = destinationOffset * per;
      target = start < raw.byteLength ? raw.subarray(start) : EMPTY_UINT8;
    }
    let written = 0;
    try {
      written =
        bridge().webglReadPixelsInto(
          this.#id,
          toInt(x),
          toInt(y),
          toInt(width),
          toInt(height),
          toInt(format),
          toInt(type),
          target,
        ) | 0;
    } catch {
      return;
    }
    if (raw !== null && written > 0 && start < raw.byteLength) {
      const end = Math.min(raw.byteLength, start + written);
      try {
        bridge().webglWriteBuffer?.(pixels, start, raw.subarray(start, end));
      } catch {}
    }
  }

  renderbufferStorage(target: number, internalFormat: number, width: number, height: number): void {
    this.#b().renderbufferStorage(
      toInt(target),
      toInt(internalFormat),
      toInt(width),
      toInt(height),
    );
  }

  sampleCoverage(value: number, invert: unknown): void {
    this.#b().sampleCoverage(Number(value), Boolean(invert));
  }

  scissor(x: number, y: number, width: number, height: number): void {
    this.#ensureSize();
    const sx = x | 0;
    const sy = y | 0;
    const sw = width | 0;
    const sh = height | 0;
    if (sw < 0 || sh < 0) {
      this.#b().scissor(sx, sy, sw, sh);
      return;
    }
    if (
      sx === this.#scissorX &&
      sy === this.#scissorY &&
      sw === this.#scissorW &&
      sh === this.#scissorH
    ) {
      return;
    }
    this.#b().scissor(sx, sy, sw, sh);
    this.#scissorX = sx;
    this.#scissorY = sy;
    this.#scissorW = sw;
    this.#scissorH = sh;
  }

  shaderSource(shader: unknown, source: string): void {
    const ownedShader = webGlObjectArg(shader, WebGLShader, "shaderSource");
    const text = String(source);
    if (!this.#syncReady()) return;
    if (!this.#requireOwned(ownedShader)) return;
    this.#shaderSources.set(ownedShader, text);
    try {
      bridge().webglShaderSource(this.#id, WebGLObject.nameOf(ownedShader), text);
    } catch {}
  }

  stencilFunc(func: number, ref: number, mask: number): void {
    this.#b().stencilFunc(toInt(func), toInt(ref), toInt(mask));
  }

  stencilFuncSeparate(face: number, func: number, ref: number, mask: number): void {
    this.#b().stencilFuncSeparate(toInt(face), toInt(func), toInt(ref), toInt(mask));
  }

  stencilMask(mask: number): void {
    this.#b().stencilMask(toInt(mask));
  }

  stencilMaskSeparate(face: number, mask: number): void {
    this.#b().stencilMaskSeparate(toInt(face), toInt(mask));
  }

  stencilOp(fail: number, zfail: number, zpass: number): void {
    this.#b().stencilOp(toInt(fail), toInt(zfail), toInt(zpass));
  }

  stencilOpSeparate(face: number, fail: number, zfail: number, zpass: number): void {
    this.#b().stencilOpSeparate(toInt(face), toInt(fail), toInt(zfail), toInt(zpass));
  }

  texImage2D(...args: unknown[]): void {
    if (args.length < 9) {
      if (args.length < 6) {
        throw new TypeError("Failed to execute 'texImage2D': 6 arguments required");
      }
      const source = args[5];
      if (source === null || source === undefined || !isTexImageSource(source)) {
        throw new TypeError(
          "Failed to execute 'texImage2D': parameter 6 is not of type 'TexImageSource'.",
        );
      }
      this.#upload(
        toInt(args[0]),
        toInt(args[1]),
        toInt(args[2]),
        toInt(args[3]),
        toInt(args[4]),
        false,
        0,
        0,
        source,
      );
      return;
    }
    const data = args[8];
    const srcOffset = args.length >= 10 ? toIndex(args[9]) : undefined;
    const target = toInt(args[0]);
    const level = toInt(args[1]);
    const internalFormat = toInt(args[2]);
    const width = toInt(args[3]);
    const height = toInt(args[4]);
    if (toInt(args[5]) !== 0) {
      this.#setError(C1.INVALID_VALUE);
      return;
    }
    const format = toInt(args[6]);
    const type = toInt(args[7]);
    this.#noteTextureAllocation(target, width, height);
    const pboBound = this.#webgl2 && !!this.#uniformBuffers.get(C2.PIXEL_UNPACK_BUFFER);
    if (data === null || data === undefined) {
      if (pboBound) {
        this.#setError(C1.INVALID_OPERATION);
        return;
      }
      this.#b().texImage2D(target, level, internalFormat, width, height, format, type, null);
      return;
    }
    if (pboBound) {
      if (isTexImageSource(data) || isBoaArgument(data) || bytesOf(data, srcOffset) !== null) {
        this.#setError(C1.INVALID_OPERATION);
        return;
      }
      this.#texPbo(
        false,
        false,
        target,
        level,
        internalFormat,
        0,
        0,
        0,
        width,
        height,
        1,
        format,
        type,
        toIndex(data),
      );
      return;
    }
    if (ArrayBuffer.isView(data) && !viewMatchesGlType(data, type, this.#webgl2)) {
      this.#setError(C1.INVALID_OPERATION);
      return;
    }
    if (
      this.#texImage2DBoa(
        target,
        level,
        internalFormat,
        width,
        height,
        format,
        type,
        data,
        srcOffset ?? 0,
      )
    ) {
      return;
    }
    if (args.length === 9 && isTexImageSource(data)) {
      this.#upload(target, level, internalFormat, format, type, false, 0, 0, data, width, height);
      return;
    }
    const bytes = bytesOf(data, srcOffset);
    if (bytes) {
      this.#b().texImage2D(target, level, internalFormat, width, height, format, type, bytes);
      return;
    }
    if (!this.#webgl2) {
      throw new TypeError(
        "Failed to execute 'texImage2D': parameter 9 is not of type 'ArrayBufferView'.",
      );
    }
    this.#texPbo(
      false,
      false,
      target,
      level,
      internalFormat,
      0,
      0,
      0,
      width,
      height,
      1,
      format,
      type,
      toIndex(data),
    );
  }

  texSubImage2D(...args: unknown[]): void {
    if (args.length < 9) {
      if (args.length < 7) {
        throw new TypeError("Failed to execute 'texSubImage2D': 7 arguments required");
      }
      const source = args[6];
      if (source === null || source === undefined || !isTexImageSource(source)) {
        throw new TypeError(
          "Failed to execute 'texSubImage2D': parameter 7 is not of type 'TexImageSource'.",
        );
      }
      this.#upload(
        toInt(args[0]),
        toInt(args[1]),
        toInt(args[4]),
        toInt(args[4]),
        toInt(args[5]),
        true,
        toInt(args[2]),
        toInt(args[3]),
        source,
      );
      return;
    }
    const data = args[8];
    const srcOffset = args.length >= 10 ? toIndex(args[9]) : undefined;
    const target = toInt(args[0]);
    const level = toInt(args[1]);
    const x = toInt(args[2]);
    const y = toInt(args[3]);
    const width = toInt(args[4]);
    const height = toInt(args[5]);
    const format = toInt(args[6]);
    const type = toInt(args[7]);
    const pboBound = this.#webgl2 && !!this.#uniformBuffers.get(C2.PIXEL_UNPACK_BUFFER);
    if (data === null || data === undefined) {
      this.#setError(pboBound ? C1.INVALID_OPERATION : C1.INVALID_VALUE);
      return;
    }
    if (pboBound) {
      if (isTexImageSource(data) || isBoaArgument(data) || bytesOf(data, srcOffset) !== null) {
        this.#setError(C1.INVALID_OPERATION);
        return;
      }
      this.#texPbo(
        false,
        true,
        target,
        level,
        format,
        x,
        y,
        0,
        width,
        height,
        1,
        format,
        type,
        toIndex(data),
      );
      return;
    }
    if (ArrayBuffer.isView(data) && !viewMatchesGlType(data, type, this.#webgl2)) {
      this.#setError(C1.INVALID_OPERATION);
      return;
    }
    if (
      this.#texSubImage2DBoa(target, level, x, y, width, height, format, type, data, srcOffset ?? 0)
    ) {
      return;
    }
    if (args.length === 9 && isTexImageSource(data)) {
      this.#upload(target, level, format, format, type, true, x, y, data, width, height);
      return;
    }
    const bytes = bytesOf(data, srcOffset);
    if (bytes) {
      this.#b().texSubImage2D(target, level, x, y, width, height, format, type, bytes);
      return;
    }
    if (!this.#webgl2) {
      throw new TypeError(
        "Failed to execute 'texSubImage2D': parameter 9 is not of type 'ArrayBufferView'.",
      );
    }
    this.#texPbo(
      false,
      true,
      target,
      level,
      format,
      x,
      y,
      0,
      width,
      height,
      1,
      format,
      type,
      toIndex(data),
    );
  }

  texParameterf(target: number, pname: number, param: number): void {
    const targetName = toInt(target);
    if (
      !this.#webgl2 &&
      (targetName === C2.TEXTURE_3D || targetName === C2.TEXTURE_2D_ARRAY)
    ) {
      this.#setError(C1.INVALID_ENUM);
      return;
    }
    if (!this.#syncReady()) return;
    try {
      bridge().webglTexParameterf(this.#id, targetName, toInt(pname), Number(param));
    } catch {}
  }

  texParameteri(target: number, pname: number, param: number): void {
    const targetName = toInt(target);
    if (
      !this.#webgl2 &&
      (targetName === C2.TEXTURE_3D || targetName === C2.TEXTURE_2D_ARRAY)
    ) {
      this.#setError(C1.INVALID_ENUM);
      return;
    }
    const name = toInt(pname);
    const value = toInt(param);
    this.#b().texParameteri(targetName, name, value);
  }

  // Writes a uniform payload straight into the command buffer from its bytes, so scalar
  // setters and scratch-backed vectors add no temporary typed-array view.
  #uniformBytes(op: number, loc: number, transpose: number, bytes: Uint8Array): void {
    this.#b().tryUniformFloats(copyTypedBytes, op, loc, transpose, bytes, 0, 0);
  }

  #uniformIntBytes(op: number, loc: number, bytes: Uint8Array): void {
    this.#b().tryUniformInts(copyTypedBytes, op, loc, bytes, 0, 0);
  }

  // Encodes a float uniform sub-range straight into the command buffer without a byte-view
  // allocation; Boa typed arrays take the fast copy above.
  #uniformFloatValues(
    op: number,
    loc: number,
    transpose: number,
    data: ArrayLike<number>,
    srcOffset: number | undefined,
    srcLength: number | undefined,
    components: number,
    validate: boolean,
  ): void {
    if (validate) {
      const range = uniformArrayRange(data, srcOffset, srcLength, components);
      if (!range) {
        this.#setError(C1.INVALID_VALUE);
        return;
      }
      srcOffset = range.offset;
      srcLength = range.length;
    }
    if (this.#boaFloats(op, loc, transpose, data, srcOffset, srcLength)) return;
    const list = data as ArrayLike<number> | null | undefined;
    if (!list || typeof list.length !== "number") {
      this.#b().uniformFloatsFrom(op, loc, transpose, EMPTY_FLOAT32, 0, 0);
      return;
    }
    const offset = Math.max(0, toIndex(srcOffset));
    const length =
      srcLength === undefined
        ? Math.max(0, list.length - offset)
        : Math.min(Math.max(0, toIndex(srcLength)), Math.max(0, list.length - offset));
    const direct = unwrappedView(data, 4, "Float32Array", Float32Array);
    this.#b().uniformFloatsFrom(op, loc, transpose, direct ?? list, offset, length);
  }

  // The integer counterpart of #uniformFloatValues.
  #uniformIntValues(
    op: number,
    loc: number,
    data: ArrayLike<number>,
    srcOffset: number | undefined,
    srcLength: number | undefined,
    components: number,
    validate: boolean,
  ): void {
    if (validate) {
      const range = uniformArrayRange(data, srcOffset, srcLength, components);
      if (!range) {
        this.#setError(C1.INVALID_VALUE);
        return;
      }
      srcOffset = range.offset;
      srcLength = range.length;
    }
    if (this.#boaInts(op, loc, data, srcOffset, srcLength)) return;
    const list = data as ArrayLike<number> | null | undefined;
    if (!list || typeof list.length !== "number") {
      this.#b().uniformIntsFrom(op, loc, EMPTY_INT32, 0, 0);
      return;
    }
    const offset = Math.max(0, toIndex(srcOffset));
    const length =
      srcLength === undefined
        ? Math.max(0, list.length - offset)
        : Math.min(Math.max(0, toIndex(srcLength)), Math.max(0, list.length - offset));
    const direct = unwrappedView(data, 4, "Int32Array", Int32Array);
    this.#b().uniformIntsFrom(op, loc, direct ?? list, offset, length);
  }

  uniform1f(location: unknown, x: number): void {
    const loc = this.#validateUniformLocation(location);
    if (loc === null) return;
    const values = floatScratchViews[1];
    values[0] = Number(x);
    this.#uniformBytes(WEBGL_CMD_OP.UNIFORM1FV, loc, -1, floatScratchBytes[1]);
  }

  uniform1fv(
    location: unknown,
    data: ArrayLike<number>,
    srcOffset?: number,
    srcLength?: number,
  ): void {
    const loc = this.#validateUniformLocation(location);
    if (loc === null) return;
    this.#uniformFloatValues(
      WEBGL_CMD_OP.UNIFORM1FV,
      loc,
      -1,
      data,
      srcOffset,
      srcLength,
      1,
      loc >= 0,
    );
  }

  uniform1i(location: unknown, x: number): void {
    const loc = this.#validateUniformLocation(location);
    if (loc === null) return;
    const values = intScratchViews[1];
    values[0] = toInt(x);
    this.#uniformIntBytes(WEBGL_CMD_OP.UNIFORM1IV, loc, intScratchBytes[1]);
  }

  uniform1iv(
    location: unknown,
    data: ArrayLike<number>,
    srcOffset?: number,
    srcLength?: number,
  ): void {
    const loc = this.#validateUniformLocation(location);
    if (loc === null) return;
    this.#uniformIntValues(
      WEBGL_CMD_OP.UNIFORM1IV,
      loc,
      data,
      srcOffset,
      srcLength,
      1,
      loc >= 0,
    );
  }

  uniform2f(location: unknown, x: number, y: number): void {
    const loc = this.#validateUniformLocation(location);
    if (loc === null) return;
    const vx = Number(x);
    const vy = Number(y);
    const values = floatScratchViews[2];
    values[0] = vx;
    values[1] = vy;
    this.#uniformBytes(WEBGL_CMD_OP.UNIFORM2FV, loc, -1, floatScratchBytes[2]);
  }

  uniform2fv(
    location: unknown,
    data: ArrayLike<number>,
    srcOffset?: number,
    srcLength?: number,
  ): void {
    const loc = this.#validateUniformLocation(location);
    if (loc === null) return;
    this.#uniformFloatValues(
      WEBGL_CMD_OP.UNIFORM2FV,
      loc,
      -1,
      data,
      srcOffset,
      srcLength,
      2,
      loc >= 0,
    );
  }

  uniform2i(location: unknown, x: number, y: number): void {
    const loc = this.#validateUniformLocation(location);
    if (loc === null) return;
    const vx = toInt(x);
    const vy = toInt(y);
    const values = intScratchViews[2];
    values[0] = vx;
    values[1] = vy;
    this.#uniformIntBytes(WEBGL_CMD_OP.UNIFORM2IV, loc, intScratchBytes[2]);
  }

  uniform2iv(
    location: unknown,
    data: ArrayLike<number>,
    srcOffset?: number,
    srcLength?: number,
  ): void {
    const loc = this.#validateUniformLocation(location);
    if (loc === null) return;
    this.#uniformIntValues(
      WEBGL_CMD_OP.UNIFORM2IV,
      loc,
      data,
      srcOffset,
      srcLength,
      2,
      loc >= 0,
    );
  }

  uniform3f(location: unknown, x: number, y: number, z: number): void {
    const loc = this.#validateUniformLocation(location);
    if (loc === null) return;
    const vx = Number(x);
    const vy = Number(y);
    const vz = Number(z);
    const values = floatScratchViews[3];
    values[0] = vx;
    values[1] = vy;
    values[2] = vz;
    this.#uniformBytes(WEBGL_CMD_OP.UNIFORM3FV, loc, -1, floatScratchBytes[3]);
  }

  uniform3fv(
    location: unknown,
    data: ArrayLike<number>,
    srcOffset?: number,
    srcLength?: number,
  ): void {
    const loc = this.#validateUniformLocation(location);
    if (loc === null) return;
    this.#uniformFloatValues(
      WEBGL_CMD_OP.UNIFORM3FV,
      loc,
      -1,
      data,
      srcOffset,
      srcLength,
      3,
      loc >= 0,
    );
  }

  uniform3i(location: unknown, x: number, y: number, z: number): void {
    const loc = this.#validateUniformLocation(location);
    if (loc === null) return;
    const vx = toInt(x);
    const vy = toInt(y);
    const vz = toInt(z);
    const values = intScratchViews[3];
    values[0] = vx;
    values[1] = vy;
    values[2] = vz;
    this.#uniformIntBytes(WEBGL_CMD_OP.UNIFORM3IV, loc, intScratchBytes[3]);
  }

  uniform3iv(
    location: unknown,
    data: ArrayLike<number>,
    srcOffset?: number,
    srcLength?: number,
  ): void {
    const loc = this.#validateUniformLocation(location);
    if (loc === null) return;
    this.#uniformIntValues(
      WEBGL_CMD_OP.UNIFORM3IV,
      loc,
      data,
      srcOffset,
      srcLength,
      3,
      loc >= 0,
    );
  }

  uniform4f(location: unknown, x: number, y: number, z: number, w: number): void {
    const loc = this.#validateUniformLocation(location);
    if (loc === null) return;
    const vx = Number(x);
    const vy = Number(y);
    const vz = Number(z);
    const vw = Number(w);
    const values = floatScratchViews[4];
    values[0] = vx;
    values[1] = vy;
    values[2] = vz;
    values[3] = vw;
    this.#uniformBytes(WEBGL_CMD_OP.UNIFORM4FV, loc, -1, floatScratchBytes[4]);
  }

  uniform4fv(
    location: unknown,
    data: ArrayLike<number>,
    srcOffset?: number,
    srcLength?: number,
  ): void {
    const loc = this.#validateUniformLocation(location);
    if (loc === null) return;
    this.#uniformFloatValues(
      WEBGL_CMD_OP.UNIFORM4FV,
      loc,
      -1,
      data,
      srcOffset,
      srcLength,
      4,
      loc >= 0,
    );
  }

  uniform4i(location: unknown, x: number, y: number, z: number, w: number): void {
    const loc = this.#validateUniformLocation(location);
    if (loc === null) return;
    const vx = toInt(x);
    const vy = toInt(y);
    const vz = toInt(z);
    const vw = toInt(w);
    const values = intScratchViews[4];
    values[0] = vx;
    values[1] = vy;
    values[2] = vz;
    values[3] = vw;
    this.#uniformIntBytes(WEBGL_CMD_OP.UNIFORM4IV, loc, intScratchBytes[4]);
  }

  uniform4iv(
    location: unknown,
    data: ArrayLike<number>,
    srcOffset?: number,
    srcLength?: number,
  ): void {
    const loc = this.#validateUniformLocation(location);
    if (loc === null) return;
    this.#uniformIntValues(
      WEBGL_CMD_OP.UNIFORM4IV,
      loc,
      data,
      srcOffset,
      srcLength,
      4,
      loc >= 0,
    );
  }

  uniformMatrix2fv(
    location: unknown,
    transpose: unknown,
    data: ArrayLike<number>,
    srcOffset?: number,
    srcLength?: number,
  ): void {
    if (!this.#webgl2 && Boolean(transpose)) {
      this.#setError(C1.INVALID_VALUE);
      return;
    }
    const loc = this.#validateUniformLocation(location);
    if (loc === null) return;
    this.#uniformFloatValues(
      WEBGL_CMD_OP.UNIFORM_MATRIX2FV,
      loc,
      transpose ? 1 : 0,
      data,
      srcOffset,
      srcLength,
      4,
      loc >= 0,
    );
  }

  uniformMatrix3fv(
    location: unknown,
    transpose: unknown,
    data: ArrayLike<number>,
    srcOffset?: number,
    srcLength?: number,
  ): void {
    if (!this.#webgl2 && Boolean(transpose)) {
      this.#setError(C1.INVALID_VALUE);
      return;
    }
    const loc = this.#validateUniformLocation(location);
    if (loc === null) return;
    this.#uniformFloatValues(
      WEBGL_CMD_OP.UNIFORM_MATRIX3FV,
      loc,
      transpose ? 1 : 0,
      data,
      srcOffset,
      srcLength,
      9,
      loc >= 0,
    );
  }

  uniformMatrix4fv(
    location: unknown,
    transpose: unknown,
    data: ArrayLike<number>,
    srcOffset?: number,
    srcLength?: number,
  ): void {
    if (!this.#webgl2 && Boolean(transpose)) {
      this.#setError(C1.INVALID_VALUE);
      return;
    }
    const loc = this.#validateUniformLocation(location);
    if (loc === null) return;
    this.#uniformFloatValues(
      WEBGL_CMD_OP.UNIFORM_MATRIX4FV,
      loc,
      transpose ? 1 : 0,
      data,
      srcOffset,
      srcLength,
      16,
      loc >= 0,
    );
  }

  useProgram(program: unknown): void {
    const handle = webGlNullableObjectArg(program, WebGLProgram, "useProgram");
    if (handle !== null && !this.#live.has(handle) && !this.#deleted.has(handle)) {
      this.#setError(C1.INVALID_OPERATION);
      return;
    }
    const deletedElsewhere =
      handle !== null &&
      this.#deletedPrograms.has(handle) &&
      this.#currentProgram !== handle &&
      !this.#isCurrentProgram(handle);
    if (deletedElsewhere) {
      this.#setError(C1.INVALID_OPERATION);
      return;
    }
    const id = nameOf(handle);
    if (id === this.#program) return;
    const previous = this.#currentProgram;
    this.#b().useProgram(id);
    let switched = false;
    if (id === 0) {
      this.#program = 0;
      this.#currentProgram = null;
      switched = true;
    } else if (handle !== null && this.#live.has(handle) && this.#linkedPrograms.has(handle)) {
      this.#program = id;
      this.#currentProgram = handle;
      switched = true;
    }
    if (switched && previous !== null && previous !== handle) {
      if (this.#deletedPrograms.has(previous)) {
        this.#forget(previous);
        this.#releaseAttachments(previous);
      }
    }
  }

  validateProgram(program: unknown): void {
    const ownedProgram = webGlObjectArg(program, WebGLProgram, "validateProgram");
    if (!this.#syncReady()) return;
    if (!this.#requireOwned(ownedProgram)) return;
    try {
      bridge().webglValidateProgram(this.#id, WebGLObject.nameOf(ownedProgram));
    } catch {}
  }

  vertexAttrib1f(index: number, x: number): void {
    this.vertexAttrib4f(index, x, 0, 0, 1);
  }

  vertexAttrib1fv(index: number, values: ArrayLike<number>): void {
    if (!hasAttribComponents(values, 1)) {
      this.#setError(C1.INVALID_VALUE);
      return;
    }
    this.vertexAttrib4f(index, values[0], 0, 0, 1);
  }

  vertexAttrib2f(index: number, x: number, y: number): void {
    this.vertexAttrib4f(index, x, y, 0, 1);
  }

  vertexAttrib2fv(index: number, values: ArrayLike<number>): void {
    if (!hasAttribComponents(values, 2)) {
      this.#setError(C1.INVALID_VALUE);
      return;
    }
    this.vertexAttrib4f(index, values[0], values[1], 0, 1);
  }

  vertexAttrib3f(index: number, x: number, y: number, z: number): void {
    this.vertexAttrib4f(index, x, y, z, 1);
  }

  vertexAttrib3fv(index: number, values: ArrayLike<number>): void {
    if (!hasAttribComponents(values, 3)) {
      this.#setError(C1.INVALID_VALUE);
      return;
    }
    this.vertexAttrib4f(index, values[0], values[1], values[2], 1);
  }

  vertexAttrib4f(index: number, x: number, y: number, z: number, w: number): void {
    const at = toInt(index);
    const nx = Number(x);
    const ny = Number(y);
    const nz = Number(z);
    const nw = Number(w);
    const attrib = this.#attrib(at);
    if (attrib) {
      attrib.genericKind = "f32";
      attrib.value = new Float32Array([nx, ny, nz, nw]);
    }
    this.#b().vertexAttrib4f(at, nx, ny, nz, nw);
  }

  vertexAttrib4fv(index: number, values: ArrayLike<number>): void {
    if (!hasAttribComponents(values, 4)) {
      this.#setError(C1.INVALID_VALUE);
      return;
    }
    this.vertexAttrib4f(index, values[0], values[1], values[2], values[3]);
  }

  vertexAttribPointer(
    index: number,
    size: number,
    type: number,
    normalized: unknown,
    stride: number,
    offset: number,
  ): void {
    const at = toInt(index);
    const sizeValue = toInt(size);
    const ty = toInt(type);
    const strideValue = toInt(stride);
    const offsetValue = toInt(offset);
    const compSize = attribTypeBytes(ty, this.#webgl2);
    if (compSize === 0) {
      this.#setError(C1.INVALID_ENUM);
      return;
    }
    if (sizeValue < 1 || sizeValue > 4) {
      this.#setError(C1.INVALID_VALUE);
      return;
    }
    if (strideValue < 0 || strideValue > 255) {
      this.#setError(C1.INVALID_VALUE);
      return;
    }
    if (offsetValue < 0) {
      this.#setError(C1.INVALID_VALUE);
      return;
    }
    if (offsetValue % compSize !== 0 || strideValue % compSize !== 0) {
      this.#setError(C1.INVALID_OPERATION);
      return;
    }
    const attrib = this.#attrib(at);
    if (attrib) {
      attrib.size = sizeValue;
      attrib.type = ty;
      attrib.normalized = !!normalized;
      attrib.stride = strideValue;
      attrib.offset = offsetValue;
      attrib.buffer = this.#arrayBuffer;
    }
    this.#b().vertexAttribPointer(at, sizeValue, ty, !!normalized, strideValue, offsetValue);
  }

  viewport(x: number, y: number, width: number, height: number): void {
    this.#ensureSize();
    const vx = x | 0;
    const vy = y | 0;
    const vw = width | 0;
    const vh = height | 0;
    if (vw < 0 || vh < 0) {
      this.#b().viewport(vx, vy, vw, vh);
      return;
    }
    if (
      vx === this.#viewportX &&
      vy === this.#viewportY &&
      vw === this.#viewportW &&
      vh === this.#viewportH
    ) {
      return;
    }
    this.#b().viewport(vx, vy, vw, vh);
    this.#viewportX = vx;
    this.#viewportY = vy;
    this.#viewportW = vw;
    this.#viewportH = vh;
  }

  // ---- primitives WebGL 2 promotes to core methods ----------------------

  // WebGL 1 exposes these through extensions and WebGL 2 as core methods, so both interfaces run
  // this one #private implementation instead of keeping a copy each.
  #createVertexArray(): WebGLVertexArrayObject | null {
    return this.#track(new WebGLVertexArrayObject(CTOR, this.#create(KIND_VERTEX_ARRAY, 0)));
  }

  #deleteVertexArray(array: unknown): void {
    const owned = this.#deleteTarget(array, WebGLVertexArrayObject, "deleteVertexArray");
    if (owned === null) return;
    if (owned === this.#vertexArray) this.#vertexArray = null;
    this.#vaoId = SHADOW_UNKNOWN;
    this.#boundBuffers.delete(C1.ELEMENT_ARRAY_BUFFER);
    this.#destroy(owned, KIND_VERTEX_ARRAY);
  }

  #isVertexArray(array: unknown): boolean {
    if (array === null || array === undefined) return false;
    if (!(array instanceof WebGLVertexArrayObject)) {
      throw new TypeError(
        "Failed to execute 'isVertexArray': argument is not of type 'WebGLVertexArrayObject'.",
      );
    }
    if (this.#lost) return false;
    return this.#live.has(array) && this.#everBound.has(array);
  }

  #bindVertexArray(array: unknown): void {
    const next = webGlNullableObjectArg(array, WebGLVertexArrayObject, "bindVertexArray");
    if (next !== null && !this.#live.has(next)) {
      this.#setError(C1.INVALID_OPERATION);
      return;
    }
    this.#vertexArray = next;
    const id = nameOf(next);
    if (id === this.#vaoId) return;
    this.#b().bindVertexArray(id);
    this.#vaoId = id;
    if (next !== null) this.#everBound.add(next);
    // ELEMENT_ARRAY_BUFFER is VAO state, so a VAO switch drops its cached binding.
    this.#boundBuffers.delete(C1.ELEMENT_ARRAY_BUFFER);
  }

  #drawArraysInstanced(mode: number, first: number, count: number, instanceCount: number): void {
    const modeValue = toInt(mode);
    const firstValue = toInt(first);
    const countValue = toInt(count);
    const instances = toInt(instanceCount);
    this.#ensureSize();
    this.#b().drawArraysInstanced(modeValue, firstValue, countValue, instances);
    this.#markDrawn();
  }

  #drawElementsInstanced(
    mode: number,
    count: number,
    type: number,
    offset: number,
    instanceCount: number,
  ): void {
    const modeValue = toInt(mode);
    const countValue = toInt(count);
    const typeValue = toInt(type);
    const at = Number(offset);
    const instances = toInt(instanceCount);
    if (!Number.isFinite(at) || at < 0) {
      this.#setError(C1.INVALID_VALUE);
      return;
    }
    this.#ensureSize();
    this.#b().drawElementsInstanced(modeValue, countValue, typeValue, at, instances);
    this.#markDrawn();
  }

  #vertexAttribDivisor(index: number, divisor: number): void {
    const at = toInt(index);
    const div = toInt(divisor);
    const attrib = this.#attrib(at);
    if (attrib) attrib.divisor = div;
    this.#b().vertexAttribDivisor(at, div);
  }

  #drawBuffers(buffers: ArrayLike<number>): void {
    const list = Array.from(buffers, (value) => toInt(value) >>> 0);
    if (this.#framebuffer === null) {
      if (list.length !== 1) {
        this.#setError(C1.INVALID_OPERATION);
        return;
      }
      const value = list[0];
      if (value !== C1.NONE && value !== C1.BACK) {
        const colorAttachment =
          value >= COLOR_ATTACHMENT0_WEBGL &&
          value < COLOR_ATTACHMENT0_WEBGL + MAX_DRAW_BUFFERS;
        this.#setError(colorAttachment ? C1.INVALID_OPERATION : C1.INVALID_ENUM);
        return;
      }
      this.#defaultDrawBuffer = value;
      this.#b().drawBuffers(list);
      return;
    }
    if (list.length === 0) {
      this.#b().drawBuffers([C1.NONE]);
      return;
    }
    if (list.length > MAX_DRAW_BUFFERS) {
      this.#setError(C1.INVALID_VALUE);
      return;
    }
    let previous = -1;
    let invalidOp = false;
    for (const value of list) {
      if (value === C1.NONE) continue;
      if (value >= COLOR_ATTACHMENT0_WEBGL && value < COLOR_ATTACHMENT0_WEBGL + MAX_DRAW_BUFFERS) {
        const attachment = value - COLOR_ATTACHMENT0_WEBGL;
        if (attachment <= previous) {
          invalidOp = true;
        } else {
          previous = attachment;
        }
        continue;
      }
      if (value === C1.BACK && this.#webgl2) {
        invalidOp = true;
        continue;
      }
      this.#setError(C1.INVALID_ENUM);
      return;
    }
    if (invalidOp) {
      this.#setError(C1.INVALID_OPERATION);
      return;
    }
    this.#b().drawBuffers(list);
  }

  // The canvas width or height changed; WebGL resets the drawing buffer to transparent black.
  __ksCanvasResized(): void {
    if (this.#lost) {
      this.#cmd.reset();
      this.#width = -1;
      return;
    }
    this.#flush();
    this.#width = -1;
    this.#ensureSize();
    this.#present();
  }

  // The frame boundary: flush queued commands and copy the drawing buffer to the canvas surface.
  __ksPresent(): void {
    this.#present();
  }

  // Flushes queued commands and publishes the live drawing buffer to the canvas image for
  // 2D reads. The frame stays open so a preserve-false buffer clears only on its scheduled
  // present, not in the middle of a page frame.
  __ksFlushForRead(): void {
    this.#flushSized();
    if (this.#lost) return;
    let rc = 0;
    try {
      rc = bridge().webglPresent(this.#id, true) | 0;
    } catch {
      return;
    }
    if (rc === -3) this.#loseContext();
  }

  __ksConnectedPush(): void {
    this.#markDrawn();
  }

  __ksIsLive(): boolean {
    return this.#isLive();
  }

  __ksRelease(): void {
    this.#lost = true;
    this.#invalidateStateShadows();
    this.#cmd.reset();
    if (this.#timer !== null) {
      try {
        clearTimeout(this.#timer);
      } catch {}
      this.#timer = null;
    }
    try {
      getInternalState().pendingCanvasPushes.delete(this.#pushNow);
    } catch {}
    try {
      bridge().webglRelease(this.#id);
    } catch {}
  }

  __ksEndFrame(): void {
    if (!this.#syncReady()) return;
    try {
      bridge().webglEndFrame(this.#id);
      this.#drawn = false;
    } catch {}
  }
}

/** The WebGL 1 context interface. WebGL 2-only methods are absent, as in a browser. */
export class WebGLRenderingContext extends WebGlContextBase {
  constructor() {
    if (CTOR) throw new TypeError("Illegal constructor");
    super(CTOR, null as never, {}, false);
  }
}

/** The WebGL 2 context interface: the shared methods plus the WebGL 2-only ones below. */
export class WebGL2RenderingContext extends WebGlContextBase {
  constructor() {
    if (CTOR) throw new TypeError("Illegal constructor");
    super(CTOR, null as never, {}, true);
  }

  // ---- WebGL 2 ----------------------------------------------------------

  beginQuery(target: number, query: unknown): void {
    const ownedQuery = webGlObjectArg(query, WebGLQuery, "beginQuery");
    stateOf(this).beginQuery(toInt(target), ownedQuery);
  }

  beginTransformFeedback(primitiveMode: number): void {
    stateOf(this).cmd.beginTransformFeedback(toInt(primitiveMode));
  }

  bindBufferBase(target: number, index: number, buffer: unknown): void {
    const value = webGlNullableObjectArg(buffer, WebGLBuffer, "bindBufferBase");
    if (value !== null && !stateOf(this).live.has(value)) {
      stateOf(this).recordError(C1.INVALID_OPERATION);
      return;
    }
    const t = toInt(target);
    const idx = toInt(index);
    if (
      (t === C2.UNIFORM_BUFFER || t === C2.TRANSFORM_FEEDBACK_BUFFER) &&
      !stateOf(this).allowBufferBinding(value, "other")
    ) {
      return;
    }
    stateOf(this).uniformBuffers.set(t, value);
    if (t === C2.UNIFORM_BUFFER || t === C2.TRANSFORM_FEEDBACK_BUFFER) {
      stateOf(this).recordBufferBinding(t, nameOf(value));
    }
    if (
      value !== null &&
      stateOf(this).live.has(value) &&
      (t === C2.UNIFORM_BUFFER || t === C2.TRANSFORM_FEEDBACK_BUFFER)
    ) {
      stateOf(this).everBound.add(value);
    }
    stateOf(this).cmd.bindBufferBase(t, idx, nameOf(value));
  }

  bindBufferRange(
    target: number,
    index: number,
    buffer: unknown,
    offset: number,
    size: number,
  ): void {
    const value = webGlNullableObjectArg(buffer, WebGLBuffer, "bindBufferRange");
    if (value !== null && !stateOf(this).live.has(value)) {
      stateOf(this).recordError(C1.INVALID_OPERATION);
      return;
    }
    const t = toInt(target);
    const idx = toInt(index);
    const off = toInt(offset);
    const sz = toInt(size);
    if (
      (t === C2.UNIFORM_BUFFER || t === C2.TRANSFORM_FEEDBACK_BUFFER) &&
      !stateOf(this).allowBufferBinding(value, "other")
    ) {
      return;
    }
    stateOf(this).uniformBuffers.set(t, value);
    if (t === C2.UNIFORM_BUFFER || t === C2.TRANSFORM_FEEDBACK_BUFFER) {
      stateOf(this).recordBufferBinding(t, nameOf(value));
    }
    if (
      value !== null &&
      stateOf(this).live.has(value) &&
      (t === C2.UNIFORM_BUFFER || t === C2.TRANSFORM_FEEDBACK_BUFFER)
    ) {
      stateOf(this).everBound.add(value);
    }
    stateOf(this).cmd.bindBufferRange(t, idx, nameOf(value), off, sz);
  }

  bindSampler(unit: number, sampler: unknown): void {
    const value = webGlNullableObjectArg(sampler, WebGLSampler, "bindSampler");
    if (value !== null && !stateOf(this).live.has(value)) {
      stateOf(this).recordError(C1.INVALID_OPERATION);
      return;
    }
    const u = toInt(unit);
    stateOf(this).samplers.set(u, value);
    stateOf(this).cmd.bindSampler(u, nameOf(value));
  }

  bindTransformFeedback(target: number, transformFeedback: unknown): void {
    const value = webGlNullableObjectArg(
      transformFeedback,
      WebGLTransformFeedback,
      "bindTransformFeedback",
    );
    if (value !== null && !stateOf(this).live.has(value)) {
      stateOf(this).recordError(C1.INVALID_OPERATION);
      return;
    }
    const t = toInt(target);
    stateOf(this).cmd.bindTransformFeedback(t, nameOf(value));
    if (t === C2.TRANSFORM_FEEDBACK) {
      stateOf(this).transformFeedback = value;
      if (value !== null) stateOf(this).everBound.add(value);
    }
  }

  bindVertexArray(array: unknown): void {
    stateOf(this).bindVertexArray(array);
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
    const sx0 = Number(srcX0);
    const sy0 = Number(srcY0);
    const sx1 = Number(srcX1);
    const sy1 = Number(srcY1);
    const dx0 = Number(dstX0);
    const dy0 = Number(dstY0);
    const dx1 = Number(dstX1);
    const dy1 = Number(dstY1);
    if (
      Math.abs(sx1 - sx0) > 0x7fffffff ||
      Math.abs(sy1 - sy0) > 0x7fffffff ||
      Math.abs(dx1 - dx0) > 0x7fffffff ||
      Math.abs(dy1 - dy0) > 0x7fffffff
    ) {
      stateOf(this).recordError(C1.INVALID_VALUE);
      return;
    }
    const maskValue = toInt(mask);
    const filterValue = toInt(filter);
    stateOf(this).ensureSize();
    const cmd = stateOf(this).cmd;
    cmd.blitFramebuffer(sx0, sy0, sx1, sy1, dx0, dy0, dx1, dy1, maskValue, filterValue);
    stateOf(this).markDrawn();
  }

  clearBufferfi(buffer: number, drawbuffer: number, depth: number, stencil: number): void {
    if (!stateOf(this).syncReady()) return;
    try {
      bridge().webglClearBufferfi(
        stateOf(this).id,
        toInt(buffer),
        toInt(drawbuffer),
        Number(depth),
        toInt(stencil),
      );
    } catch {}
    stateOf(this).markDrawn();
  }

  clearBufferfv(
    buffer: number,
    drawbuffer: number,
    values: ArrayLike<number>,
    srcOffset?: number,
  ): void {
    const buf = toInt(buffer);
    const db = toInt(drawbuffer);
    const view = floatView(values, srcOffset);
    stateOf(this).ensureSize();
    stateOf(this).cmd.clearBufferfv(buf, db, view);
    stateOf(this).markDrawn();
  }

  clearBufferiv(
    buffer: number,
    drawbuffer: number,
    values: ArrayLike<number>,
    srcOffset?: number,
  ): void {
    if (!stateOf(this).syncReady()) return;
    try {
      bridge().webglClearBufferiv(
        stateOf(this).id,
        toInt(buffer),
        toInt(drawbuffer),
        intView(values, srcOffset),
      );
    } catch {}
    stateOf(this).markDrawn();
  }

  clearBufferuiv(
    buffer: number,
    drawbuffer: number,
    values: ArrayLike<number>,
    srcOffset?: number,
  ): void {
    if (!stateOf(this).syncReady()) return;
    try {
      bridge().webglClearBufferuiv(
        stateOf(this).id,
        toInt(buffer),
        toInt(drawbuffer),
        uintView(values, srcOffset),
      );
    } catch {}
    stateOf(this).markDrawn();
  }

  clientWaitSync(sync: unknown, flags: number, timeout: number): number {
    const owned = webGlObjectArg(sync, WebGLSync, "clientWaitSync");
    return stateOf(this).clientWaitSync(owned, toInt(flags), Number(timeout));
  }

  compressedTexImage3D(...args: unknown[]): void {
    if (args.length < 8) {
      throw new TypeError("Failed to execute 'compressedTexImage3D': 8 arguments required");
    }
    const payload = resolveCompressedPayload(true, args, 7, "compressedTexImage3D");
    if (stateOf(this).lost) return;
    const target = toInt(args[0]);
    const level = toInt(args[1]);
    const internalFormat = toInt(args[2]);
    const width = toInt(args[3]);
    const height = toInt(args[4]);
    const depth = toInt(args[5]);
    const border = toInt(args[6]);
    const ext = compressedFormatExtension(internalFormat);
    if (!ext || !stateOf(this).hasExt(ext)) {
      stateOf(this).recordError(C1.INVALID_ENUM);
      return;
    }
    if (payload.kind === "error") {
      stateOf(this).recordError(payload.code);
      return;
    }
    stateOf(this).ensureSize();
    stateOf(this).noteTextureAllocation(target, width, height, depth);
    const cmd = stateOf(this).cmd;
    if (payload.kind === "pbo") {
      cmd.compressedTexImage3DPbo(
        target,
        level,
        internalFormat,
        width,
        height,
        depth,
        border,
        payload.imageSize,
        payload.offset,
      );
      return;
    }
    cmd.compressedTexImage3D(
      target,
      level,
      internalFormat,
      width,
      height,
      depth,
      border,
      payload.bytes,
    );
  }

  compressedTexSubImage3D(...args: unknown[]): void {
    if (args.length < 10) {
      throw new TypeError("Failed to execute 'compressedTexSubImage3D': 10 arguments required");
    }
    const payload = resolveCompressedPayload(true, args, 9, "compressedTexSubImage3D");
    if (stateOf(this).lost) return;
    const target = toInt(args[0]);
    const level = toInt(args[1]);
    const x = toInt(args[2]);
    const y = toInt(args[3]);
    const z = toInt(args[4]);
    const width = toInt(args[5]);
    const height = toInt(args[6]);
    const depth = toInt(args[7]);
    const format = toInt(args[8]);
    const ext = compressedFormatExtension(format);
    if (!ext || !stateOf(this).hasExt(ext)) {
      stateOf(this).recordError(C1.INVALID_ENUM);
      return;
    }
    if (payload.kind === "error") {
      stateOf(this).recordError(payload.code);
      return;
    }
    stateOf(this).ensureSize();
    const cmd = stateOf(this).cmd;
    if (payload.kind === "pbo") {
      cmd.compressedTexSubImage3DPbo(
        target,
        level,
        x,
        y,
        z,
        width,
        height,
        depth,
        format,
        payload.imageSize,
        payload.offset,
      );
      return;
    }
    cmd.compressedTexSubImage3D(
      target,
      level,
      x,
      y,
      z,
      width,
      height,
      depth,
      format,
      payload.bytes,
    );
  }

  copyBufferSubData(
    readTarget: number,
    writeTarget: number,
    readOffset: number,
    writeOffset: number,
    size: number,
  ): void {
    const rt = toInt(readTarget);
    const wt = toInt(writeTarget);
    const ro = toInt(readOffset);
    const wo = toInt(writeOffset);
    const sz = toInt(size);
    stateOf(this).cmd.copyBufferSubData(rt, wt, ro, wo, sz);
  }

  // The command buffer has no 3D copy op, so this reads pixels through the handle like the other
  // copy commands do.
  // eslint-disable-next-line max-params -- WebGL keeps its WebIDL positional signature.
  copyTexSubImage3D(
    target: number,
    level: number,
    xoffset: number,
    yoffset: number,
    zoffset: number,
    x: number,
    y: number,
    width: number,
    height: number,
  ): void {
    if (!stateOf(this).syncReady()) return;
    try {
      bridge().webglCopyTexSubImage3D(
        stateOf(this).id,
        toInt(target),
        toInt(level),
        toInt(xoffset),
        toInt(yoffset),
        toInt(zoffset),
        toInt(x),
        toInt(y),
        toInt(width),
        toInt(height),
      );
    } catch {}
    stateOf(this).markDrawn();
  }

  createQuery(): WebGLQuery | null {
    return stateOf(this).register(new WebGLQuery(CTOR));
  }

  createTransformFeedback(): WebGLTransformFeedback | null {
    const name = stateOf(this).create(KIND_TRANSFORM_FEEDBACK, 0);
    return stateOf(this).track(new WebGLTransformFeedback(CTOR, name));
  }

  createSampler(): WebGLSampler | null {
    const name = stateOf(this).create(KIND_SAMPLER, 0);
    const sampler = new WebGLSampler(CTOR, name);
    stateOf(this).samplerState.set(sampler, defaultSamplerState());
    return stateOf(this).register(sampler);
  }

  createVertexArray(): WebGLVertexArrayObject | null {
    return stateOf(this).createVertexArray();
  }

  deleteQuery(query: unknown): void {
    const owned = stateOf(this).deleteTarget(query, WebGLQuery, "deleteQuery");
    if (owned !== null) stateOf(this).deleteQuery(owned);
  }

  deleteSampler(sampler: unknown): void {
    const owned = stateOf(this).deleteTarget(sampler, WebGLSampler, "deleteSampler");
    if (owned === null) return;
    for (const [unit, bound] of stateOf(this).samplers) {
      if (bound === owned) stateOf(this).samplers.set(unit, null);
    }
    stateOf(this).samplerState.delete(owned);
    stateOf(this).destroy(owned, KIND_SAMPLER);
  }

  deleteSync(sync: unknown): void {
    const owned = stateOf(this).deleteTarget(sync, WebGLSync, "deleteSync");
    if (owned !== null) stateOf(this).deleteSync(owned);
  }

  deleteTransformFeedback(transformFeedback: unknown): void {
    const owned = stateOf(this).deleteTarget(
      transformFeedback,
      WebGLTransformFeedback,
      "deleteTransformFeedback",
    );
    if (owned === null) return;
    if (!stateOf(this).destroyChecked(owned, KIND_TRANSFORM_FEEDBACK)) return;
    if (owned === stateOf(this).transformFeedback) {
      stateOf(this).transformFeedback = null;
    }
  }

  deleteVertexArray(array: unknown): void {
    stateOf(this).deleteVertexArray(array);
  }

  drawArraysInstanced(mode: number, first: number, count: number, instanceCount: number): void {
    stateOf(this).drawArraysInstanced(mode, first, count, instanceCount);
  }

  drawBuffers(buffers: ArrayLike<number>): void {
    stateOf(this).drawBuffers(buffers);
  }

  drawElementsInstanced(
    mode: number,
    count: number,
    type: number,
    offset: number,
    instanceCount: number,
  ): void {
    stateOf(this).drawElementsInstanced(mode, count, type, offset, instanceCount);
  }

  drawRangeElements(
    mode: number,
    start: number,
    end: number,
    count: number,
    type: number,
    offset: number,
  ): void {
    if (!stateOf(this).syncReady()) return;
    try {
      bridge().webglDrawRangeElements(
        stateOf(this).id,
        toInt(mode),
        toInt(start),
        toInt(end),
        toInt(count),
        toInt(type),
        Math.max(0, toInt(offset)),
      );
    } catch {}
    stateOf(this).markDrawn();
  }

  endQuery(target: number): void {
    stateOf(this).endQuery(toInt(target));
  }

  endTransformFeedback(): void {
    stateOf(this).cmd.endTransformFeedback();
  }

  fenceSync(condition: number, flags: number): WebGLSync | null {
    return stateOf(this).fenceSync(toInt(condition), toInt(flags));
  }

  framebufferTextureLayer(
    target: number,
    attachment: number,
    texture: unknown,
    level: number,
    layer: number,
  ): void {
    const t = toInt(target);
    const att = toInt(attachment);
    const lvl = toInt(level);
    const lay = toInt(layer);
    const value = webGlNullableObjectArg(texture, WebGLTexture, "framebufferTextureLayer");
    if (value !== null && !stateOf(this).live.has(value)) {
      stateOf(this).recordError(C1.INVALID_OPERATION);
      return;
    }
    stateOf(this).recordAttachment(t, att, "texture", value);
    stateOf(this).cmd.framebufferTextureLayer(t, att, nameOf(value), lvl, lay);
  }

  getActiveUniformBlockName(program: unknown, index: number): string | null {
    const owned = webGlObjectArg(program, WebGLProgram, "getActiveUniformBlockName");
    if (!stateOf(this).syncReady()) return null;
    if (!stateOf(this).live.has(owned)) {
      stateOf(this).recordError(C1.INVALID_OPERATION);
      return null;
    }
    try {
      const name = bridge().webglGetActiveUniformBlockName(
        stateOf(this).id,
        WebGLObject.nameOf(owned),
        toInt(index),
      );
      return name === "" ? null : name;
    } catch {
      return null;
    }
  }

  getActiveUniformBlockParameter(program: unknown, index: number, pname: number): unknown {
    const ownedProgram = stateOf(this).linkedProgram(program, "getActiveUniformBlockParameter");
    if (ownedProgram === null) return null;
    try {
      return bridge().webglGetActiveUniformBlockParameter(
        stateOf(this).id,
        WebGLObject.nameOf(ownedProgram),
        toInt(index) >>> 0,
        toInt(pname) >>> 0,
      );
    } catch {
      return null;
    }
  }

  getActiveUniforms(
    program: unknown,
    uniformIndices: ArrayLike<number>,
    pname: number,
  ): Array<number | boolean> | null {
    const ownedProgram = stateOf(this).linkedProgram(program, "getActiveUniforms");
    if (ownedProgram === null) return null;
    if (
      uniformIndices === null ||
      typeof uniformIndices !== "object" ||
      typeof uniformIndices.length !== "number"
    ) {
      throw new TypeError(
        "Failed to execute 'getActiveUniforms': parameter 2 is not of type 'sequence<GLuint>'.",
      );
    }
    const indices = new Uint32Array(Math.max(0, Math.floor(uniformIndices.length)));
    for (let i = 0; i < indices.length; i++) {
      indices[i] = toInt(uniformIndices[i]) >>> 0;
    }
    try {
      return bridge().webglGetActiveUniforms(
        stateOf(this).id,
        WebGLObject.nameOf(ownedProgram),
        indices,
        toInt(pname) >>> 0,
      );
    } catch {
      return null;
    }
  }

  getBufferSubData(
    target: number,
    srcByteOffset: number,
    dstBuffer: unknown,
    dstOffset?: number,
    length?: number,
  ): void {
    if (!stateOf(this).syncReady()) return;
    const targetName = toInt(target);
    const targetKey = targetName >>> 0;
    if (!isBufferTarget(targetKey)) {
      stateOf(this).recordError(C1.INVALID_ENUM);
      return;
    }
    const srcOffset = toIndex(srcByteOffset);
    if (srcOffset < 0) {
      stateOf(this).recordError(C1.INVALID_VALUE);
      return;
    }
    const view = ArrayBuffer.isView(dstBuffer) ? dstBuffer : null;
    let proxy: object | null = null;
    if (view === null) {
      if (typeof dstBuffer !== "object" || dstBuffer === null || unwrapBuffer(dstBuffer) === null) {
        throw new TypeError(
          "Failed to execute 'getBufferSubData': parameter 3 is not of type 'ArrayBufferView'.",
        );
      }
      proxy = dstBuffer;
    }
    let per: number;
    let byteLength: number;
    if (view !== null) {
      per = elementBytesOf(view);
      byteLength = view.byteLength;
    } else if (proxy !== null) {
      per = Math.max(1, Number(Reflect.get(proxy, "BYTES_PER_ELEMENT")) || 1);
      byteLength = Number(Reflect.get(proxy, "byteLength"));
    } else {
      throw new TypeError(
        "Failed to execute 'getBufferSubData': parameter 3 is not of type 'ArrayBufferView'.",
      );
    }
    if (!Number.isFinite(byteLength) || byteLength < 0) {
      stateOf(this).recordError(C1.INVALID_VALUE);
      return;
    }
    const totalElements = Math.floor(byteLength / per);
    const offsetElements = dstOffset === undefined ? 0 : toIndex(dstOffset);
    if (offsetElements < 0 || offsetElements > totalElements) {
      stateOf(this).recordError(C1.INVALID_VALUE);
      return;
    }
    const requested =
      length === undefined || toIndex(length) === 0
        ? totalElements - offsetElements
        : toIndex(length);
    if (requested < 0 || offsetElements + requested > totalElements) {
      stateOf(this).recordError(C1.INVALID_VALUE);
      return;
    }
    let bound = stateOf(this).boundBufferFor(targetKey);
    if (bound === null) {
      const binding = bufferBindingPname(targetKey);
      if (binding !== 0) {
        try {
          const id = optionalBridgeInt(
            bridge().webglGetParameter(stateOf(this).id, binding),
          );
          if (id !== null && id > 0) {
            const object = stateOf(this).objectForId(id);
            if (object instanceof WebGLBuffer && stateOf(this).live.has(object)) bound = object;
          }
        } catch {}
      }
    }
    if (bound === null) {
      stateOf(this).recordError(C1.INVALID_OPERATION);
      return;
    }
    const wanted = requested * per;
    let bufferSize = stateOf(this).bufferSizes.get(bound);
    if (bufferSize === undefined) {
      try {
        const raw = optionalBridgeInt(
          bridge().webglGetBufferParameter(stateOf(this).id, targetName, C1.BUFFER_SIZE),
        );
        if (raw !== null) bufferSize = raw;
      } catch {}
    }
    if (bufferSize !== undefined && (srcOffset > bufferSize || srcOffset + wanted > bufferSize)) {
      stateOf(this).recordError(C1.INVALID_VALUE);
      return;
    }
    if (wanted === 0) return;
    const start = offsetElements * per;
    let bytes: Uint8Array;
    try {
      bytes = bridge().webglGetBufferSubData(stateOf(this).id, targetName, srcOffset, wanted);
    } catch {
      return;
    }
    if (view !== null) {
      const destination = new Uint8Array(view.buffer, view.byteOffset + start, wanted);
      destination.set(bytes.subarray(0, Math.min(bytes.length, destination.length)));
      return;
    }
    if (proxy !== null) {
      try {
        bridge().webglWriteBuffer?.(
          proxy,
          start,
          bytes.subarray(0, Math.min(bytes.length, wanted)),
        );
      } catch {}
    }
  }

  getFragDataLocation(program: unknown, name: string): number {
    const ownedProgram = stateOf(this).linkedProgram(program, "getFragDataLocation");
    if (ownedProgram === null) return -1;
    try {
      return bridge().webglGetFragDataLocation(
        stateOf(this).id,
        WebGLObject.nameOf(ownedProgram),
        String(name),
      ) | 0;
    } catch {
      return -1;
    }
  }

  getIndexedParameter(target: number, index: number): unknown {
    if (!stateOf(this).syncReady()) return null;
    const t = toInt(target);
    let raw: unknown = null;
    try {
      raw = bridge().webglGetIndexedParameter?.(stateOf(this).id, t, toInt(index)) ?? null;
    } catch {
      return null;
    }
    if (
      t === C2.TRANSFORM_FEEDBACK_BUFFER_BINDING ||
      t === C2.UNIFORM_BUFFER_BINDING
    ) {
      const id = typeof raw === "number" ? raw | 0 : 0;
      if (id === 0) return null;
      const object = stateOf(this).objectForId(id);
      return object instanceof WebGLBuffer ? object : null;
    }
    return typeof raw === "number" ? raw : null;
  }

  getInternalformatParameter(
    target: number,
    internalFormat: number,
    pname: number,
  ): Int32Array | null {
    if (!stateOf(this).syncReady()) return null;
    if (toInt(target) !== C1.RENDERBUFFER || toInt(pname) !== C2.SAMPLES) {
      stateOf(this).recordError(C1.INVALID_ENUM);
      return null;
    }
    const counts = renderbufferSampleCounts(
      toInt(internalFormat) >>> 0,
      stateOf(this).hasExt("ext_color_buffer_float"),
      stateOf(this).hasExt("ext_color_buffer_half_float"),
    );
    if (counts === null) {
      stateOf(this).recordError(C1.INVALID_ENUM);
      return null;
    }
    return counts;
  }

  getQuery(target: number, pname: number): WebGLQuery | null {
    return stateOf(this).getQuery(toInt(target), toInt(pname));
  }

  getQueryParameter(query: unknown, pname: number): unknown {
    const owned = webGlObjectArg(query, WebGLQuery, "getQueryParameter");
    return stateOf(this).queryParameter(owned, toInt(pname));
  }

  getSamplerParameter(sampler: unknown, pname: number): number | null {
    const owned = webGlObjectArg(sampler, WebGLSampler, "getSamplerParameter");
    if (!stateOf(this).live.has(owned)) {
      stateOf(this).recordError(C1.INVALID_OPERATION);
      return null;
    }
    const name = toInt(pname);
    const hasAniso = stateOf(this).hasExt("ext_texture_filter_anisotropic");
    if (!samplerPnameAllowed(name, hasAniso)) {
      stateOf(this).recordError(C1.INVALID_ENUM);
      return null;
    }
    let state = stateOf(this).samplerState.get(owned);
    if (!state) {
      state = defaultSamplerState();
      stateOf(this).samplerState.set(owned, state);
    }
    return state.get(name) ?? null;
  }

  getSyncParameter(sync: unknown, pname: number): unknown {
    const owned = webGlObjectArg(sync, WebGLSync, "getSyncParameter");
    return stateOf(this).getSyncParameter(owned, toInt(pname));
  }

  getTransformFeedbackVarying(program: unknown, index: number): WebGLActiveInfo | null {
    const ownedProgram = webGlObjectArg(
      program,
      WebGLProgram,
      "getTransformFeedbackVarying",
    );
    if (!stateOf(this).syncReady()) return null;
    if (!stateOf(this).requireOwned(ownedProgram)) return null;
    try {
      const info = bridge().webglGetTransformFeedbackVarying?.(
        stateOf(this).id,
        WebGLObject.nameOf(ownedProgram),
        toInt(index),
      );
      return info ? new WebGLActiveInfo(CTOR, info.name, info.size, info.type) : null;
    } catch {
      return null;
    }
  }

  getUniformBlockIndex(program: unknown, name: string): number {
    const owned = webGlObjectArg(program, WebGLProgram, "getUniformBlockIndex");
    if (!stateOf(this).syncReady()) return C2.INVALID_INDEX;
    if (!stateOf(this).live.has(owned)) {
      stateOf(this).recordError(C1.INVALID_OPERATION);
      return C2.INVALID_INDEX;
    }
    try {
      return (
        bridge().webglGetUniformBlockIndex(
          stateOf(this).id,
          WebGLObject.nameOf(owned),
          String(name),
        ) >>> 0
      );
    } catch {
      return C2.INVALID_INDEX;
    }
  }

  getUniformIndices(program: unknown, names: ArrayLike<string>): Uint32Array | null {
    const ownedProgram = stateOf(this).linkedProgram(program, "getUniformIndices");
    if (ownedProgram === null) return null;
    if (names === null || typeof names !== "object" || typeof names.length !== "number") {
      throw new TypeError(
        "Failed to execute 'getUniformIndices': parameter 2 is not of type 'sequence<DOMString>'.",
      );
    }
    const count = Math.max(0, Math.floor(names.length));
    if (count === 0) return new Uint32Array(0);
    const joined: string[] = new Array(count);
    for (let i = 0; i < count; i++) joined[i] = String(names[i]);
    try {
      return bridge().webglGetUniformIndices(
        stateOf(this).id,
        WebGLObject.nameOf(ownedProgram),
        joined.join("\0"),
      );
    } catch {
      return null;
    }
  }

  invalidateFramebuffer(target: number, attachments: ArrayLike<number>): void {
    const targetValue = toInt(target);
    const list = Array.from(attachments, (value) => toInt(value) >>> 0);
    stateOf(this).ensureSize();
    stateOf(this).cmd.invalidateFramebuffer(targetValue, list);
  }

  invalidateSubFramebuffer(
    target: number,
    attachments: ArrayLike<number>,
    x: number,
    y: number,
    width: number,
    height: number,
  ): void {
    void x;
    void y;
    if (toInt(width) < 0 || toInt(height) < 0) {
      stateOf(this).recordError(C1.INVALID_VALUE);
      return;
    }
    this.invalidateFramebuffer(target, attachments);
  }

  isQuery(query: unknown): boolean {
    if (query === null || query === undefined) return false;
    if (!(query instanceof WebGLQuery)) {
      throw new TypeError("Failed to execute 'isQuery': argument is not of type 'WebGLQuery'.");
    }
    if (this.isContextLost()) return false;
    return stateOf(this).isQueryLive(query);
  }

  isSampler(sampler: unknown): boolean {
    if (sampler === null || sampler === undefined) return false;
    if (!(sampler instanceof WebGLSampler)) {
      throw new TypeError("Failed to execute 'isSampler': argument is not of type 'WebGLSampler'.");
    }
    if (this.isContextLost()) return false;
    return stateOf(this).live.has(sampler);
  }

  isSync(sync: unknown): boolean {
    if (sync === null || sync === undefined) return false;
    if (!(sync instanceof WebGLSync)) {
      throw new TypeError("Failed to execute 'isSync': argument is not of type 'WebGLSync'.");
    }
    return stateOf(this).isSync(sync);
  }

  isTransformFeedback(transformFeedback: unknown): boolean {
    if (transformFeedback === null || transformFeedback === undefined) return false;
    if (!(transformFeedback instanceof WebGLTransformFeedback)) {
      throw new TypeError(
        "Failed to execute 'isTransformFeedback': argument is not of type 'WebGLTransformFeedback'.",
      );
    }
    if (this.isContextLost()) return false;
    return (
      stateOf(this).live.has(transformFeedback) && stateOf(this).everBound.has(transformFeedback)
    );
  }

  isVertexArray(array: unknown): boolean {
    return stateOf(this).isVertexArray(array);
  }

  pauseTransformFeedback(): void {
    stateOf(this).cmd.pauseTransformFeedback();
  }

  readBuffer(src: number): void {
    stateOf(this).cmd.readBuffer(toInt(src));
  }

  renderbufferStorageMultisample(
    target: number,
    samples: number,
    internalFormat: number,
    width: number,
    height: number,
  ): void {
    stateOf(this).cmd.renderbufferStorageMultisample(
      toInt(target),
      toInt(samples),
      toInt(internalFormat),
      toInt(width),
      toInt(height),
    );
  }

  resumeTransformFeedback(): void {
    stateOf(this).cmd.resumeTransformFeedback();
  }

  samplerParameterf(sampler: unknown, pname: number, param: number): void {
    const owned = webGlObjectArg(sampler, WebGLSampler, "samplerParameterf");
    if (!stateOf(this).live.has(owned)) {
      stateOf(this).recordError(C1.INVALID_OPERATION);
      return;
    }
    const name = toInt(pname);
    const hasAniso = stateOf(this).hasExt("ext_texture_filter_anisotropic");
    const checked = validateSamplerParam(name, param, false, hasAniso);
    if ("code" in checked) {
      stateOf(this).recordError(checked.code);
      return;
    }
    if (!stateOf(this).syncReady()) return;
    let state = stateOf(this).samplerState.get(owned);
    if (!state) {
      state = defaultSamplerState();
      stateOf(this).samplerState.set(owned, state);
    }
    state.set(name, checked.value);
    try {
      bridge().webglSamplerParameterf(
        stateOf(this).id,
        WebGLObject.nameOf(owned),
        name,
        checked.value,
      );
    } catch {}
  }

  samplerParameteri(sampler: unknown, pname: number, param: number): void {
    const owned = webGlObjectArg(sampler, WebGLSampler, "samplerParameteri");
    if (!stateOf(this).live.has(owned)) {
      stateOf(this).recordError(C1.INVALID_OPERATION);
      return;
    }
    const name = toInt(pname);
    const hasAniso = stateOf(this).hasExt("ext_texture_filter_anisotropic");
    const checked = validateSamplerParam(name, param, true, hasAniso);
    if ("code" in checked) {
      stateOf(this).recordError(checked.code);
      return;
    }
    let state = stateOf(this).samplerState.get(owned);
    if (!state) {
      state = defaultSamplerState();
      stateOf(this).samplerState.set(owned, state);
    }
    state.set(name, checked.value);
    stateOf(this).cmd.samplerParameteri(WebGLObject.nameOf(owned), name, toInt(checked.value));
  }

  texImage3D(...args: unknown[]): void {
    const cmd = stateOf(this).cmd;
    if (args.length >= 10 && toInt(args[6]) !== 0) {
      stateOf(this).recordError(C1.INVALID_VALUE);
      return;
    }
    if (args.length >= 9) {
      stateOf(this).noteTextureAllocation(
        toInt(args[0]),
        toInt(args[3]),
        toInt(args[4]),
        toInt(args[5]),
      );
    }
    if (args.length === 10 && isTexImageSource(args[9])) {
      stateOf(this).upload(
        toInt(args[0]),
        toInt(args[1]),
        toInt(args[2]),
        toInt(args[7]),
        toInt(args[8]),
        false,
        0,
        0,
        args[9],
        toInt(args[3]),
        toInt(args[4]),
        toInt(args[5]),
        0,
        true,
      );
      return;
    }
    if (args.length === 9 && isTexImageSource(args[8])) {
      stateOf(this).upload(
        toInt(args[0]),
        toInt(args[1]),
        toInt(args[2]),
        toInt(args[6]),
        toInt(args[7]),
        false,
        0,
        0,
        args[8],
        toInt(args[3]),
        toInt(args[4]),
        toInt(args[5]),
        0,
        true,
      );
      return;
    }
    if (args.length >= 10) {
      const data = args[9];
      const srcOffset = args.length >= 11 ? toIndex(args[10]) : undefined;
      const pboBound = !!stateOf(this).uniformBuffers.get(C2.PIXEL_UNPACK_BUFFER);
      if (data === null || data === undefined) {
        if (pboBound) {
          stateOf(this).recordError(C1.INVALID_OPERATION);
          return;
        }
        cmd.texImage3D(
          toInt(args[0]),
          toInt(args[1]),
          toInt(args[2]),
          toInt(args[3]),
          toInt(args[4]),
          toInt(args[5]),
          toInt(args[7]),
          toInt(args[8]),
          null,
        );
        return;
      }
      const bytes = bytesOf(data, srcOffset);
      if (bytes !== null || isTexImageSource(data)) {
        if (pboBound) {
          stateOf(this).recordError(C1.INVALID_OPERATION);
          return;
        }
        if (ArrayBuffer.isView(data) && !viewMatchesGlType(data, toInt(args[8]), true)) {
          stateOf(this).recordError(C1.INVALID_OPERATION);
          return;
        }
        cmd.texImage3D(
          toInt(args[0]),
          toInt(args[1]),
          toInt(args[2]),
          toInt(args[3]),
          toInt(args[4]),
          toInt(args[5]),
          toInt(args[7]),
          toInt(args[8]),
          bytes,
        );
        return;
      }
      stateOf(this).texPbo(
        true,
        false,
        toInt(args[0]),
        toInt(args[1]),
        toInt(args[2]),
        0,
        0,
        0,
        toInt(args[3]),
        toInt(args[4]),
        toInt(args[5]),
        toInt(args[7]),
        toInt(args[8]),
        toIndex(data),
      );
      return;
    }
    // (target, level, internalformat, width, height, depth, format, type, source)
    const image = imageDataOf(args[8]);
    if (!image) return;
    const data = image.data as ArrayBufferView;
    cmd.texImage3D(
      toInt(args[0]),
      toInt(args[1]),
      toInt(args[2]),
      toInt(args[3]) || image.width,
      toInt(args[4]) || image.height,
      toInt(args[5]) || 1,
      toInt(args[6]),
      toInt(args[7]),
      new Uint8Array(data.buffer, data.byteOffset, data.byteLength),
    );
  }

  texStorage2D(
    target: number,
    levels: number,
    internalFormat: number,
    width: number,
    height: number,
  ): void {
    const t = toInt(target);
    const l = toInt(levels);
    const fmt = toInt(internalFormat);
    const w = toInt(width);
    const h = toInt(height);
    stateOf(this).noteTextureAllocation(t, w, h, 1, l);
    stateOf(this).cmd.texStorage2D(t, l, fmt, w, h);
  }

  texStorage3D(
    target: number,
    levels: number,
    internalFormat: number,
    width: number,
    height: number,
    depth: number,
  ): void {
    const t = toInt(target);
    const l = toInt(levels);
    const fmt = toInt(internalFormat);
    const w = toInt(width);
    const h = toInt(height);
    const d = toInt(depth);
    stateOf(this).noteTextureAllocation(t, w, h, d, l);
    stateOf(this).cmd.texStorage3D(t, l, fmt, w, h, d);
  }

  texSubImage3D(...args: unknown[]): void {
    const cmd = stateOf(this).cmd;
    const source = args[10];
    if (isTexImageSource(source)) {
      stateOf(this).upload(
        toInt(args[0]),
        toInt(args[1]),
        toInt(args[8]),
        toInt(args[8]),
        toInt(args[9]),
        true,
        toInt(args[2]),
        toInt(args[3]),
        source,
        toInt(args[5]),
        toInt(args[6]),
        toInt(args[7]),
        toInt(args[4]),
        true,
      );
      return;
    }
    const pboBound = !!stateOf(this).uniformBuffers.get(C2.PIXEL_UNPACK_BUFFER);
    if (source === null || source === undefined) {
      stateOf(this).recordError(pboBound ? C1.INVALID_OPERATION : C1.INVALID_VALUE);
      return;
    }
    const bytes = bytesOf(source, args.length >= 12 ? toIndex(args[11]) : undefined);
    if (bytes) {
      if (pboBound) {
        stateOf(this).recordError(C1.INVALID_OPERATION);
        return;
      }
      if (ArrayBuffer.isView(source) && !viewMatchesGlType(source, toInt(args[9]), true)) {
        stateOf(this).recordError(C1.INVALID_OPERATION);
        return;
      }
      cmd.texSubImage3D(
        toInt(args[0]),
        toInt(args[1]),
        toInt(args[2]),
        toInt(args[3]),
        toInt(args[4]),
        toInt(args[5]),
        toInt(args[6]),
        toInt(args[7]),
        toInt(args[8]),
        toInt(args[9]),
        bytes,
      );
      return;
    }
    const image = imageDataOf(source);
    if (image) {
      if (pboBound) {
        stateOf(this).recordError(C1.INVALID_OPERATION);
        return;
      }
      const data = image.data as ArrayBufferView;
      cmd.texSubImage3D(
        toInt(args[0]),
        toInt(args[1]),
        toInt(args[2]),
        toInt(args[3]),
        toInt(args[4]),
        toInt(args[5]) || image.width,
        toInt(args[6]) || image.height,
        toInt(args[7]) || 1,
        toInt(args[8]),
        toInt(args[9]),
        new Uint8Array(data.buffer, data.byteOffset, data.byteLength),
      );
      return;
    }
    stateOf(this).texPbo(
      true,
      true,
      toInt(args[0]),
      toInt(args[1]),
      toInt(args[8]),
      toInt(args[2]),
      toInt(args[3]),
      toInt(args[4]),
      toInt(args[5]),
      toInt(args[6]),
      toInt(args[7]),
      toInt(args[8]),
      toInt(args[9]),
      toIndex(source),
    );
  }

  transformFeedbackVaryings(
    program: unknown,
    varyings: ArrayLike<string>,
    bufferMode: number,
  ): void {
    const ownedProgram = webGlObjectArg(program, WebGLProgram, "transformFeedbackVaryings");
    if (!stateOf(this).syncReady()) return;
    if (!stateOf(this).requireOwned(ownedProgram)) return;
    const names: string[] = [];
    const count = toInt(varyings.length);
    for (let i = 0; i < count; i++) names.push(String(varyings[i]));
    try {
      bridge().webglTransformFeedbackVaryings?.(
        stateOf(this).id,
        WebGLObject.nameOf(ownedProgram),
        names,
        toInt(bufferMode),
      );
    } catch {}
  }

  uniform1ui(location: unknown, x: number): void {
    const values = uintScratchViews[1];
    values[0] = toInt(x) >>> 0;
    uniformUints(stateOf(this), location, 1, values);
  }

  uniform1uiv(
    location: unknown,
    data: ArrayLike<number>,
    srcOffset?: number,
    srcLength?: number,
  ): void {
    uniformUints(stateOf(this), location, 1, data, srcOffset, srcLength);
  }

  uniform2ui(location: unknown, x: number, y: number): void {
    const vx = toInt(x) >>> 0;
    const vy = toInt(y) >>> 0;
    const values = uintScratchViews[2];
    values[0] = vx;
    values[1] = vy;
    uniformUints(stateOf(this), location, 2, values);
  }

  uniform2uiv(
    location: unknown,
    data: ArrayLike<number>,
    srcOffset?: number,
    srcLength?: number,
  ): void {
    uniformUints(stateOf(this), location, 2, data, srcOffset, srcLength);
  }

  uniform3ui(location: unknown, x: number, y: number, z: number): void {
    const vx = toInt(x) >>> 0;
    const vy = toInt(y) >>> 0;
    const vz = toInt(z) >>> 0;
    const values = uintScratchViews[3];
    values[0] = vx;
    values[1] = vy;
    values[2] = vz;
    uniformUints(stateOf(this), location, 3, values);
  }

  uniform3uiv(
    location: unknown,
    data: ArrayLike<number>,
    srcOffset?: number,
    srcLength?: number,
  ): void {
    uniformUints(stateOf(this), location, 3, data, srcOffset, srcLength);
  }

  uniform4ui(location: unknown, x: number, y: number, z: number, w: number): void {
    const vx = toInt(x) >>> 0;
    const vy = toInt(y) >>> 0;
    const vz = toInt(z) >>> 0;
    const vw = toInt(w) >>> 0;
    const values = uintScratchViews[4];
    values[0] = vx;
    values[1] = vy;
    values[2] = vz;
    values[3] = vw;
    uniformUints(stateOf(this), location, 4, values);
  }

  uniform4uiv(
    location: unknown,
    data: ArrayLike<number>,
    srcOffset?: number,
    srcLength?: number,
  ): void {
    uniformUints(stateOf(this), location, 4, data, srcOffset, srcLength);
  }

  uniformBlockBinding(program: unknown, blockIndex: number, binding: number): void {
    const owned = webGlObjectArg(program, WebGLProgram, "uniformBlockBinding");
    if (!stateOf(this).live.has(owned)) {
      stateOf(this).recordError(C1.INVALID_OPERATION);
      return;
    }
    stateOf(this).cmd.uniformBlockBinding(
      WebGLObject.nameOf(owned),
      toInt(blockIndex),
      toInt(binding),
    );
  }

  uniformMatrix2x3fv(
    location: unknown,
    transpose: unknown,
    data: ArrayLike<number>,
    srcOffset?: number,
    srcLength?: number,
  ): void {
    nonSquareMatrix(stateOf(this), location, 2, 3, transpose, data, srcOffset, srcLength);
  }

  uniformMatrix2x4fv(
    location: unknown,
    transpose: unknown,
    data: ArrayLike<number>,
    srcOffset?: number,
    srcLength?: number,
  ): void {
    nonSquareMatrix(stateOf(this), location, 2, 4, transpose, data, srcOffset, srcLength);
  }

  uniformMatrix3x2fv(
    location: unknown,
    transpose: unknown,
    data: ArrayLike<number>,
    srcOffset?: number,
    srcLength?: number,
  ): void {
    nonSquareMatrix(stateOf(this), location, 3, 2, transpose, data, srcOffset, srcLength);
  }

  uniformMatrix3x4fv(
    location: unknown,
    transpose: unknown,
    data: ArrayLike<number>,
    srcOffset?: number,
    srcLength?: number,
  ): void {
    nonSquareMatrix(stateOf(this), location, 3, 4, transpose, data, srcOffset, srcLength);
  }

  uniformMatrix4x2fv(
    location: unknown,
    transpose: unknown,
    data: ArrayLike<number>,
    srcOffset?: number,
    srcLength?: number,
  ): void {
    nonSquareMatrix(stateOf(this), location, 4, 2, transpose, data, srcOffset, srcLength);
  }

  uniformMatrix4x3fv(
    location: unknown,
    transpose: unknown,
    data: ArrayLike<number>,
    srcOffset?: number,
    srcLength?: number,
  ): void {
    nonSquareMatrix(stateOf(this), location, 4, 3, transpose, data, srcOffset, srcLength);
  }

  vertexAttribDivisor(index: number, divisor: number): void {
    stateOf(this).vertexAttribDivisor(index, divisor);
  }

  vertexAttribI4i(index: number, x: number, y: number, z: number, w: number): void {
    writeVertexAttribI4(stateOf(this), index, false, x, y, z, w);
  }

  vertexAttribI4iv(index: number, values: ArrayLike<number>): void {
    if (!hasAttribComponents(values, 4)) {
      stateOf(this).recordError(C1.INVALID_VALUE);
      return;
    }
    writeVertexAttribI4(stateOf(this), index, false, values[0], values[1], values[2], values[3]);
  }

  vertexAttribI4ui(index: number, x: number, y: number, z: number, w: number): void {
    writeVertexAttribI4(stateOf(this), index, true, x, y, z, w);
  }

  vertexAttribI4uiv(index: number, values: ArrayLike<number>): void {
    if (!hasAttribComponents(values, 4)) {
      stateOf(this).recordError(C1.INVALID_VALUE);
      return;
    }
    writeVertexAttribI4(stateOf(this), index, true, values[0], values[1], values[2], values[3]);
  }

  vertexAttribIPointer(
    index: number,
    size: number,
    type: number,
    stride: number,
    offset: number,
  ): void {
    const at = toInt(index);
    const sizeValue = toInt(size);
    const ty = toInt(type);
    const strideValue = toInt(stride);
    const offsetValue = Math.max(0, toInt(offset));
    if (!isIntegerAttribType(ty)) {
      stateOf(this).recordError(C1.INVALID_ENUM);
      return;
    }
    const attrib = stateOf(this).attrib(at);
    if (attrib) {
      attrib.integer = true;
      attrib.size = sizeValue;
      attrib.type = ty;
      attrib.stride = strideValue;
      attrib.offset = offsetValue;
      attrib.buffer = stateOf(this).attribBuffer();
    }
    stateOf(this).cmd.vertexAttribIPointer(at, sizeValue, ty, strideValue, offsetValue);
  }

  waitSync(sync: unknown, flags: number, timeout: number): void {
    const owned = webGlObjectArg(sync, WebGLSync, "waitSync");
    stateOf(this).waitSync(owned, toInt(flags), Number(timeout));
  }
}

// The uint vectors bypass the command buffer, so the Boa argument is copied into the scratch
// first and only `uintView` runs when that copy rejects the value.
function uniformUints(
  base: WebGlShared,
  location: unknown,
  components: number,
  data: unknown,
  srcOffset?: number,
  srcLength?: number,
): void {
  if (!base.syncReady()) return;
  const loc = base.validateUniformLocation(location);
  if (loc === null) return;
  if (loc >= 0) {
    const range = uniformArrayRange(data, srcOffset, srcLength, components);
    if (!range) {
      base.recordError(C1.INVALID_VALUE);
      return;
    }
    srcOffset = range.offset;
    srcLength = range.length;
  }
  const copied = isBoaArgument(data)
    ? copyBoaBytes(
        data,
        WEBGL_BOA_COPY_KIND.UINT32,
        boaElemOffset(srcOffset),
        boaElemCount(srcLength),
      )
    : -1;
  const values =
    copied >= 0
      ? new Uint32Array(boaScratch.buffer, 0, copied >>> 2)
      : uintView(data, srcOffset, srcLength);
  try {
    bridge().webglUniformUiv(base.id, loc, components, values);
  } catch {}
  releaseBoaScratch();
}

function nonSquareMatrix(
  base: WebGlShared,
  location: unknown,
  cols: number,
  rows: number,
  transpose: unknown,
  data: ArrayLike<number>,
  srcOffset?: number,
  srcLength?: number,
): void {
  if (!base.syncReady()) return;
  const loc = base.validateUniformLocation(location);
  if (loc === null) return;
  if (loc >= 0) {
    const range = uniformArrayRange(data, srcOffset, srcLength, cols * rows);
    if (!range) {
      base.recordError(C1.INVALID_VALUE);
      return;
    }
    srcOffset = range.offset;
    srcLength = range.length;
  }
  const copied = isBoaArgument(data)
    ? copyBoaBytes(
        data,
        WEBGL_BOA_COPY_KIND.FLOAT32,
        boaElemOffset(srcOffset),
        boaElemCount(srcLength),
      )
    : -1;
  const values =
    copied >= 0
      ? new Float32Array(boaScratch.buffer, 0, copied >>> 2)
      : floatView(data, srcOffset, srcLength);
  try {
    bridge().webglUniformMatrixNonSq(base.id, loc, cols, rows, !!transpose, values);
  } catch {}
  releaseBoaScratch();
}

function writeVertexAttribI4(
  base: WebGlShared,
  index: number,
  unsigned: boolean,
  x: number,
  y: number,
  z: number,
  w: number,
): void {
  const attrib = base.attrib(index);
  if (attrib) {
    attrib.integer = true;
    attrib.genericKind = unsigned ? "u32" : "i32";
    attrib.value = unsigned
      ? new Uint32Array([Number(x), Number(y), Number(z), Number(w)])
      : new Int32Array([Number(x), Number(y), Number(z), Number(w)]);
  }
  if (!base.syncReady()) return;
  try {
    bridge().webglVertexAttribI4(
      base.id,
      toInt(index),
      unsigned,
      toInt(x),
      toInt(y),
      toInt(z),
      toInt(w),
    );
  } catch {}
}

export type WebGlContext = WebGLRenderingContext | WebGL2RenderingContext;

/**
 * Creates the context for a canvas: the first `getContext` call decides the API and the
 * attributes. Returns null when the wasm side refuses the configuration.
 */
export function makeWebGLContext(
  canvas: WebGLCanvasHost,
  contextType: "webgl" | "webgl2",
  attributes: unknown,
): WebGlContext | null {
  const raw = typeof attributes === "object" && attributes !== null ? attributes : {};
  const read = (name: string, fallback: boolean): boolean => {
    const value = Reflect.get(raw, name);
    return typeof value === "boolean" ? value : fallback;
  };
  const alpha = read("alpha", true);
  const antialias = read("antialias", true);
  const depth = read("depth", true);
  const stencil = read("stencil", false);
  const premultipliedAlpha = read("premultipliedAlpha", true);
  const preserveDrawingBuffer = read("preserveDrawingBuffer", false);
  const webgl2 = contextType === "webgl2";
  const width = Math.min(MAX_DRAWING_BUFFER_DIM, canvasAxisDimension(canvas.width, 300));
  const height = Math.min(MAX_DRAWING_BUFFER_DIM, canvasAxisDimension(canvas.height, 150));
  let created = false;
  try {
    created = !!bridge().webglCreate(
      canvas._id,
      width,
      height,
      webgl2,
      alpha,
      depth,
      stencil,
      premultipliedAlpha,
      preserveDrawingBuffer,
      antialias,
    );
  } catch {
    created = false;
  }
  if (!created) return null;
  const attrs: Record<string, unknown> = {
    alpha,
    antialias,
    depth,
    desynchronized: read("desynchronized", false),
    failIfMajorPerformanceCaveat: read("failIfMajorPerformanceCaveat", false),
    powerPreference:
      typeof Reflect.get(raw, "powerPreference") === "string"
        ? Reflect.get(raw, "powerPreference")
        : "default",
    premultipliedAlpha,
    preserveDrawingBuffer,
    stencil,
    xrCompatible: read("xrCompatible", false),
  };
  return Reflect.construct(
    WebGlContextBase,
    [CTOR, canvas, attrs, webgl2],
    webgl2 ? WebGL2RenderingContext : WebGLRenderingContext,
  ) as WebGLRenderingContext | WebGL2RenderingContext;
}

/** Releases a canvas's context when its wrapper is finalized. */
export function releaseWebGLContext(nodeId: number): void {
  try {
    bridge().webglRelease(nodeId);
  } catch {}
}

adoptBasePrototype(WebGLRenderingContext.prototype, WebGlContextBase.prototype);
adoptBasePrototype(WebGL2RenderingContext.prototype, WebGlContextBase.prototype);

// These two interfaces do not inherit from another interface, so WebIDL makes their interface
// objects inherit directly from Function.prototype instead of the shared implementation class.
Object.setPrototypeOf(WebGLRenderingContext, Function.prototype);
Object.setPrototypeOf(WebGL2RenderingContext, Function.prototype);

// WebIDL operation length is the minimum required argument count across an identifier's overloads.
const WEBGL_OPERATION_LENGTHS: readonly (readonly [string, number])[] = [
  ["bufferData", 3],
  ["bufferSubData", 3],
  ["compressedTexImage2D", 7],
  ["compressedTexSubImage2D", 8],
  ["drawingBufferStorage", 3],
  ["texImage2D", 6],
  ["texSubImage2D", 7],
  ["uniform1fv", 2],
  ["uniform1iv", 2],
  ["uniform2fv", 2],
  ["uniform2iv", 2],
  ["uniform3fv", 2],
  ["uniform3iv", 2],
  ["uniform4fv", 2],
  ["uniform4iv", 2],
  ["uniformMatrix2fv", 3],
  ["uniformMatrix3fv", 3],
  ["uniformMatrix4fv", 3],
];

const WEBGL2_ONLY_OPERATION_LENGTHS: readonly (readonly [string, number])[] = [
  ["clearBufferfv", 3],
  ["clearBufferiv", 3],
  ["clearBufferuiv", 3],
  ["compressedTexImage3D", 8],
  ["compressedTexSubImage3D", 10],
  ["getBufferSubData", 3],
  ["texImage3D", 10],
  ["texSubImage3D", 11],
  ["uniform1uiv", 2],
  ["uniform2uiv", 2],
  ["uniform3uiv", 2],
  ["uniform4uiv", 2],
  ["uniformMatrix2x3fv", 3],
  ["uniformMatrix2x4fv", 3],
  ["uniformMatrix3x2fv", 3],
  ["uniformMatrix3x4fv", 3],
  ["uniformMatrix4x2fv", 3],
  ["uniformMatrix4x3fv", 3],
];

function defineOperationLengths(
  proto: object,
  operations: readonly (readonly [string, number])[],
): void {
  for (const [name, length] of operations) {
    const desc = Object.getOwnPropertyDescriptor(proto, name);
    if (!desc || typeof desc.value !== "function") continue;
    Object.defineProperty(desc.value, "length", { value: length, configurable: true });
  }
}

defineOperationLengths(WebGLRenderingContext.prototype, WEBGL_OPERATION_LENGTHS);
defineOperationLengths(WebGL2RenderingContext.prototype, WEBGL_OPERATION_LENGTHS);
defineOperationLengths(WebGL2RenderingContext.prototype, WEBGL2_ONLY_OPERATION_LENGTHS);

for (const [name, ctor] of [
  ["WebGLRenderingContext", WebGLRenderingContext],
  ["WebGL2RenderingContext", WebGL2RenderingContext],
  ["WebGLObject", WebGLObject],
  ["WebGLBuffer", WebGLBuffer],
  ["WebGLTexture", WebGLTexture],
  ["WebGLFramebuffer", WebGLFramebuffer],
  ["WebGLRenderbuffer", WebGLRenderbuffer],
  ["WebGLProgram", WebGLProgram],
  ["WebGLShader", WebGLShader],
  ["WebGLUniformLocation", WebGLUniformLocation],
  ["WebGLVertexArrayObject", WebGLVertexArrayObject],
  ["WebGLSampler", WebGLSampler],
  ["WebGLQuery", WebGLQuery],
  ["WebGLSync", WebGLSync],
  ["WebGLTransformFeedback", WebGLTransformFeedback],
  ["WebGLActiveInfo", WebGLActiveInfo],
  ["WebGLShaderPrecisionFormat", WebGLShaderPrecisionFormat],
  ["WebGLContextEvent", WebGLContextEvent],
] as const) {
  ksGlobalByKey[name] = ctor;
  defineTag(ctor, name);
  // WebIDL interface objects report the minimum required constructor argument count: only
  // WebGLContextEvent has a constructor, with type required and eventInit optional.
  Object.defineProperty(ctor, "length", {
    value: name === "WebGLContextEvent" ? 1 : 0,
    writable: false,
    enumerable: false,
    configurable: true,
  });
}

for (const proto of [
  WebGlContextBase.prototype,
  WebGLRenderingContext.prototype,
  WebGL2RenderingContext.prototype,
  WebGLObject.prototype,
  WebGLBuffer.prototype,
  WebGLTexture.prototype,
  WebGLFramebuffer.prototype,
  WebGLRenderbuffer.prototype,
  WebGLProgram.prototype,
  WebGLShader.prototype,
  WebGLUniformLocation.prototype,
  WebGLVertexArrayObject.prototype,
  WebGLSampler.prototype,
  WebGLQuery.prototype,
  WebGLSync.prototype,
  WebGLTransformFeedback.prototype,
  WebGLActiveInfo.prototype,
  WebGLShaderPrecisionFormat.prototype,
  WebGLContextEvent.prototype,
]) {
  makePrototypeEnumerable(proto);
}

installWebGlConstants(WebGLRenderingContext, WEBGL1_CONSTANTS);
installWebGlConstants(WebGL2RenderingContext, WEBGL2_CONSTANTS);

export { WEBGL1_CONSTANTS, WEBGL2_CONSTANTS };

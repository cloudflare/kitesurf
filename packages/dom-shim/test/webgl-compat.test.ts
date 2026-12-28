// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Boa hands typed arrays to the shim as proxies that are not ArrayBuffer views. These cover the
// bridge unwrap/write hooks: uploads read the proxy's bytes once, and readbacks copy the result
// back into its backing store.

import { afterEach, beforeEach, expect, it, vi } from "vitest";

const bridge = vi.hoisted(() => ({
  canRestore: true,
  unwrap: undefined as ((value: unknown) => Uint8Array | undefined) | undefined,
  write: undefined as
    | ((value: unknown, byteOffset: number, data: Uint8Array) => boolean)
    | undefined,
  copy: undefined as
    | ((
        value: unknown,
        kind: number,
        elemOffset: number,
        elemCount: number,
        dst: Uint8Array,
        dstByteOffset: number,
      ) => number)
    | undefined,
  texImage2DBoa: undefined as
    | ((
        ...args: [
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
        ]
      ) => number)
    | undefined,
  texSubImage2DBoa: undefined as
    | ((
        ...args: [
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
        ]
      ) => number)
    | undefined,
  decodeImageBytes: undefined as ((bytes: Uint8Array) => Uint8Array) | undefined,
  uploadDomImageRect: undefined as ((...args: unknown[]) => boolean) | undefined,
  uploadRgba8: undefined as ((...args: unknown[]) => boolean) | undefined,
  texPbo: undefined as ((...args: unknown[]) => void) | undefined,
  uploadDomImageRectCalls: [] as unknown[][],
  uploadRgba8Calls: [] as unknown[][],
  canvasPixels: new Uint8Array(0),
  canvasSource: undefined as { kind: "canvas" | "img"; src: string } | null | undefined,
  canvasOriginClean: true,
  taintedIds: [] as number[],
  enableExtensionCalls: [] as [number, string][],
  clearedCanvasIds: [] as number[],
  canvasFlushes: 0,
  attributes: new Map<number, string[]>(),
  attributeListCalls: 0,
  execs: [] as Uint8Array[],
  readPixels: new Uint8Array(0),
  bufferSubData: new Uint8Array(0),
  bufferSubDataLengths: [] as number[],
  uniformUiv: [] as { components: number; values: Uint32Array }[],
  copyTexSubImage3D: [] as number[][],
  bindings: new Map<number, number>(),
  createIds: [] as number[],
  nextObjectId: 1,
  binding: undefined as
    | {
        gl: unknown;
        nodeId: number;
        flush: () => void;
        markDrawn: () => void;
        extractHandle: (value: unknown) => number;
      }
    | undefined,
  presents: 0,
  resizes: [] as number[][],
  storages: [] as number[][],
  getVertexAttrib: undefined as
    | ((nodeId: number, index: number, pname: number) => unknown)
    | undefined,
  getVertexAttribOffset: undefined as
    | ((nodeId: number, index: number, pname: number) => number)
    | undefined,
  getUniform: undefined as
    | ((nodeId: number, program: number, location: number) => unknown)
    | undefined,
  execRc: 0,
  presentRc: 0,
  endFrames: 0,
  attachment: { name: 0, type: 0 },
  onExec: undefined as ((bytes: Uint8Array) => void) | undefined,
  onDelete: undefined as ((kind: number, id: number) => void) | undefined,
  error: 0,
  getProgramParameter: undefined as
    | ((nodeId: number, program: number, pname: number) => number | null | undefined)
    | undefined,
  getShaderParameter: undefined as
    | ((nodeId: number, shader: number, pname: number) => number | null | undefined)
    | undefined,
  getParameter: undefined as ((nodeId: number, pname: number) => unknown) | undefined,
  getTexParameter: undefined as
    | ((nodeId: number, target: number, pname: number) => number)
    | undefined,
  getBufferParameter: undefined as
    | ((nodeId: number, target: number, pname: number) => number | null | undefined)
    | undefined,
  getRenderbufferParameter: undefined as
    | ((nodeId: number, target: number, pname: number) => number | null | undefined)
    | undefined,
  getFramebufferAttachmentParameter: undefined as
    | ((nodeId: number, target: number, attachment: number, pname: number) => number | null | undefined)
    | undefined,
  bufferParameterCalls: [] as number[][],
  deleteCalls: [] as number[][],
  getUniformLocation: undefined as
    | ((nodeId: number, program: number, name: string) => number)
    | undefined,
  getAttribLocation: undefined as
    | ((nodeId: number, program: number, name: string) => number)
    | undefined,
  uniformLocationCalls: [] as [number, number, string][],
  deleteResult: undefined as boolean | undefined,
  transformFeedbackVaryings: [] as { program: number; varyings: string[]; mode: number }[],
  transformFeedbackVaryingInfo: undefined as
    | ((program: number, index: number) => { name: string; size: number; type: number } | null)
    | undefined,
  indexedParameter: undefined as ((target: number, index: number) => unknown) | undefined,
  beginQueryCalls: [] as number[],
  endQueryCalls: [] as number[],
  queryResult: 0,
  contextAttributes: undefined as Record<string, unknown> | null | undefined,
  getUniformIndices: undefined as
    | ((nodeId: number, program: number, namesJoined: string) => Uint32Array | null)
    | undefined,
  getUniformBlockIndex: undefined as
    | ((nodeId: number, program: number, name: string) => number)
    | undefined,
  getActiveUniformBlockName: undefined as
    | ((nodeId: number, program: number, index: number) => string)
    | undefined,
  getActiveUniformBlockParameter: undefined as
    | ((nodeId: number, program: number, blockIndex: number, pname: number) => unknown)
    | undefined,
  getActiveUniform: undefined as
    | ((
        nodeId: number,
        program: number,
        index: number,
      ) => { name: string; size: number; type: number } | null)
    | undefined,
  getActiveAttrib: undefined as
    | ((
        nodeId: number,
        program: number,
        index: number,
      ) => { name: string; size: number; type: number } | null)
    | undefined,
  getActiveUniforms: undefined as
    | ((
        nodeId: number,
        program: number,
        indices: Uint32Array,
        pname: number,
      ) => Array<number | boolean> | null)
    | undefined,
  getFragDataLocation: undefined as
    | ((nodeId: number, program: number, name: string) => number)
    | undefined,
  readPixelsInto: undefined as
    | ((
        nodeId: number,
        x: number,
        y: number,
        width: number,
        height: number,
        format: number,
        type: number,
        dst: Uint8Array,
      ) => number)
    | undefined,
  readPixelsToPboCalls: [] as number[][],
}));

vi.mock("../src/state.js", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../src/state.js")>();
  return {
    ...actual,
    get dom() {
      return {
        webglCreate: () => true,
        webglResize: (nodeId: number, width: number, height: number) => {
          bridge.resizes.push([nodeId, width, height]);
        },
        webglDrawingBufferStorage: (
          nodeId: number,
          format: number,
          width: number,
          height: number,
        ) => {
          bridge.storages.push([nodeId, format, width, height]);
        },
        webglExec: (_nodeId: number, bytes: Uint8Array) => {
          bridge.execs.push(bytes.slice());
          bridge.onExec?.(bytes);
          return bridge.execRc;
        },
        webglPresent: () => {
          bridge.presents += 1;
          return bridge.presentRc;
        },
        webglGetContextAttributes: () => bridge.contextAttributes ?? null,
        webglEndFrame: () => {
          bridge.endFrames += 1;
        },
        webglRelease: () => {},
        webglRestoreContext: () => bridge.canRestore,
        webglEnableExtension: (nodeId: number, name: string) => {
          bridge.enableExtensionCalls.push([nodeId, name]);
        },
        clearCanvasPixels: (nodeId: number) => {
          bridge.clearedCanvasIds.push(nodeId);
        },
        canvasGetImageData: () => bridge.canvasPixels,
        canvasSourceInfo: () => bridge.canvasSource ?? null,
        canvasIsOriginClean: () => bridge.canvasOriginClean,
        imageBytesAreOriginClean: () => true,
        webglMarkTainted: (nodeId: number) => {
          bridge.taintedIds.push(nodeId);
        },
        canvasApplyOps: () => 1,
        canvasFlush: () => {
          bridge.canvasFlushes += 1;
          return 1;
        },
        attributeList: (nodeId: number) => {
          bridge.attributeListCalls += 1;
          return { attributes: bridge.attributes.get(nodeId) ?? [] };
        },
        setAttribute: (nodeId: number, name: string, value: string) => {
          const flat = bridge.attributes.get(nodeId) ?? [];
          for (let i = 0; i < flat.length; i += 2) {
            if (flat[i] === name) {
              flat[i + 1] = value;
              return true;
            }
          }
          flat.push(name, value);
          bridge.attributes.set(nodeId, flat);
          return true;
        },
        removeAttribute: (nodeId: number, name: string) => {
          const flat = bridge.attributes.get(nodeId) ?? [];
          for (let i = 0; i < flat.length; i += 2) {
            if (flat[i] === name) {
              flat.splice(i, 2);
              return true;
            }
          }
          return false;
        },
        webglCreateObject: (_nodeId: number, _kind: number, _extra: number) => {
          const id = bridge.nextObjectId++;
          bridge.createIds.push(id);
          return id;
        },
        webglDeleteObject: (nodeId: number, kind: number, id: number) => {
          bridge.deleteCalls.push([nodeId, kind, id]);
          bridge.onDelete?.(kind, id);
          return bridge.deleteResult;
        },
        webglTransformFeedbackVaryings: (
          _nodeId: number,
          program: number,
          varyings: string[],
          mode: number,
        ) => {
          bridge.transformFeedbackVaryings.push({
            program,
            varyings: [...varyings],
            mode,
          });
        },
        webglGetTransformFeedbackVarying: (_nodeId: number, program: number, index: number) =>
          bridge.transformFeedbackVaryingInfo
            ? bridge.transformFeedbackVaryingInfo(program, index)
            : null,
        webglGetIndexedParameter: (_nodeId: number, target: number, index: number) =>
          bridge.indexedParameter ? bridge.indexedParameter(target, index) : 0,
        webglBeginQuery: (_nodeId: number, target: number) => {
          bridge.beginQueryCalls.push(target);
        },
        webglEndQuery: (_nodeId: number, target: number) => {
          bridge.endQueryCalls.push(target);
        },
        webglGetQueryResult: () => bridge.queryResult,
        webglGetParameter: (nodeId: number, pname: number) =>
          bridge.getParameter
            ? bridge.getParameter(nodeId, pname)
            : (bridge.bindings.get(pname) ?? 0),
        get webglGetFramebufferAttachmentParameter() {
          if (bridge.getFramebufferAttachmentParameter) {
            return bridge.getFramebufferAttachmentParameter;
          }
          return (
            _nodeId: number,
            _target: number,
            _attachment: number,
            pname: number,
          ) => {
            if (pname === 0x8cd1) return bridge.attachment.name;
            if (pname === 0x8cd0) return bridge.attachment.type;
            return 0;
          };
        },
        webglGetRenderbufferParameter: (_nodeId: number, target: number, pname: number) =>
          bridge.getRenderbufferParameter
            ? bridge.getRenderbufferParameter(_nodeId, target, pname)
            : 0,
        get webglGetVertexAttrib() {
          return bridge.getVertexAttrib;
        },
        get webglGetVertexAttribOffset() {
          return bridge.getVertexAttribOffset;
        },
        get webglGetUniform() {
          return bridge.getUniform;
        },
        webglGetError: () => {
          const code = bridge.error;
          bridge.error = 0;
          return code;
        },
        webglReadPixels: () => bridge.readPixels.slice(),
        webglReadPixelsInto: (
          nodeId: number,
          x: number,
          y: number,
          width: number,
          height: number,
          format: number,
          type: number,
          dst: Uint8Array,
        ) => {
          if (bridge.readPixelsInto) {
            return bridge.readPixelsInto(nodeId, x, y, width, height, format, type, dst);
          }
          const n = Math.min(bridge.readPixels.length, dst.length);
          dst.set(bridge.readPixels.subarray(0, n));
          return n;
        },
        webglReadPixelsToPbo: (
          nodeId: number,
          x: number,
          y: number,
          width: number,
          height: number,
          format: number,
          type: number,
          offset: number,
        ) => {
          bridge.readPixelsToPboCalls.push([nodeId, x, y, width, height, format, type, offset]);
        },
        webglGetUniformIndices: (nodeId: number, program: number, namesJoined: string) =>
          bridge.getUniformIndices
            ? bridge.getUniformIndices(nodeId, program, namesJoined)
            : new Uint32Array(0),
        webglGetUniformBlockIndex: (nodeId: number, program: number, name: string) =>
          bridge.getUniformBlockIndex
            ? bridge.getUniformBlockIndex(nodeId, program, name)
            : 0xffffffff,
        webglGetActiveUniformBlockName: (nodeId: number, program: number, index: number) =>
          bridge.getActiveUniformBlockName
            ? bridge.getActiveUniformBlockName(nodeId, program, index)
            : "",
        webglGetActiveUniformBlockParameter: (
          nodeId: number,
          program: number,
          blockIndex: number,
          pname: number,
        ) =>
          bridge.getActiveUniformBlockParameter
            ? bridge.getActiveUniformBlockParameter(nodeId, program, blockIndex, pname)
            : null,
        webglGetActiveUniform: (nodeId: number, program: number, index: number) =>
          bridge.getActiveUniform ? bridge.getActiveUniform(nodeId, program, index) : null,
        webglGetActiveAttrib: (nodeId: number, program: number, index: number) =>
          bridge.getActiveAttrib ? bridge.getActiveAttrib(nodeId, program, index) : null,
        webglGetActiveUniforms: (
          nodeId: number,
          program: number,
          indices: Uint32Array,
          pname: number,
        ) =>
          bridge.getActiveUniforms
            ? bridge.getActiveUniforms(nodeId, program, indices, pname)
            : null,
        webglGetFragDataLocation: (nodeId: number, program: number, name: string) =>
          bridge.getFragDataLocation
            ? bridge.getFragDataLocation(nodeId, program, name)
            : -1,
        webglGetBufferSubData: (
          _nodeId: number,
          _target: number,
          _srcByteOffset: number,
          length: number,
        ) => {
          bridge.bufferSubDataLengths.push(length);
          return bridge.bufferSubData.slice();
        },
        get webglUnwrapBuffer() {
          return bridge.unwrap;
        },
        get webglWriteBuffer() {
          return bridge.write;
        },
        get webglCopyBoaBuffer() {
          return bridge.copy;
        },
        get webglTexImage2DBoa() {
          return bridge.texImage2DBoa;
        },
        get webglTexSubImage2DBoa() {
          return bridge.texSubImage2DBoa;
        },
        get decodeImageBytes() {
          return bridge.decodeImageBytes;
        },
        get webglUploadDomImageRect() {
          return bridge.uploadDomImageRect;
        },
        get webglUploadRgba8() {
          return bridge.uploadRgba8;
        },
        get webglTexPbo() {
          return bridge.texPbo;
        },
        webglUniformUiv: (
          _nodeId: number,
          _location: number,
          components: number,
          values: Uint32Array,
        ) => {
          bridge.uniformUiv.push({ components, values: values.slice() });
        },
        // eslint-disable-next-line max-params -- mirrors the WebGL copy signature.
        webglCopyTexSubImage3D: (
          _nodeId: number,
          target: number,
          level: number,
          xoffset: number,
          yoffset: number,
          zoffset: number,
          x: number,
          y: number,
          width: number,
          height: number,
        ) => {
          bridge.copyTexSubImage3D.push([
            target,
            level,
            xoffset,
            yoffset,
            zoffset,
            x,
            y,
            width,
            height,
          ]);
        },
        get webglGetUniformLocation() {
          return (nodeId: number, program: number, name: string) => {
            bridge.uniformLocationCalls.push([nodeId, program, name]);
            return bridge.getUniformLocation ? bridge.getUniformLocation(nodeId, program, name) : 0;
          };
        },
        webglGetBufferParameter: (nodeId: number, target: number, pname: number) => {
          bridge.bufferParameterCalls.push([nodeId, target, pname]);
          return bridge.getBufferParameter ? bridge.getBufferParameter(nodeId, target, pname) : 0;
        },
        webglGetAttribLocation: (nodeId: number, program: number, name: string) =>
          bridge.getAttribLocation ? bridge.getAttribLocation(nodeId, program, name) : 0,
        webglGetShaderParameter: (nodeId: number, shader: number, pname: number) =>
          bridge.getShaderParameter
            ? bridge.getShaderParameter(nodeId, shader, pname)
            : 0,
        get webglGetProgramParameter() {
          return bridge.getProgramParameter ?? (() => 0);
        },
        get webglGetTexParameter() {
          return bridge.getTexParameter ?? (() => 0);
        },
        webglBindFastPath: (
          gl: unknown,
          nodeId: number,
          flush: () => void,
          markDrawn: () => void,
          extractHandle: (value: unknown) => number,
        ) => {
          bridge.binding = { gl, nodeId, flush, markDrawn, extractHandle };
        },
      };
    },
  };
});

import type { DocumentImpl } from "../src/document.js";
import { createImageBitmap, makeCanvas2DContext } from "../src/canvas2d.js";
import { HTMLCanvasElement } from "../src/element/canvas.js";
import { elementAttributes } from "../src/element/element.js";
import { InternalElementCtorToken } from "../src/element/html-element.js";
import { KsEvent, KsProgressEvent } from "../src/events/event.js";
import { KsFile } from "../src/file-input.js";
import { buildDocument } from "../src/index.js";
import { getInternalState } from "../src/internal-state.js";
import { canvas2dCache } from "../src/registries.js";
import { installWindow, type ShimWindow } from "../src/window.js";
import {
  WEBGL_BOA_COPY_KIND,
  WEBGL_CMD_IDLE_SHRINK_FLUSHES,
  WEBGL_CMD_INITIAL_BYTES,
  WEBGL_CMD_OP,
  WEBGL_CMD_RETAIN_LIMIT,
  WEBGL_CMD_SHRINK_THRESHOLD,
  WebGlCmdBuf,
  elementCount,
} from "../src/webgl-cmd.js";
import {
  makeWebGLContext,
  WebGL2RenderingContext,
  WebGLBuffer,
  WebGLContextEvent,
  WebGLObject,
  WebGLProgram,
  WebGLQuery,
  WebGLRenderingContext,
  WebGLTransformFeedback,
} from "../src/webgl.js";

// A non-ArrayBuffer.isView object that forwards to a real byte store, like a Boa typed array
// proxy. It exposes only the properties the bridge reads, so a per-element loop would see
// undefined values.
class BoaBuffer implements ArrayLike<number> {
  readonly BYTES_PER_ELEMENT: number;
  readonly byteLength: number;
  readonly length: number;
  [index: number]: number;

  constructor(store: Uint8Array, tag: string) {
    this.BYTES_PER_ELEMENT = tag === "Uint8Array" ? 1 : 4;
    this.byteLength = store.byteLength;
    this.length = store.byteLength / this.BYTES_PER_ELEMENT;
    Object.defineProperty(this, Symbol.toStringTag, { value: tag, configurable: true });
  }
}

function unwrapTo(store: Uint8Array, proxy: BoaBuffer): void {
  bridge.unwrap = (value) => (value === proxy ? store.slice() : undefined);
}

function writeTo(store: Uint8Array, proxy: BoaBuffer): void {
  bridge.write = (value, byteOffset, data) => {
    if (value !== proxy) return false;
    store.set(data, byteOffset);
    return true;
  };
}

function context(): WebGL2RenderingContext {
  const ctx = makeWebGLContext({ _id: 1, width: 4, height: 4 }, "webgl2", {});
  if (!(ctx instanceof WebGL2RenderingContext)) throw new Error("context creation failed");
  return ctx;
}

type BoaStore = { bytes: Uint8Array; per: number; kind: number };

const boaStores: { proxy: object; store: BoaStore }[] = [];
let boaTraps = 0;
let copyCalls = 0;
let copyFailures = 0;

function boaStoreOf(value: unknown): BoaStore | undefined {
  for (const item of boaStores) if (item.proxy === value) return item.store;
  return undefined;
}

// The mock `webglCopyBoaBuffer`: the same contract the handle implements, including the
// `-(needed + 2)` reply that makes the shim reserve room and copy once more.
function copyBoa(
  value: unknown,
  kind: number,
  elemOffset: number,
  elemCount: number,
  dst: Uint8Array,
  dstByteOffset: number,
): number {
  copyCalls += 1;
  const store = boaStoreOf(value);
  if (!store) return -1;
  if (kind !== 0 && kind !== store.kind) return -1;
  const start = elemOffset * store.per;
  const available = Math.max(0, store.bytes.length - start);
  const wanted = elemCount < 0 ? available : Math.min(available, elemCount * store.per);
  if (copyFailures > 0) {
    copyFailures -= 1;
    return -(wanted + 2);
  }
  if (dstByteOffset + wanted > dst.length) return -(wanted + 2);
  dst.set(store.bytes.subarray(start, start + wanted), dstByteOffset);
  return wanted;
}

// A Boa typed array as the shim receives one: the bytes sit behind the bridge, so every property
// read crosses into the page. Each trap counts and then throws, so a leak fails the test.
class OpaqueBoaArray implements ArrayLike<number> {
  [index: number]: number;

  constructor(bytes: Uint8Array, per: number, kind: number) {
    boaStores.push({ proxy: this, store: { bytes, per, kind } });
  }

  get length(): number {
    boaTraps += 1;
    throw new Error("Boa proxy trap: length");
  }

  get BYTES_PER_ELEMENT(): number {
    boaTraps += 1;
    throw new Error("Boa proxy trap: BYTES_PER_ELEMENT");
  }

  get [Symbol.toStringTag](): string {
    boaTraps += 1;
    throw new Error("Boa proxy trap: Symbol.toStringTag");
  }
}

function encode(run: (ctx: WebGL2RenderingContext) => void): Uint8Array {
  bridge.execs.length = 0;
  const ctx = context();
  run(ctx);
  ctx.flush();
  expect(bridge.execs).toHaveLength(1);
  return bridge.execs[0];
}

/** The bytes a typed array views, which is what a Boa proxy hands the bridge. */
function viewOf(view: ArrayBufferView): Uint8Array {
  return new Uint8Array(view.buffer, view.byteOffset, view.byteLength);
}

function concatBytes(parts: Uint8Array[]): Uint8Array {
  const out = new Uint8Array(parts.reduce((total, part) => total + part.length, 0));
  let at = 0;
  for (const part of parts) {
    out.set(part, at);
    at += part.length;
  }
  return out;
}

function uniformBytes(
  op: number,
  location: number,
  transpose: number,
  length: number,
  payload: Uint8Array,
): Uint8Array {
  const header = transpose < 0 ? 9 : 10;
  const out = new Uint8Array(header + payload.length);
  const view = new DataView(out.buffer);
  out[0] = op;
  view.setInt32(1, location, true);
  let at = 5;
  if (transpose >= 0) {
    out[at] = transpose;
    at += 1;
  }
  view.setUint32(at, length, true);
  out.set(payload, at + 4);
  return out;
}

function typedFloatBytes(
  values: Float32Array,
  offset = 0,
  length = Math.max(0, values.length - offset),
): Uint8Array {
  return new Uint8Array(values.buffer, values.byteOffset + offset * 4, length * 4).slice();
}

function plainFloatBytes(
  values: ArrayLike<number>,
  offset = 0,
  length = Math.max(0, values.length - offset),
): Uint8Array {
  const out = new Float32Array(length);
  for (let i = 0; i < length; i++) out[i] = Number(values[offset + i]) || 0;
  return viewOf(out).slice();
}

function typedIntBytes(
  values: Int32Array,
  offset = 0,
  length = Math.max(0, values.length - offset),
): Uint8Array {
  return new Uint8Array(values.buffer, values.byteOffset + offset * 4, length * 4).slice();
}

function plainIntBytes(
  values: ArrayLike<number>,
  offset = 0,
  length = Math.max(0, values.length - offset),
): Uint8Array {
  const out = new Int32Array(length);
  for (let i = 0; i < length; i++) out[i] = Number(values[offset + i]) | 0;
  return viewOf(out).slice();
}

function webgl1Context(): WebGLRenderingContext {
  const ctx = makeWebGLContext({ _id: 2, width: 4, height: 4 }, "webgl", {});
  if (!(ctx instanceof WebGLRenderingContext)) throw new Error("context creation failed");
  return ctx;
}

function createLinkedProgram(gl: WebGLRenderingContext | WebGL2RenderingContext): WebGLProgram {
  const program = gl.createProgram();
  if (!program) throw new Error("program creation failed");
  const linkStatus = constant(gl, "LINK_STATUS");
  bridge.getProgramParameter = (_nodeId, _program, pname) => (pname === linkStatus ? 1 : 0);
  gl.linkProgram(program);
  return program;
}

let win: ShimWindow;
let savedEvent: PropertyDescriptor | undefined;
let savedProgressEvent: PropertyDescriptor | undefined;

beforeEach(() => {
  savedEvent = Object.getOwnPropertyDescriptor(globalThis, "Event");
  savedProgressEvent = Object.getOwnPropertyDescriptor(globalThis, "ProgressEvent");
  Reflect.set(globalThis, "Event", KsEvent);
  Reflect.set(globalThis, "ProgressEvent", KsProgressEvent);
  win = installWindow({} as DocumentImpl).window;

  bridge.unwrap = undefined;
  bridge.write = undefined;
  bridge.copy = undefined;
  bridge.texImage2DBoa = undefined;
  bridge.texSubImage2DBoa = undefined;
  bridge.decodeImageBytes = undefined;
  bridge.uploadDomImageRect = undefined;
  bridge.uploadRgba8 = undefined;
  bridge.texPbo = undefined;
  bridge.uploadDomImageRectCalls.length = 0;
  bridge.uploadRgba8Calls.length = 0;
  bridge.canvasPixels = new Uint8Array(0);
  bridge.canvasSource = undefined;
  bridge.canvasOriginClean = true;
  bridge.taintedIds.length = 0;
  bridge.enableExtensionCalls.length = 0;
  bridge.clearedCanvasIds.length = 0;
  bridge.canvasFlushes = 0;
  bridge.attributes.clear();
  bridge.attributeListCalls = 0;
  bridge.execs.length = 0;
  bridge.readPixels = new Uint8Array(0);
  bridge.bufferSubData = new Uint8Array(0);
  bridge.bufferSubDataLengths.length = 0;
  bridge.uniformUiv.length = 0;
  bridge.copyTexSubImage3D.length = 0;
  bridge.bindings.clear();
  bridge.createIds.length = 0;
  bridge.nextObjectId = 1;
  bridge.binding = undefined;
  bridge.presents = 0;
  bridge.resizes.length = 0;
  bridge.getVertexAttrib = undefined;
  bridge.getVertexAttribOffset = undefined;
  bridge.getUniform = undefined;
  bridge.execRc = 0;
  bridge.presentRc = 0;
  bridge.endFrames = 0;
  bridge.attachment = { name: 0, type: 0 };
  bridge.onExec = undefined;
  bridge.onDelete = undefined;
  bridge.error = 0;
  bridge.getProgramParameter = undefined;
  bridge.getShaderParameter = undefined;
  bridge.getParameter = undefined;
  bridge.getTexParameter = undefined;
  bridge.getBufferParameter = undefined;
  bridge.getRenderbufferParameter = undefined;
  bridge.getFramebufferAttachmentParameter = undefined;
  bridge.bufferParameterCalls.length = 0;
  bridge.deleteCalls.length = 0;
  bridge.getUniformLocation = undefined;
  bridge.uniformLocationCalls.length = 0;
  bridge.getAttribLocation = undefined;
  bridge.deleteResult = undefined;
  bridge.transformFeedbackVaryings.length = 0;
  bridge.transformFeedbackVaryingInfo = undefined;
  bridge.indexedParameter = undefined;
  bridge.beginQueryCalls.length = 0;
  bridge.endQueryCalls.length = 0;
  bridge.queryResult = 0;
  bridge.contextAttributes = undefined;
  bridge.getUniformIndices = undefined;
  bridge.getUniformBlockIndex = undefined;
  bridge.getActiveUniformBlockName = undefined;
  bridge.getActiveUniformBlockParameter = undefined;
  bridge.getActiveUniform = undefined;
  bridge.getActiveAttrib = undefined;
  bridge.getActiveUniforms = undefined;
  bridge.getFragDataLocation = undefined;
  bridge.readPixelsInto = undefined;
  bridge.readPixelsToPboCalls.length = 0;
  boaStores.length = 0;
  boaTraps = 0;
  copyCalls = 0;
  copyFailures = 0;
});

afterEach(() => {
  if (savedEvent) Object.defineProperty(globalThis, "Event", savedEvent);
  else Reflect.deleteProperty(globalThis, "Event");
  if (savedProgressEvent) Object.defineProperty(globalThis, "ProgressEvent", savedProgressEvent);
  else Reflect.deleteProperty(globalThis, "ProgressEvent");
  vi.restoreAllMocks();
});

const progressEventCtor = (): typeof KsProgressEvent => win.ProgressEvent as typeof KsProgressEvent;

it("constructs a ProgressEvent from its init dictionary", () => {
  const ctor = progressEventCtor();
  const event = new ctor("progress", { lengthComputable: true, loaded: 50, total: 100 });
  expect(event).toBeInstanceOf(win.Event);
  expect(event.type).toBe("progress");
  expect(event.lengthComputable).toBe(true);
  expect(event.loaded).toBe(50);
  expect(event.total).toBe(100);
});

it("defaults a ProgressEvent to a zero-length transfer", () => {
  const ctor = progressEventCtor();
  const event = new ctor("progress");
  expect(event.lengthComputable).toBe(false);
  expect(event.loaded).toBe(0);
  expect(event.total).toBe(0);
});

it("clamps negative and fractional ProgressEvent counts", () => {
  const ctor = progressEventCtor();
  const event = new ctor("progress", { loaded: -4, total: 2.9 });
  expect(event.loaded).toBe(0);
  expect(event.total).toBe(2);
});

it("uploads a Boa Uint8Array proxy's exact bytes with bufferData", () => {
  const store = new Uint8Array([1, 2, 3, 4]);
  const proxy = new BoaBuffer(store, "Uint8Array");
  unwrapTo(store, proxy);
  const ctx = context();

  ctx.bufferData(34962, proxy, 0x88e4);
  ctx.flush();

  expect(bridge.execs).toHaveLength(1);
  const bytes = bridge.execs[0];
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  expect(bytes[0]).toBe(WEBGL_CMD_OP.BUFFER_DATA);
  expect(view.getUint32(1, true)).toBe(34962);
  expect(view.getUint32(5, true)).toBe(4);
  expect([...bytes.subarray(9, 13)]).toEqual([1, 2, 3, 4]);
});

it("reads a Boa Float32Array proxy without a per-element loop with uniformMatrix4fv", () => {
  const floats = new Float32Array([1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16]);
  const store = new Uint8Array(floats.buffer, floats.byteOffset, floats.byteLength);
  const proxy = new BoaBuffer(store, "Float32Array");
  unwrapTo(store, proxy);
  const ctx = context();

  ctx.uniformMatrix4fv({}, false, proxy);
  ctx.flush();

  expect(bridge.execs).toHaveLength(1);
  const bytes = bridge.execs[0];
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  expect(bytes[0]).toBe(WEBGL_CMD_OP.UNIFORM_MATRIX4FV);
  expect(view.getInt32(1, true)).toBe(-1);
  expect(bytes[5]).toBe(0);
  expect(view.getUint32(6, true)).toBe(16);
  expect([...bytes.subarray(10)]).toEqual([...store]);
});

it("copies a Boa matrix into the command buffer with no proxy trap and identical bytes", () => {
  const floats = new Float32Array([1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16]);
  const proxy = new OpaqueBoaArray(viewOf(floats), 4, WEBGL_BOA_COPY_KIND.FLOAT32);
  bridge.copy = copyBoa;

  const direct = encode((ctx) => ctx.uniformMatrix4fv({}, false, proxy));
  const plain = encode((ctx) => ctx.uniformMatrix4fv({}, false, floats));

  expect(boaTraps).toBe(0);
  expect(copyCalls).toBe(1);
  const view = new DataView(direct.buffer, direct.byteOffset, direct.byteLength);
  expect(direct[0]).toBe(WEBGL_CMD_OP.UNIFORM_MATRIX4FV);
  expect(view.getInt32(1, true)).toBe(-1);
  expect(direct[5]).toBe(0);
  expect(view.getUint32(6, true)).toBe(16);
  expect([...direct.subarray(10)]).toEqual([...viewOf(floats)]);
  expect([...direct]).toEqual([...plain]);
});

it("copies a Boa vector sub-range with no proxy trap and identical bytes", () => {
  const floats = new Float32Array([1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
  const proxy = new OpaqueBoaArray(viewOf(floats), 4, WEBGL_BOA_COPY_KIND.FLOAT32);
  bridge.copy = copyBoa;

  const direct = encode((ctx) => ctx.uniform3fv({}, proxy, 1, 3));
  const plain = encode((ctx) => ctx.uniform3fv({}, floats, 1, 3));

  expect(boaTraps).toBe(0);
  expect(copyCalls).toBe(1);
  expect(direct[0]).toBe(WEBGL_CMD_OP.UNIFORM3FV);
  expect([...direct]).toEqual([...plain]);
});

it("copies a Boa Int32Array uniform with no proxy trap and identical bytes", () => {
  const ints = new Int32Array([-1, 2, -3, 4]);
  const proxy = new OpaqueBoaArray(viewOf(ints), 4, WEBGL_BOA_COPY_KIND.INT32);
  bridge.copy = copyBoa;

  const direct = encode((ctx) => ctx.uniform1iv({}, proxy));
  const plain = encode((ctx) => ctx.uniform1iv({}, ints));

  expect(boaTraps).toBe(0);
  expect(copyCalls).toBe(1);
  expect(direct[0]).toBe(WEBGL_CMD_OP.UNIFORM1IV);
  expect([...direct]).toEqual([...plain]);
});

it("copies Boa buffer bytes with no proxy trap and identical bytes", () => {
  const bytes = new Uint8Array([1, 2, 3, 4, 5, 6]);
  const proxy = new OpaqueBoaArray(bytes, 1, WEBGL_BOA_COPY_KIND.BYTES);
  bridge.copy = copyBoa;

  const direct = encode((ctx) => ctx.bufferData(34962, proxy, 0x88e4));
  const plain = encode((ctx) => ctx.bufferData(34962, bytes, 0x88e4));

  expect(boaTraps).toBe(0);
  expect(copyCalls).toBe(1);
  expect(direct[0]).toBe(WEBGL_CMD_OP.BUFFER_DATA);
  expect([...direct]).toEqual([...plain]);
});

it("copies Boa bufferSubData bytes with no proxy trap and identical bytes", () => {
  const bytes = new Uint8Array([9, 8, 7]);
  const proxy = new OpaqueBoaArray(bytes, 1, WEBGL_BOA_COPY_KIND.BYTES);
  bridge.copy = copyBoa;

  const direct = encode((ctx) => ctx.bufferSubData(34962, 4, proxy));
  const plain = encode((ctx) => ctx.bufferSubData(34962, 4, bytes));

  expect(boaTraps).toBe(0);
  expect(copyCalls).toBe(1);
  expect(direct[0]).toBe(WEBGL_CMD_OP.BUFFER_SUB_DATA);
  expect([...direct]).toEqual([...plain]);
});

it("copies a Boa Uint32Array uniform into the bridge with no proxy trap", () => {
  const uints = new Uint32Array([7, 8, 9, 10]);
  const proxy = new OpaqueBoaArray(viewOf(uints), 4, WEBGL_BOA_COPY_KIND.UINT32);
  bridge.copy = copyBoa;
  const ctx = context();

  ctx.uniform1uiv({}, proxy);

  expect(boaTraps).toBe(0);
  expect(copyCalls).toBe(1);
  expect(bridge.uniformUiv).toHaveLength(1);
  expect(bridge.uniformUiv[0].components).toBe(1);
  expect([...bridge.uniformUiv[0].values]).toEqual([7, 8, 9, 10]);
});

it("grows the command buffer once when the Boa copy reports it needs room", () => {
  const floats = new Float32Array([1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16]);
  const proxy = new OpaqueBoaArray(viewOf(floats), 4, WEBGL_BOA_COPY_KIND.FLOAT32);
  bridge.copy = copyBoa;
  copyFailures = 1;

  const direct = encode((ctx) => ctx.uniformMatrix4fv({}, false, proxy));
  const plain = encode((ctx) => ctx.uniformMatrix4fv({}, false, floats));

  expect(boaTraps).toBe(0);
  expect(copyCalls).toBe(2);
  expect([...direct]).toEqual([...plain]);
});

it("retries a Boa copy after the command buffer reallocates", () => {
  const fill = new Uint8Array(4030);
  const bytes = new Uint8Array(5000).map((_, index) => index & 0xff);
  const proxy = new OpaqueBoaArray(bytes, 1, WEBGL_BOA_COPY_KIND.BYTES);
  bridge.copy = copyBoa;
  copyFailures = 1;

  const direct = encode((ctx) => {
    ctx.bufferData(34962, fill, 0x88e4);
    ctx.bufferData(34963, proxy, 0x88e4);
  });
  const plain = encode((ctx) => {
    ctx.bufferData(34962, fill, 0x88e4);
    ctx.bufferData(34963, bytes, 0x88e4);
  });

  expect(boaTraps).toBe(0);
  expect(copyCalls).toBe(2);
  expect(direct.length).toBe(4039 + 9 + 5000);
  expect([...direct]).toEqual([...plain]);
});

it("falls back to the JavaScript path when the Boa copy rejects the value", () => {
  bridge.copy = copyBoa;
  const arrayLike = { length: 3, 0: 1, 1: 2, 2: 3 };

  const direct = encode((ctx) => ctx.uniform3fv({}, arrayLike));
  const plain = encode((ctx) => ctx.uniform3fv({}, new Float32Array([1, 2, 3])));

  expect(copyCalls).toBe(1);
  expect(direct[0]).toBe(WEBGL_CMD_OP.UNIFORM3FV);
  expect([...direct]).toEqual([...plain]);
});

it("writes readPixels bytes into a Boa proxy's backing store", () => {
  const store = new Uint8Array(8);
  const proxy = new BoaBuffer(store, "Uint8Array");
  unwrapTo(store, proxy);
  writeTo(store, proxy);
  bridge.readPixels = new Uint8Array([9, 8, 7, 6]);
  const ctx = context();

  ctx.readPixels(0, 0, 2, 2, 6408, 5121, proxy, 1);

  expect([...store]).toEqual([0, 9, 8, 7, 6, 0, 0, 0]);
});

it("writes getBufferSubData bytes into a Boa proxy's backing store", () => {
  const store = new Uint8Array(8);
  const proxy = new BoaBuffer(store, "Uint8Array");
  unwrapTo(store, proxy);
  writeTo(store, proxy);
  bridge.bufferSubData = new Uint8Array([5, 6, 7]);
  const ctx = context();
  const buffer = ctx.createBuffer();
  if (!buffer) throw new Error("buffer creation failed");
  ctx.bindBuffer(34962, buffer);
  ctx.bufferData(34962, new Uint8Array(8), 0x88e4);

  ctx.getBufferSubData(34962, 0, proxy, 2, 3);

  expect(bridge.bufferSubDataLengths).toEqual([3]);
  expect([...store]).toEqual([0, 0, 5, 6, 7, 0, 0, 0]);
});

it("does not throw when readPixels has no write bridge", () => {
  const store = new Uint8Array(4);
  const proxy = new BoaBuffer(store, "Uint8Array");
  unwrapTo(store, proxy);
  bridge.readPixels = new Uint8Array([1, 2, 3, 4]);
  const ctx = context();

  expect(() => ctx.readPixels(0, 0, 2, 2, 6408, 5121, proxy, 0)).not.toThrow();
  expect([...store]).toEqual([0, 0, 0, 0]);
});

const WEBGL2_ONLY_METHODS = [
  "texStorage2D",
  "texStorage3D",
  "createVertexArray",
  "bindVertexArray",
  "deleteVertexArray",
  "isVertexArray",
  "getIndexedParameter",
  "drawBuffers",
  "drawArraysInstanced",
  "drawElementsInstanced",
  "vertexAttribDivisor",
  "copyTexSubImage3D",
  "texImage3D",
  "createSampler",
  "createQuery",
  "fenceSync",
  "getBufferSubData",
  "copyBufferSubData",
  "drawRangeElements",
  "blitFramebuffer",
  "uniformBlockBinding",
  "getUniformBlockIndex",
  "getActiveUniforms",
  "vertexAttribIPointer",
  "uniform1ui",
  "uniformMatrix2x3fv",
  "getFragDataLocation",
] as const;

it("keeps the WebGL 2-only methods off a WebGL 1 context", () => {
  const gl1 = webgl1Context();
  const gl2 = context();

  expect(gl1).toBeInstanceOf(WebGLRenderingContext);
  expect(gl1).not.toBeInstanceOf(WebGL2RenderingContext);
  expect(gl2).toBeInstanceOf(WebGL2RenderingContext);
  expect(gl2).not.toBeInstanceOf(WebGLRenderingContext);

  for (const name of WEBGL2_ONLY_METHODS) {
    expect(name in gl1).toBe(false);
    expect(Reflect.get(gl1, name)).toBeUndefined();
    expect(typeof Reflect.get(gl2, name)).toBe("function");
  }

  // The methods both versions share stay reachable on both.
  expect(typeof gl1.drawArrays).toBe("function");
  expect(typeof gl2.drawArrays).toBe("function");
  expect(typeof gl1.getParameter).toBe("function");
  expect(typeof gl2.getParameter).toBe("function");
});

type VertexArrayObjectExtension = {
  createVertexArrayOES(): object | null;
  bindVertexArrayOES(array: unknown): void;
};

type InstancedArraysExtension = {
  drawArraysInstancedANGLE(mode: number, first: number, count: number, instances: number): void;
};

type DrawBuffersExtension = {
  drawBuffersWEBGL(buffers: ArrayLike<number>): void;
};

function extension<T>(gl: WebGLRenderingContext, name: string): T {
  const ext = gl.getExtension(name);
  if (ext === null) throw new Error(`missing ${name}`);
  return ext as T;
}

// The context classes install their constants at runtime, so the class type does not declare them.
function constant(gl: WebGLRenderingContext | WebGL2RenderingContext, name: string): number {
  const value = Reflect.get(gl, name);
  if (typeof value !== "number") throw new Error(`missing ${name}`);
  return value;
}

it("runs the WebGL 1 vertex array and instancing extensions", () => {
  const gl1 = webgl1Context();
  const vaoExt = extension<VertexArrayObjectExtension>(gl1, "OES_vertex_array_object");
  const instancedExt = extension<InstancedArraysExtension>(gl1, "ANGLE_instanced_arrays");
  const drawBuffersExt = extension<DrawBuffersExtension>(gl1, "WEBGL_draw_buffers");

  const vao = vaoExt.createVertexArrayOES();
  expect(vao).not.toBeNull();
  vaoExt.bindVertexArrayOES(vao);
  gl1.flush();
  expect(bridge.execs).toHaveLength(1);
  expect(bridge.execs[0][0]).toBe(WEBGL_CMD_OP.BIND_VERTEX_ARRAY);

  bridge.execs.length = 0;
  instancedExt.drawArraysInstancedANGLE(4, 0, 3, 2);
  gl1.flush();
  expect(bridge.execs).toHaveLength(1);
  expect(bridge.execs[0][0]).toBe(WEBGL_CMD_OP.DRAW_ARRAYS_INSTANCED);

  const framebuffer = gl1.createFramebuffer();
  if (!framebuffer) throw new Error("framebuffer creation failed");
  gl1.bindFramebuffer(constant(gl1, "FRAMEBUFFER"), framebuffer);
  gl1.flush();
  bridge.execs.length = 0;
  drawBuffersExt.drawBuffersWEBGL([0x8ce0]);
  gl1.flush();
  expect(bridge.execs).toHaveLength(1);
  expect(bridge.execs[0][0]).toBe(WEBGL_CMD_OP.DRAW_BUFFERS);
});

it("answers the float color buffer extensions per WebGL version", () => {
  const gl1 = webgl1Context();
  const gl2 = context();

  const colorBufferFloat = gl1.getExtension("WEBGL_color_buffer_float") as Record<
    string,
    number
  > | null;
  if (!colorBufferFloat) throw new Error("missing WEBGL_color_buffer_float");
  expect(colorBufferFloat.RGBA32F_EXT).toBe(0x8814);
  expect(colorBufferFloat.RGB32F_EXT).toBe(0x8815);
  expect(colorBufferFloat.FRAMEBUFFER_ATTACHMENT_COMPONENT_TYPE_EXT).toBe(0x8211);
  expect(colorBufferFloat.UNSIGNED_NORMALIZED_EXT).toBe(0x8c17);

  // WebGL 2 keeps only the EXT_color_buffer_float spelling of the same capability.
  expect(gl2.getExtension("WEBGL_color_buffer_float")).toBeNull();
  expect(gl2.getExtension("EXT_color_buffer_float")).not.toBeNull();
  expect(gl1.getSupportedExtensions()).toContain("WEBGL_color_buffer_float");
  expect(gl2.getSupportedExtensions()).not.toContain("WEBGL_color_buffer_float");

  expect(gl1.getExtension("EXT_float_blend")).not.toBeNull();
  expect(gl2.getExtension("EXT_float_blend")).not.toBeNull();
});

it("reports fresh clear, blend and depth-range state from getParameter", () => {
  const gl1 = webgl1Context();
  const gl2 = context();
  const colorClear = constant(gl1, "COLOR_CLEAR_VALUE");
  const blendColor = constant(gl1, "BLEND_COLOR");
  const depthRange = constant(gl1, "DEPTH_RANGE");

  expect(gl1.getParameter(colorClear)).toEqual(new Float32Array([0, 0, 0, 0]));
  expect(gl1.getParameter(blendColor)).toEqual(new Float32Array([0, 0, 0, 0]));
  expect(gl1.getParameter(depthRange)).toEqual(new Float32Array([0, 1]));
  expect(gl2.getParameter(constant(gl2, "COLOR_CLEAR_VALUE"))).toEqual(
    new Float32Array([0, 0, 0, 0]),
  );

  gl1.clearColor(0.25, 0.5, 0.75, 1);
  gl1.blendColor(0.5, 0.25, 0.125, 0.75);
  gl1.depthRange(0.25, 0.5);
  expect(gl1.getParameter(colorClear)).toEqual(new Float32Array([0.25, 0.5, 0.75, 1]));
  expect(gl1.getParameter(blendColor)).toEqual(new Float32Array([0.5, 0.25, 0.125, 0.75]));
  expect(gl1.getParameter(depthRange)).toEqual(new Float32Array([0.25, 0.5]));
});

it("copies a framebuffer region into a 3D texture through the bridge", () => {
  const gl2 = context();

  gl2.copyTexSubImage3D(0x806f, 1, 2, 3, 4, 5, 6, 7, 8);

  expect(bridge.copyTexSubImage3D).toEqual([[0x806f, 1, 2, 3, 4, 5, 6, 7, 8]]);
});

it("forwards uniform block reflection queries to the bridge", () => {
  const gl2 = context();
  const program = createLinkedProgram(gl2);
  const offset = constant(gl2, "UNIFORM_OFFSET");
  const blockIndex = constant(gl2, "UNIFORM_BLOCK_INDEX");
  const arrayStride = constant(gl2, "UNIFORM_ARRAY_STRIDE");
  const matrixStride = constant(gl2, "UNIFORM_MATRIX_STRIDE");
  const rowMajor = constant(gl2, "UNIFORM_IS_ROW_MAJOR");

  bridge.getActiveUniforms = (_nodeId, _program, indices, pname) =>
    Array.from(indices, () => (pname === rowMajor ? false : -1));
  expect(gl2.getActiveUniforms(program, [0, 1], offset)).toEqual([-1, -1]);
  expect(gl2.getActiveUniforms(program, [0, 1], blockIndex)).toEqual([-1, -1]);
  expect(gl2.getActiveUniforms(program, [0, 1], arrayStride)).toEqual([-1, -1]);
  expect(gl2.getActiveUniforms(program, [0, 1], matrixStride)).toEqual([-1, -1]);
  expect(gl2.getActiveUniforms(program, [0, 1], rowMajor)).toEqual([false, false]);

  const activeUniforms = constant(gl2, "UNIFORM_BLOCK_ACTIVE_UNIFORMS");
  const dataSize = constant(gl2, "UNIFORM_BLOCK_DATA_SIZE");
  const binding = constant(gl2, "UNIFORM_BLOCK_BINDING");
  const indices = constant(gl2, "UNIFORM_BLOCK_ACTIVE_UNIFORM_INDICES");
  const vertexShader = constant(gl2, "UNIFORM_BLOCK_REFERENCED_BY_VERTEX_SHADER");
  const fragmentShader = constant(gl2, "UNIFORM_BLOCK_REFERENCED_BY_FRAGMENT_SHADER");

  const expected = new Map<number, unknown>([
    [activeUniforms, 0],
    [dataSize, 0],
    [binding, 0],
    [indices, new Uint32Array(0)],
    [vertexShader, true],
    [fragmentShader, true],
  ]);
  bridge.getActiveUniformBlockParameter = (_nodeId, _program, _index, pname) =>
    expected.get(pname) ?? null;
  for (const [pname, value] of expected) {
    expect(gl2.getActiveUniformBlockParameter(program, 0, pname)).toEqual(value);
  }
});

it("registers a live context with the Boa fast path and answers its callbacks", () => {
  const ctx = context();
  const binding = bridge.binding;
  if (!binding) throw new Error("webglBindFastPath was not called");
  expect(binding.gl).toBe(ctx);
  expect(binding.nodeId).toBe(1);

  ctx.enable(3042);
  expect(bridge.execs).toHaveLength(0);
  binding.flush();
  expect(bridge.execs).toHaveLength(1);
  expect(bridge.execs[0][0]).toBe(WEBGL_CMD_OP.ENABLE);

  const program = createLinkedProgram(ctx);
  const location = ctx.getUniformLocation(program, "u");
  expect(binding.extractHandle(location)).toBe((1 << 28) | 0);
  expect(binding.extractHandle({})).toBe(-2);
  expect(binding.extractHandle(null)).toBe(-1);
  expect(binding.extractHandle(undefined)).toBe(-1);

  vi.useFakeTimers();
  try {
    binding.markDrawn();
    binding.markDrawn();
    expect(bridge.presents).toBe(0);
    vi.advanceTimersByTime(1000);
    expect(bridge.presents).toBe(1);
  } finally {
    vi.useRealTimers();
  }
});

it("encodes every wrapper kind the fast path binds", () => {
  const ctx = context();
  const binding = bridge.binding;
  if (!binding) throw new Error("webglBindFastPath was not called");

  const program = ctx.createProgram();
  const buffer = ctx.createBuffer();
  const texture = ctx.createTexture();
  const vao = ctx.createVertexArray();
  if (!program || !buffer || !texture || !vao) throw new Error("object creation failed");

  const [programId, bufferId, textureId, vaoId] = bridge.createIds;
  expect(binding.extractHandle(program)).toBe((2 << 28) | programId);
  expect(binding.extractHandle(buffer)).toBe((3 << 28) | bufferId);
  expect(binding.extractHandle(texture)).toBe((4 << 28) | textureId);
  expect(binding.extractHandle(vao)).toBe((5 << 28) | vaoId);
});

it("answers binding queries from Rust when the fast path changed them", () => {
  const ctx = context();
  const program = ctx.createProgram();
  const other = ctx.createProgram();
  const buffer = ctx.createBuffer();
  const elementBuffer = ctx.createBuffer();
  const texture = ctx.createTexture();
  const cube = ctx.createTexture();
  const vao = ctx.createVertexArray();
  if (!program || !other || !buffer || !elementBuffer || !texture || !cube || !vao) {
    throw new Error("object creation failed");
  }
  const [, otherId, bufferId, elementBufferId, textureId, cubeId, vaoId] = bridge.createIds;

  const currentProgram = constant(ctx, "CURRENT_PROGRAM");
  const arrayBuffer = constant(ctx, "ARRAY_BUFFER_BINDING");
  const elementArrayBuffer = constant(ctx, "ELEMENT_ARRAY_BUFFER_BINDING");
  const activeTexture = constant(ctx, "ACTIVE_TEXTURE");
  const texture2d = constant(ctx, "TEXTURE_BINDING_2D");
  const textureCube = constant(ctx, "TEXTURE_BINDING_CUBE_MAP");
  const vertexArray = constant(ctx, "VERTEX_ARRAY_BINDING");
  const texture0 = constant(ctx, "TEXTURE0");

  // State the shim never saw: only Rust applied these bindings.
  bridge.bindings.set(currentProgram, otherId);
  bridge.bindings.set(arrayBuffer, bufferId);
  bridge.bindings.set(elementArrayBuffer, elementBufferId);
  bridge.bindings.set(activeTexture, texture0 + 2);
  bridge.bindings.set(texture2d, textureId);
  bridge.bindings.set(textureCube, cubeId);
  bridge.bindings.set(vertexArray, vaoId);

  expect(ctx.getParameter(currentProgram)).toBe(other);
  expect(ctx.getParameter(currentProgram)).not.toBe(program);
  expect(ctx.getParameter(arrayBuffer)).toBe(buffer);
  expect(ctx.getParameter(elementArrayBuffer)).toBe(elementBuffer);
  expect(ctx.getParameter(activeTexture)).toBe(texture0 + 2);
  expect(ctx.getParameter(texture2d)).toBe(texture);
  expect(ctx.getParameter(textureCube)).toBe(cube);
  expect(ctx.getParameter(vertexArray)).toBe(vao);

  // A deleted wrapper no longer maps from its stale GL name.
  ctx.deleteProgram(other);
  expect(bridge.bindings.get(currentProgram)).toBe(otherId);
  expect(ctx.getParameter(currentProgram)).toBeNull();
});

it("answers vertex attribute queries from Rust when the fast path changed them", () => {
  const ctx = context();
  const buffer = ctx.createBuffer();
  if (!buffer) throw new Error("buffer creation failed");
  const bufferId = bridge.createIds[0];

  const bufferBinding = constant(ctx, "VERTEX_ATTRIB_ARRAY_BUFFER_BINDING");
  const current = constant(ctx, "CURRENT_VERTEX_ATTRIB");
  const size = constant(ctx, "VERTEX_ATTRIB_ARRAY_SIZE");
  const normalized = constant(ctx, "VERTEX_ATTRIB_ARRAY_NORMALIZED");

  bridge.getVertexAttrib = (_nodeId, _index, pname) => {
    if (pname === bufferBinding) return bufferId;
    if (pname === current) return new Float32Array([0.25, 0.5, 0.75, 1]);
    if (pname === size) return 3;
    if (pname === normalized) return true;
    return null;
  };

  // The binding maps Rust's GL name back to the live wrapper, not the stale shadow.
  expect(ctx.getVertexAttrib(0, bufferBinding)).toBe(buffer);
  expect(ctx.getVertexAttrib(0, current)).toEqual(new Float32Array([0.25, 0.5, 0.75, 1]));
  expect(ctx.getVertexAttrib(0, size)).toBe(3);
  expect(ctx.getVertexAttrib(0, normalized)).toBe(true);
});

it("maps a missing or stale vertex attribute buffer binding to null", () => {
  const ctx = context();
  const bufferBinding = constant(ctx, "VERTEX_ATTRIB_ARRAY_BUFFER_BINDING");

  bridge.getVertexAttrib = () => 0;
  expect(ctx.getVertexAttrib(0, bufferBinding)).toBeNull();

  bridge.getVertexAttrib = () => 99;
  expect(ctx.getVertexAttrib(0, bufferBinding)).toBeNull();
});

it("wraps a plain current vertex attribute list as Float32Array", () => {
  const ctx = context();
  const current = constant(ctx, "CURRENT_VERTEX_ATTRIB");
  bridge.getVertexAttrib = () => [1, 2, 3, 4];

  const value = ctx.getVertexAttrib(0, current);
  expect(value).toBeInstanceOf(Float32Array);
  expect(value).toEqual(new Float32Array([1, 2, 3, 4]));
});

it("answers vertex attribute offsets from Rust", () => {
  const ctx = context();
  const pointer = constant(ctx, "VERTEX_ATTRIB_ARRAY_POINTER");
  bridge.getVertexAttribOffset = (_nodeId, index, pname) => (pname === pointer ? index * 4 : 0);

  expect(ctx.getVertexAttribOffset(2, pointer)).toBe(8);
  expect(ctx.getVertexAttribOffset(0, pointer)).toBe(0);
});

it("queues vertexAttribPointer calls without flushing the bridge", () => {
  const ctx = context();
  const buffer = ctx.createBuffer();
  if (!buffer) throw new Error("buffer creation failed");
  ctx.bindBuffer(constant(ctx, "ARRAY_BUFFER"), buffer);
  const type = constant(ctx, "FLOAT");

  for (let index = 0; index < 50; index += 1) {
    ctx.vertexAttribPointer(index % 16, 3, type, false, 0, 0);
  }
  expect(bridge.execs).toHaveLength(0);

  // Without a Rust readback the shadow binding still answers the attribute query.
  expect(ctx.getVertexAttrib(0, constant(ctx, "VERTEX_ATTRIB_ARRAY_BUFFER_BINDING"))).toBe(buffer);
  expect(bridge.execs).toHaveLength(0);

  ctx.drawArrays(constant(ctx, "TRIANGLES"), 0, 3);
  expect(bridge.execs).toHaveLength(0);
  ctx.flush();
  expect(bridge.execs).toHaveLength(1);
});

it("reads uniform values from Rust for a live program and location", () => {
  const ctx = context();
  const program = createLinkedProgram(ctx);
  const location = ctx.getUniformLocation(program, "u");
  if (!location) throw new Error("uniform setup failed");
  const programId = bridge.createIds[0];

  bridge.getUniform = (_nodeId, prog, loc) => {
    if (prog !== programId || loc !== 0) return null;
    return new Float32Array([1, 2, 3, 4]);
  };
  expect(ctx.getUniform(program, location)).toEqual(new Float32Array([1, 2, 3, 4]));

  bridge.getUniform = () => new Int32Array([1, 0, 1, 0]);
  expect(ctx.getUniform(program, location)).toEqual(new Int32Array([1, 0, 1, 0]));
});

it("returns null for a uniform read on a foreign program or location", () => {
  const ctx = context();
  const program = createLinkedProgram(ctx);
  const location = ctx.getUniformLocation(program, "u");
  if (!location) throw new Error("uniform setup failed");

  let calls = 0;
  bridge.getUniform = () => {
    calls += 1;
    return new Float32Array([1, 2, 3, 4]);
  };

  expect(ctx.getUniform({}, location)).toBeNull();
  expect(ctx.getUniform(program, {})).toBeNull();
  expect(calls).toBe(0);
});

it("falls back to the shadow attribute state without a Rust query", () => {
  const ctx = context();
  const size = constant(ctx, "VERTEX_ATTRIB_ARRAY_SIZE");
  const pointer = constant(ctx, "VERTEX_ATTRIB_ARRAY_POINTER");
  const current = constant(ctx, "CURRENT_VERTEX_ATTRIB");

  expect(ctx.getVertexAttrib(0, size)).toBe(4);
  expect(ctx.getVertexAttrib(0, current)).toEqual(new Float32Array([0, 0, 0, 1]));
  expect(ctx.getVertexAttribOffset(0, pointer)).toBe(0);
  expect(ctx.getUniform({}, {})).toBeNull();
});

it("ignores out-of-range vertex attribute indexes without allocating shadow state", () => {
  const ctx = context();
  const current = constant(ctx, "CURRENT_VERTEX_ATTRIB");
  const type = constant(ctx, "FLOAT");

  expect(() => ctx.vertexAttrib4f(1e9, 0, 0, 0, 1)).not.toThrow();
  expect(() => ctx.vertexAttrib4f(-1, 0, 0, 0, 1)).not.toThrow();
  expect(() => ctx.vertexAttribPointer(1e9, 4, type, false, 0, 0)).not.toThrow();
  // The out-of-range commands still reach Rust, which latches INVALID_VALUE there.
  ctx.flush();
  expect(bridge.execs).toHaveLength(1);

  // Negative control: index 15 is the last valid attribute and keeps its shadow record.
  ctx.vertexAttrib4f(15, 1, 2, 3, 4);
  expect(ctx.getVertexAttrib(15, current)).toEqual(new Float32Array([1, 2, 3, 4]));
  expect(ctx.getVertexAttrib(0, current)).toEqual(new Float32Array([0, 0, 0, 1]));
  // 16 is the first invalid index: it never grows the shadow array either.
  expect(ctx.getVertexAttrib(16, current)).toBeNull();
  expect(ctx.getVertexAttrib(1e9, current)).toBeNull();
});

// A canvas host that records the context events the shim dispatches at it.
function canvasWithEvents(id: number): {
  canvas: { _id: number; width: number; height: number; dispatchEvent: (e: unknown) => boolean };
  events: string[];
} {
  const events: string[] = [];
  return {
    events,
    canvas: {
      _id: id,
      width: 4,
      height: 4,
      dispatchEvent: (event: unknown) => {
        events.push((event as { type: string }).type);
        return true;
      },
    },
  };
}

it("reports a lost context when webglExec says Rust dropped it", async () => {
  const { canvas, events } = canvasWithEvents(7);
  const ctx = makeWebGLContext(canvas, "webgl2", {});
  if (!(ctx instanceof WebGL2RenderingContext)) throw new Error("context creation failed");

  bridge.execRc = -3;
  ctx.drawArrays(constant(ctx, "TRIANGLES"), 0, 3);
  ctx.flush();

  expect(events).toEqual([]);
  expect(ctx.isContextLost()).toBe(true);
  expect(ctx.getError()).toBe(constant(ctx, "CONTEXT_LOST_WEBGL"));
  expect(ctx.getError()).toBe(constant(ctx, "NO_ERROR"));
  await new Promise((resolve) => setTimeout(resolve, 0));
  expect(events).toEqual(["webglcontextlost"]);
});

it("reports a lost context when webglPresent says Rust dropped it", async () => {
  const { canvas, events } = canvasWithEvents(8);
  const ctx = makeWebGLContext(canvas, "webgl2", {});
  if (!(ctx instanceof WebGL2RenderingContext)) throw new Error("context creation failed");

  bridge.presentRc = -3;
  ctx.__ksPresent();

  expect(events).toEqual([]);
  expect(ctx.isContextLost()).toBe(true);
  expect(ctx.getError()).toBe(constant(ctx, "CONTEXT_LOST_WEBGL"));
  expect(ctx.getError()).toBe(constant(ctx, "NO_ERROR"));
  await new Promise((resolve) => setTimeout(resolve, 0));
  expect(events).toEqual(["webglcontextlost"]);
});

it("stays lost when Rust has no context left to restore", () => {
  vi.useFakeTimers();
  bridge.canRestore = false;
  try {
    const events: string[] = [];
    const canvas = {
      _id: 9,
      width: 4,
      height: 4,
      dispatchEvent(event: Event): boolean {
        events.push(event.type);
        event.preventDefault();
        return true;
      },
    };
    const ctx = makeWebGLContext(canvas, "webgl", {});
    if (!ctx) throw new Error("context creation failed");
    ctx.forceContextLoss();
    vi.advanceTimersByTime(0);
    ctx.restoreContext();
    vi.advanceTimersByTime(0);
    expect(ctx.isContextLost()).toBe(true);
    expect(events).toEqual(["webglcontextlost"]);
  } finally {
    bridge.canRestore = true;
    vi.useRealTimers();
  }
});

it("copies no more elements than a uniform can hold from a page-supplied length", () => {
  const longest = 144 * 1024;
  expect(elementCount(longest)).toBe(longest);
  expect(elementCount(2 ** 28)).toBeLessThan(longest + 144);
  expect(elementCount(Infinity)).toBeLessThan(longest + 144);
  for (const size of [2, 3, 4, 6, 8, 9, 12, 16]) {
    expect(elementCount(size * 1_000_000) % size).toBe(0);
    expect(elementCount(size * 1_000_000 + 1) % size).toBe(1);
  }
  for (const length of [-1, 0, NaN, 0.5]) expect(elementCount(length)).toBe(0);
});

it("evicts a deleted buffer and texture from live tracking", () => {
  const ctx = context();
  const buffer = ctx.createBuffer();
  const texture = ctx.createTexture();
  if (!buffer || !texture) throw new Error("object creation failed");
  ctx.bindBuffer(constant(ctx, "ARRAY_BUFFER"), buffer);
  ctx.bindTexture(constant(ctx, "TEXTURE_2D"), texture);
  expect(ctx.isBuffer(buffer)).toBe(true);
  expect(ctx.isTexture(texture)).toBe(true);

  ctx.deleteBuffer(buffer);
  ctx.deleteTexture(texture);

  expect(ctx.isBuffer(buffer)).toBe(false);
  expect(ctx.isTexture(texture)).toBe(false);
});

it("returns the attached texture or renderbuffer for FRAMEBUFFER_ATTACHMENT_OBJECT_NAME", () => {
  const ctx = context();
  const texture = ctx.createTexture();
  const renderbuffer = ctx.createRenderbuffer();
  if (!texture || !renderbuffer) throw new Error("object creation failed");
  const [textureName, renderbufferName] = bridge.createIds;
  const target = constant(ctx, "FRAMEBUFFER");
  const attachment = constant(ctx, "COLOR_ATTACHMENT0");
  const pname = constant(ctx, "FRAMEBUFFER_ATTACHMENT_OBJECT_NAME");
  const read = () => ctx.getFramebufferAttachmentParameter(target, attachment, pname);

  bridge.attachment = { name: textureName, type: constant(ctx, "TEXTURE") };
  expect(read()).toBe(texture);

  bridge.attachment = { name: renderbufferName, type: constant(ctx, "RENDERBUFFER") };
  expect(read()).toBe(renderbuffer);

  // Negative control: an unattached slot reports handle 0, which is null, never a wrapper.
  bridge.attachment = { name: 0, type: constant(ctx, "TEXTURE") };
  expect(read()).toBeNull();
});

it("uploads an ImageBitmap's pixels through texImage2D instead of dropping them", () => {
  const gl = context();
  const texture2d = constant(gl, "TEXTURE_2D");
  const rgba = constant(gl, "RGBA");
  const unsignedByte = constant(gl, "UNSIGNED_BYTE");
  const bitmap = {
    width: 2,
    height: 2,
    close() {},
    get [Symbol.toStringTag](): string {
      return "ImageBitmap";
    },
  };
  const drawn: unknown[] = [];
  const scratch = {
    _id: 91,
    width: 0,
    height: 0,
    getContext: () => ({
      drawImage: (source: unknown) => drawn.push(source),
      getImageData: (_x: number, _y: number, w: number, h: number) => {
        const data = new Uint8ClampedArray(w * h * 4);
        data.fill(200);
        return { width: w, height: h, data };
      },
    }),
  };
  const saved = Object.getOwnPropertyDescriptor(globalThis, "document");
  Reflect.set(globalThis, "document", {
    createElement: (tag: string) => (tag === "canvas" ? scratch : null),
  });
  try {
    gl.texImage2D(texture2d, 0, rgba, rgba, unsignedByte, bitmap);
    gl.flush();
  } finally {
    if (saved) Object.defineProperty(globalThis, "document", saved);
    else Reflect.deleteProperty(globalThis, "document");
  }

  expect(drawn).toEqual([bitmap]);
  expect(bridge.execs).toHaveLength(1);
  const bytes = bridge.execs[0];
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  expect(bytes[0]).toBe(WEBGL_CMD_OP.TEX_IMAGE_2D);
  expect(view.getInt32(13, true)).toBe(2);
  expect(view.getInt32(17, true)).toBe(2);
  expect(bytes[29]).toBe(1);
  expect(view.getUint32(30, true)).toBe(16);
  expect([...bytes.subarray(34)]).toEqual(new Array(16).fill(200));
});

it("rejects a plain {width, height, close} object as a TexImageSource", () => {
  const gl = context();
  expect(() => {
    gl.texImage2D(
      constant(gl, "TEXTURE_2D"),
      0,
      constant(gl, "RGBA"),
      constant(gl, "RGBA"),
      constant(gl, "UNSIGNED_BYTE"),
      { width: 2, height: 2, close() {} },
    );
  }).toThrow(TypeError);
  gl.flush();
  expect(bridge.execs).toHaveLength(0);
});

it("matches extension names case-insensitively and scopes them by WebGL version", () => {
  const gl1 = webgl1Context();
  const gl2 = context();

  const half = gl1.getExtension("oes_texture_half_float") as Record<string, number> | null;
  if (!half) throw new Error("missing OES_texture_half_float");
  expect(half.HALF_FLOAT_OES).toBe(0x8d61);
  expect(gl1.getExtension("OES_texture_half_float")).toBe(half);
  expect(gl2.getExtension("oes_texture_half_float")).toBeNull();

  expect(gl1.getExtension("EXT_color_buffer_float")).toBeNull();
  expect(gl2.getExtension("EXT_color_buffer_float")).not.toBeNull();

  // WebGL 2 promotes these to core, so it must not advertise or return them.
  for (const name of [
    "OES_vertex_array_object",
    "ANGLE_instanced_arrays",
    "WEBGL_draw_buffers",
    "OES_element_index_uint",
    "EXT_sRGB",
    "WEBGL_depth_texture",
  ]) {
    expect(gl1.getExtension(name)).not.toBeNull();
    expect(gl2.getExtension(name)).toBeNull();
    expect(gl1.getSupportedExtensions()).toContain(name);
    expect(gl2.getSupportedExtensions()).not.toContain(name);
  }
  // Canonical mixed-case names survive the case-insensitive lookup.
  expect(gl1.getSupportedExtensions()).toContain("OES_vertex_array_object");
});

it("enables each supported extension once through the bridge", () => {
  const gl2 = context();
  expect(gl2.getExtension("OES_texture_float_linear")).not.toBeNull();
  expect(bridge.enableExtensionCalls).toEqual([[1, "oes_texture_float_linear"]]);

  expect(gl2.getExtension("oes_texture_float_linear")).not.toBeNull();
  expect(bridge.enableExtensionCalls).toHaveLength(1);

  expect(gl2.getExtension("OES_texture_float")).toBeNull();
  expect(gl2.getExtension("NOT_A_WEBGL_EXTENSION")).toBeNull();
  expect(bridge.enableExtensionCalls).toHaveLength(1);

  const gl1 = webgl1Context();
  expect(gl1.getExtension("OES_texture_float_linear")).not.toBeNull();
  expect(bridge.enableExtensionCalls).toEqual([
    [1, "oes_texture_float_linear"],
    [2, "oes_texture_float_linear"],
  ]);
});

it("flushes finish() and the read hook without ending the frame", () => {
  const ctx = context();
  const blend = constant(ctx, "BLEND");

  ctx.enable(blend);
  ctx.finish();
  expect(bridge.execs).toHaveLength(1);
  expect(bridge.presents).toBe(0);
  expect(bridge.endFrames).toBe(0);

  // Negative control: the frame boundary still presents and ends the frame.
  ctx.__ksPresent();
  expect(bridge.presents).toBe(1);
  expect(bridge.endFrames).toBe(1);

  ctx.disable(blend);
  bridge.execs.length = 0;
  ctx.__ksFlushForRead();
  expect(bridge.execs).toHaveLength(1);
  // The read hook republishes the live drawing buffer without ending the frame.
  expect(bridge.presents).toBe(2);
  expect(bridge.endFrames).toBe(1);
});

it("reports SHADER_TYPE and ATTACHED_SHADERS as integer enums", () => {
  const ctx = context();
  const vertexShader = constant(ctx, "VERTEX_SHADER");
  const fragmentShader = constant(ctx, "FRAGMENT_SHADER");
  const shaderType = constant(ctx, "SHADER_TYPE");
  const attachedShaders = constant(ctx, "ATTACHED_SHADERS");
  const vs = ctx.createShader(vertexShader);
  const fs = ctx.createShader(fragmentShader);
  const program = ctx.createProgram();
  if (!vs || !fs || !program) throw new Error("object creation failed");

  const reportedVs = ctx.getShaderParameter(vs, shaderType);
  expect(reportedVs).toBe(vertexShader);
  expect(typeof reportedVs).toBe("number");
  expect(ctx.getShaderParameter(fs, shaderType)).toBe(fragmentShader);
  expect(ctx.getProgramParameter(program, attachedShaders)).toBe(0);
  ctx.attachShader(program, vs);
  expect(ctx.getProgramParameter(program, attachedShaders)).toBe(1);
  ctx.attachShader(program, fs);
  expect(ctx.getProgramParameter(program, attachedShaders)).toBe(2);
  ctx.detachShader(program, vs);
  expect(ctx.getProgramParameter(program, attachedShaders)).toBe(1);

  // Negative control: status queries still return booleans, not integers.
  expect(ctx.getShaderParameter(vs, constant(ctx, "COMPILE_STATUS"))).toBe(false);
  expect(ctx.getProgramParameter(program, constant(ctx, "LINK_STATUS"))).toBe(false);
});

it("preserves float getTexParameter values and returns boolean immutable format", () => {
  const gl = context();
  const texture2d = constant(gl, "TEXTURE_2D");
  const minLod = constant(gl, "TEXTURE_MIN_LOD");
  const immutableFormat = constant(gl, "TEXTURE_IMMUTABLE_FORMAT");
  const immutableLevels = constant(gl, "TEXTURE_IMMUTABLE_LEVELS");
  const seen: number[][] = [];
  let reply = -1000.5;
  bridge.getTexParameter = (_nodeId, target, pname) => {
    seen.push([target, pname]);
    return reply;
  };

  // Fractional LOD values must not be truncated with `| 0`.
  expect(gl.getTexParameter(texture2d, minLod)).toBe(-1000.5);

  // `TEXTURE_IMMUTABLE_FORMAT` maps nonzero to boolean `true`.
  reply = 1;
  expect(gl.getTexParameter(texture2d, immutableFormat)).toBe(true);
  reply = 0;
  expect(gl.getTexParameter(texture2d, immutableFormat)).toBe(false);
  expect(gl.getTexParameter(texture2d, immutableLevels)).toBe(0);

  // Unsupported/unknown pnames reach the shim as NaN and must produce null.
  reply = Number.NaN;
  expect(gl.getTexParameter(texture2d, minLod)).toBeNull();
  expect(seen).toEqual([
    [texture2d, minLod],
    [texture2d, immutableFormat],
    [texture2d, immutableFormat],
    [texture2d, immutableLevels],
    [texture2d, minLod],
  ]);
});

it("keeps the WebGL drawing buffer when canvas.width or height is assigned its current value", () => {
  const attrs = new Map<string, string>();
  const savedGet = elementAttributes.get;
  const savedSet = elementAttributes.set;
  Reflect.set(elementAttributes, "get", (name: unknown) =>
    typeof name === "string" ? (attrs.get(name) ?? null) : null,
  );
  Reflect.set(elementAttributes, "set", (name: unknown, value: unknown) => {
    if (typeof name === "string") attrs.set(name, String(value));
  });
  try {
    const canvas = new HTMLCanvasElement(
      11,
      { nodeType: 1, nodeName: "CANVAS", localName: "canvas", nodeValue: "" },
      InternalElementCtorToken,
    );
    canvas.width = 4;
    canvas.height = 4;
    const ctx = makeWebGLContext(canvas, "webgl2", {});
    if (!ctx) throw new Error("context creation failed");
    Object.defineProperty(canvas, "__ksWebglCtx", { value: ctx, configurable: true });
    bridge.resizes.length = 0;

    canvas.width = canvas.width;
    canvas.height = canvas.height;
    expect(bridge.resizes).toEqual([]);

    // Negative control: a changed dimension resets the drawing buffer.
    canvas.width = 8;
    expect(bridge.resizes).toEqual([[11, 8, 4]]);
  } finally {
    Reflect.set(elementAttributes, "get", savedGet);
    Reflect.set(elementAttributes, "set", savedSet);
  }
});

it("rechecks the canvas size on sized calls and never misses a resize", () => {
  vi.useFakeTimers();
  const canvas = { _id: 21, width: 4, height: 4 };
  try {
    const ctx = makeWebGLContext(canvas, "webgl2", {});
    if (!(ctx instanceof WebGL2RenderingContext)) throw new Error("context creation failed");
    bridge.resizes.length = 0;

    ctx.drawArrays(4, 0, 3);
    expect(bridge.resizes).toEqual([[21, 4, 4]]);
    ctx.drawArrays(4, 0, 3);
    expect(bridge.resizes).toHaveLength(1);

    canvas.width = 8;
    ctx.drawArrays(4, 0, 3);
    expect(bridge.resizes.at(-1)).toEqual([21, 8, 4]);

    // Negative control: a state call does not read the canvas, but flush does before draining.
    canvas.height = 16;
    ctx.uniform1f({}, 1);
    expect(bridge.resizes).toHaveLength(2);
    ctx.flush();
    expect(bridge.resizes.at(-1)).toEqual([21, 8, 16]);

    canvas.width = 12;
    ctx.viewport(0, 0, 12, 16);
    expect(bridge.resizes.at(-1)).toEqual([21, 12, 16]);
  } finally {
    vi.clearAllTimers();
    vi.useRealTimers();
    getInternalState().pendingCanvasPushes.clear();
  }
});

it("encodes scalar uniform setters with the same bytes as typed-array vectors", () => {
  const scalar = encode((ctx) => {
    ctx.uniform1f({}, 1.5);
    ctx.uniform2f({}, 1, 2);
    ctx.uniform3f({}, 1, 2, 3);
    ctx.uniform4f({}, 1, 2, 3, 4);
    ctx.uniform1i({}, -1);
    ctx.uniform2i({}, 1, 2);
    ctx.uniform3i({}, 1, 2, 3);
    ctx.uniform4i({}, 1, 2, 3, 4);
  });
  const vectors = encode((ctx) => {
    ctx.uniform1fv({}, new Float32Array([1.5]));
    ctx.uniform2fv({}, new Float32Array([1, 2]));
    ctx.uniform3fv({}, new Float32Array([1, 2, 3]));
    ctx.uniform4fv({}, new Float32Array([1, 2, 3, 4]));
    ctx.uniform1iv({}, new Int32Array([-1]));
    ctx.uniform2iv({}, new Int32Array([1, 2]));
    ctx.uniform3iv({}, new Int32Array([1, 2, 3]));
    ctx.uniform4iv({}, new Int32Array([1, 2, 3, 4]));
  });
  expect([...scalar]).toEqual([...vectors]);
});

it("encodes plain-array uniform vectors like typed arrays", () => {
  const floats = new Float32Array([1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
  const matrix = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
  const plain = encode((ctx) => {
    ctx.uniform3fv({}, [...floats], 1, 3);
    ctx.uniformMatrix4fv({}, false, matrix);
    ctx.uniform1iv({}, [1, -2, 3]);
  });
  const typed = encode((ctx) => {
    ctx.uniform3fv({}, floats, 1, 3);
    ctx.uniformMatrix4fv({}, false, new Float32Array(matrix));
    ctx.uniform1iv({}, new Int32Array([1, -2, 3]));
  });
  expect([...plain]).toEqual([...typed]);
});

it("sends scalar uint uniforms through the bridge like typed-array vectors", () => {
  const ctx = context();
  ctx.uniform1ui({}, 3);
  ctx.uniform2ui({}, 1, 2);
  ctx.uniform3ui({}, 4, 5, 6);
  ctx.uniform4ui({}, 7, 8, 9, 10);
  expect(bridge.uniformUiv.map((entry) => [entry.components, [...entry.values]])).toEqual([
    [1, [3]],
    [2, [1, 2]],
    [3, [4, 5, 6]],
    [4, [7, 8, 9, 10]],
  ]);
});

it("keeps a 4.5 MiB texImage2D header and payload in one batch", () => {
  const ctx = context();
  const texture2d = constant(ctx, "TEXTURE_2D");
  const rgba = constant(ctx, "RGBA");
  const unsignedByte = constant(ctx, "UNSIGNED_BYTE");
  const texture = ctx.createTexture();
  if (!texture) throw new Error("texture creation failed");
  const textureId = bridge.createIds[0];
  const payload = new Uint8Array(4.5 * 1024 * 1024);
  payload[0] = 11;
  payload[payload.length - 1] = 22;

  ctx.bindTexture(texture2d, texture);
  ctx.texImage2D(texture2d, 0, rgba, 3, 2, 0, rgba, unsignedByte, payload);

  expect(bridge.execs).toHaveLength(1);
  const first = bridge.execs[0];
  const firstView = new DataView(first.buffer, first.byteOffset, first.byteLength);
  expect(first.length).toBe(9);
  expect(first[0]).toBe(WEBGL_CMD_OP.BIND_TEXTURE);
  expect(firstView.getUint32(1, true)).toBe(texture2d);
  expect(firstView.getUint32(5, true)).toBe(textureId);

  ctx.flush();
  expect(bridge.execs).toHaveLength(2);
  const second = bridge.execs[1];
  const secondView = new DataView(second.buffer, second.byteOffset, second.byteLength);
  expect(second.length).toBe(34 + payload.length);
  expect(second[0]).toBe(WEBGL_CMD_OP.TEX_IMAGE_2D);
  expect(secondView.getUint32(1, true)).toBe(texture2d);
  expect(secondView.getInt32(5, true)).toBe(0);
  expect(secondView.getUint32(9, true)).toBe(rgba);
  expect(secondView.getInt32(13, true)).toBe(3);
  expect(secondView.getInt32(17, true)).toBe(2);
  expect(secondView.getUint32(21, true)).toBe(rgba);
  expect(secondView.getUint32(25, true)).toBe(unsignedByte);
  expect(second[29]).toBe(1);
  expect(secondView.getUint32(30, true)).toBe(payload.length);
  expect(second[34]).toBe(11);
  expect(second[second.length - 1]).toBe(22);
});

it("reuses the backing buffer across repeated large uploads", () => {
  const buffers: Uint8Array["buffer"][] = [];
  const lengths: number[] = [];
  const cmd = new WebGlCmdBuf((bytes) => {
    buffers.push(bytes.buffer);
    lengths.push(bytes.length);
  });
  const payload = new Uint8Array(1280 * 720 * 4);

  for (let frame = 0; frame < 4; frame++) {
    cmd.texSubImage2D(3553, 0, 0, 0, 1280, 720, 6408, 5121, payload);
    cmd.flush();
  }

  expect(buffers).toHaveLength(4);
  expect(buffers.every((buffer) => buffer === buffers[0])).toBe(true);
  expect(lengths).toEqual(new Array(4).fill(37 + payload.length));
  expect(cmd.capacity).toBeGreaterThan(WEBGL_CMD_SHRINK_THRESHOLD);
  expect(cmd.capacity).toBeLessThanOrEqual(WEBGL_CMD_RETAIN_LIMIT);
});

it("shrinks a retained command buffer after consecutive small flushes", () => {
  const cmd = new WebGlCmdBuf(() => {});
  const payload = new Uint8Array(4.5 * 1024 * 1024);
  const smallFlush = () => {
    cmd.enable(1);
    cmd.flush();
  };

  cmd.texImage2D(3553, 0, 6408, 3, 2, 6408, 5121, payload);
  cmd.flush();
  const retained = cmd.capacity;
  expect(retained).toBeGreaterThan(WEBGL_CMD_SHRINK_THRESHOLD);
  expect(retained).toBeLessThanOrEqual(WEBGL_CMD_RETAIN_LIMIT);

  for (let i = 0; i < WEBGL_CMD_IDLE_SHRINK_FLUSHES - 1; i++) smallFlush();
  expect(cmd.capacity).toBe(retained);

  // Negative control: a large upload resets the idle count instead of shrinking.
  cmd.texImage2D(3553, 0, 6408, 3, 2, 6408, 5121, payload);
  cmd.flush();
  expect(cmd.capacity).toBe(retained);

  for (let i = 0; i < WEBGL_CMD_IDLE_SHRINK_FLUSHES - 1; i++) smallFlush();
  expect(cmd.capacity).toBe(retained);
  smallFlush();
  expect(cmd.capacity).toBe(WEBGL_CMD_INITIAL_BYTES);
});

it("shrinks an oversized upload buffer immediately on flush", () => {
  const lengths: number[] = [];
  const cmd = new WebGlCmdBuf((bytes) => lengths.push(bytes.length));
  const payload = new Uint8Array(9 * 1024 * 1024);

  cmd.texSubImage2D(3553, 0, 0, 0, 16, 16, 6408, 5121, payload);
  expect(cmd.capacity).toBeGreaterThan(WEBGL_CMD_RETAIN_LIMIT);
  cmd.flush();

  expect(lengths).toEqual([37 + payload.length]);
  expect(cmd.capacity).toBe(WEBGL_CMD_INITIAL_BYTES);
});

function encodedBytes(encode: (cmd: WebGlCmdBuf) => void): number[] {
  const out: number[] = [];
  const cmd = new WebGlCmdBuf((bytes) => out.push(...bytes));
  encode(cmd);
  cmd.flush();
  return out;
}

it("leaves no partial uniform command when a page array throws", () => {
  const values = [1, 2, 3, 4];
  Object.defineProperty(values, 2, {
    get: () => {
      throw new Error("page getter");
    },
  });
  const expected = encodedBytes((cmd) => cmd.enable(7));

  const floats = encodedBytes((cmd) => {
    expect(() => cmd.uniformFloatsFrom(WEBGL_CMD_OP.UNIFORM4FV, 5, -1, values, 0, 4)).toThrow(
      "page getter",
    );
    cmd.enable(7);
  });
  const ints = encodedBytes((cmd) => {
    expect(() => cmd.uniformIntsFrom(WEBGL_CMD_OP.UNIFORM4IV, 5, values, 0, 4)).toThrow(
      "page getter",
    );
    cmd.enable(7);
  });

  expect(floats).toEqual(expected);
  expect(ints).toEqual(expected);
});

it("keeps commands whole when a page array encodes another command while it is read", () => {
  const nested = (cmd: WebGlCmdBuf, run: () => void): number[] => {
    const values = [1, 2, 3, 4];
    Object.defineProperty(values, 1, {
      get: () => {
        run();
        cmd.flush();
        return 2;
      },
    });
    return values;
  };
  const { UNIFORM4FV, UNIFORM4IV } = WEBGL_CMD_OP;

  const floats = encodedBytes((cmd) => {
    const inner = () => cmd.uniformFloatsFrom(UNIFORM4FV, 6, -1, [9, 9, 9, 9], 0, 4);
    cmd.uniformFloatsFrom(UNIFORM4FV, 5, -1, nested(cmd, inner), 0, 4);
  });
  const ints = encodedBytes((cmd) => {
    const inner = () => cmd.uniformIntsFrom(UNIFORM4IV, 6, [9, 9, 9, 9], 0, 4);
    cmd.uniformIntsFrom(UNIFORM4IV, 5, nested(cmd, inner), 0, 4);
  });

  expect(floats).toEqual(
    encodedBytes((cmd) => {
      cmd.uniform4fv(6, [9, 9, 9, 9]);
      cmd.uniform4fv(5, [1, 2, 3, 4]);
    }),
  );
  expect(ints).toEqual(
    encodedBytes((cmd) => {
      cmd.uniform4iv(6, [9, 9, 9, 9]);
      cmd.uniform4iv(5, [1, 2, 3, 4]);
    }),
  );
});

it("declares as many uniform values as it writes when the length is not whole", () => {
  const { UNIFORM4FV, UNIFORM4IV } = WEBGL_CMD_OP;
  const values = [1, 2, 3, 4];

  const fractional = encodedBytes((cmd) => {
    cmd.uniformFloatsFrom(UNIFORM4FV, 5, -1, values, 0, 1.5);
    cmd.uniformIntsFrom(UNIFORM4IV, 5, values, 0, 1.5);
  });

  expect(fractional).toEqual(
    encodedBytes((cmd) => {
      cmd.uniform4fv(5, [1]);
      cmd.uniform4iv(5, [1]);
    }),
  );
});

it("uploads a Boa texture directly without proxy traps and flushes queued commands first", () => {
  const ctx = context();
  const texture2d = constant(ctx, "TEXTURE_2D");
  const rgba = constant(ctx, "RGBA");
  const unsignedByte = constant(ctx, "UNSIGNED_BYTE");
  const proxy = new OpaqueBoaArray(new Uint8Array(16), 1, WEBGL_BOA_COPY_KIND.BYTES);
  const calls: unknown[][] = [];
  bridge.texImage2DBoa = (...args) => {
    calls.push(args);
    return 1;
  };

  ctx.bindTexture(texture2d, null);
  ctx.texImage2D(texture2d, 0, rgba, 2, 2, 0, rgba, unsignedByte, proxy);

  expect(boaTraps).toBe(0);
  expect(bridge.execs).toHaveLength(1);
  expect(bridge.execs[0][0]).toBe(WEBGL_CMD_OP.BIND_TEXTURE);
  expect(calls).toHaveLength(1);
  expect(calls[0].slice(0, 8)).toEqual([1, texture2d, 0, rgba, 2, 2, rgba, unsignedByte]);
  expect(calls[0][8]).toBe(proxy);
  expect(calls[0][9]).toBe(0);

  ctx.flush();
  expect(bridge.execs).toHaveLength(1);
});

it("forwards a Boa sub-image upload directly and flushes queued commands first", () => {
  const ctx = context();
  const proxy = new OpaqueBoaArray(new Uint8Array(16), 1, WEBGL_BOA_COPY_KIND.BYTES);
  const calls: unknown[][] = [];
  bridge.texSubImage2DBoa = (...args) => {
    calls.push(args);
    return 1;
  };

  ctx.pixelStorei(37440, 1);
  ctx.texSubImage2D(3553, 0, 1, 2, 2, 2, 6408, 5121, proxy, 3);

  expect(boaTraps).toBe(0);
  expect(bridge.execs).toHaveLength(1);
  expect(bridge.execs[0][0]).toBe(WEBGL_CMD_OP.PIXEL_STOREI);
  expect(calls).toHaveLength(1);
  expect(calls[0].slice(0, 9)).toEqual([1, 3553, 0, 1, 2, 2, 2, 6408, 5121]);
  expect(calls[0][9]).toBe(proxy);
  expect(calls[0][10]).toBe(3);
});

it("reports a lost context when webglTexImage2DBoa says Rust dropped it", async () => {
  const { canvas, events } = canvasWithEvents(9);
  const ctx = makeWebGLContext(canvas, "webgl2", {});
  if (!(ctx instanceof WebGL2RenderingContext)) throw new Error("context creation failed");
  const proxy = new OpaqueBoaArray(new Uint8Array(16), 1, WEBGL_BOA_COPY_KIND.BYTES);
  bridge.texImage2DBoa = () => -3;

  ctx.texImage2D(3553, 0, 6408, 2, 2, 0, 6408, 5121, proxy);

  expect(events).toEqual([]);
  expect(ctx.isContextLost()).toBe(true);
  await new Promise((resolve) => setTimeout(resolve, 0));
  expect(events).toEqual(["webglcontextlost"]);
});

it("returns getImageData pixels as a view over the bridge buffer", () => {
  const bytes = new Uint8Array(4 * 4 * 4);
  for (let i = 0; i < bytes.length; i++) bytes[i] = i & 0xff;
  bridge.canvasPixels = bytes;
  const canvas = { _id: 41, width: 4, height: 4 };
  canvas2dCache.set(41, { deref: () => canvas });
  try {
    const ctx = makeCanvas2DContext(canvas);
    const image = ctx.getImageData(0, 0, 4, 4);
    expect(Reflect.get(image, "width")).toBe(4);
    expect(Reflect.get(image, "height")).toBe(4);
    const data: unknown = Reflect.get(image, "data");
    if (!(data instanceof Uint8ClampedArray)) throw new Error("missing image pixels");
    expect(data.buffer).toBe(bytes.buffer);
    expect(data.byteOffset).toBe(bytes.byteOffset);
    expect(data.byteLength).toBe(bytes.byteLength);
    expect([...data]).toEqual([...bytes]);
  } finally {
    canvas2dCache.delete(41);
  }
});

it("decodes a Blob through decodeImageBytes and releases the hidden canvas on close", async () => {
  const source = new Uint8Array([1, 2, 3, 4, 5, 6]);
  const packed = new Uint8Array(2 * 2 * 4 + 8);
  for (let i = 0; i < 16; i++) packed[i] = 200 + i;
  const view = new DataView(packed.buffer);
  view.setUint32(16, 2, true);
  view.setUint32(20, 2, true);
  const seen: Uint8Array[] = [];
  bridge.decodeImageBytes = (bytes) => {
    seen.push(bytes);
    return packed;
  };

  const bitmap = await createImageBitmap(new Blob([source]));
  expect(seen).toHaveLength(1);
  expect([...seen[0]]).toEqual([...source]);
  expect(bitmap.width).toBe(2);
  expect(bitmap.height).toBe(2);

  const captured: Uint8ClampedArray[] = [];
  const tempCanvas = {
    _id: 77,
    width: 0,
    height: 0,
    getContext: () => ({
      putImageData: (image: { data: Uint8ClampedArray }) => captured.push(image.data),
      __ksFlushForRead() {},
    }),
  };
  const saved = Object.getOwnPropertyDescriptor(globalThis, "document");
  Reflect.set(globalThis, "document", { createElement: () => tempCanvas });
  vi.useFakeTimers();
  const canvas = { _id: 78, width: 4, height: 4 };
  canvas2dCache.set(78, { deref: () => canvas });
  try {
    const ctx = makeCanvas2DContext(canvas);
    ctx.drawImage(bitmap, 0, 0);
    expect(captured).toHaveLength(1);
    expect([...captured[0]]).toEqual([...packed.subarray(0, 16)]);
    bitmap.close();
    expect(bridge.clearedCanvasIds).toContain(77);
  } finally {
    vi.clearAllTimers();
    vi.useRealTimers();
    getInternalState().pendingCanvasPushes.clear();
    canvas2dCache.delete(78);
    if (saved) Object.defineProperty(globalThis, "document", saved);
    else Reflect.deleteProperty(globalThis, "document");
  }
});

it("unwraps a Boa buffer part before constructing a Blob", async () => {
  const bytes = new Uint8Array([1, 2, 3, 4]);
  const proxy = new OpaqueBoaArray(bytes, 1, WEBGL_BOA_COPY_KIND.BYTES);
  bridge.unwrap = (value) => (value === proxy ? bytes : undefined);

  const file: KsFile = Reflect.construct(KsFile, [[proxy], "a.bin"]);
  const buffer = new Uint8Array(await file.arrayBuffer());

  expect([...buffer]).toEqual([1, 2, 3, 4]);
});

it("skips redundant GL state commands and still encodes distinct changes", () => {
  const ctx = context();
  const blend = constant(ctx, "BLEND");
  const depthTest = constant(ctx, "DEPTH_TEST");
  const cullFaceCap = constant(ctx, "CULL_FACE");
  const front = constant(ctx, "FRONT");
  const back = constant(ctx, "BACK");
  const cw = constant(ctx, "CW");
  const ccw = constant(ctx, "CCW");
  const never = constant(ctx, "NEVER");
  const less = constant(ctx, "LESS");
  const srcAlpha = constant(ctx, "SRC_ALPHA");
  const oneMinusSrcAlpha = constant(ctx, "ONE_MINUS_SRC_ALPHA");
  const one = constant(ctx, "ONE");
  const zero = constant(ctx, "ZERO");
  const funcAdd = constant(ctx, "FUNC_ADD");
  const funcSubtract = constant(ctx, "FUNC_SUBTRACT");
  const texture2d = constant(ctx, "TEXTURE_2D");
  const texture0 = constant(ctx, "TEXTURE0");
  const arrayBuffer = constant(ctx, "ARRAY_BUFFER");
  const unpackFlipY = constant(ctx, "UNPACK_FLIP_Y_WEBGL");

  const vao = ctx.createVertexArray();
  const buffer = ctx.createBuffer();
  const texture = ctx.createTexture();
  if (!vao || !buffer || !texture) throw new Error("object creation failed");

  const apply = (): void => {
    ctx.enable(depthTest);
    ctx.enable(blend);
    ctx.depthMask(false);
    ctx.depthFunc(never);
    ctx.cullFace(front);
    ctx.frontFace(cw);
    ctx.colorMask(false, true, false, true);
    ctx.blendFunc(srcAlpha, oneMinusSrcAlpha);
    ctx.blendEquation(funcSubtract);
    ctx.viewport(1, 2, 3, 4);
    ctx.scissor(1, 2, 3, 4);
    ctx.activeTexture(texture0 + 1);
    ctx.bindTexture(texture2d, texture);
    ctx.pixelStorei(unpackFlipY, 1);
    ctx.bindBuffer(arrayBuffer, buffer);
    ctx.bindVertexArray(vao);
  };

  bridge.execs.length = 0;
  apply();
  ctx.flush();
  expect(bridge.execs).toHaveLength(1);
  expect(bridge.execs[0].length).toBeGreaterThan(0);

  bridge.execs.length = 0;
  apply();
  ctx.flush();
  expect(bridge.execs).toHaveLength(0);

  // Distinct values on every tracked setter still reach Rust.
  bridge.execs.length = 0;
  ctx.disable(depthTest);
  ctx.enable(cullFaceCap);
  ctx.depthMask(true);
  ctx.depthFunc(less);
  ctx.cullFace(back);
  ctx.frontFace(ccw);
  ctx.colorMask(true, true, true, true);
  ctx.blendFunc(one, zero);
  ctx.blendFuncSeparate(one, one, one, zero);
  ctx.blendEquation(funcAdd);
  ctx.blendEquationSeparate(funcSubtract, funcAdd);
  ctx.viewport(2, 2, 3, 4);
  ctx.scissor(2, 2, 3, 4);
  ctx.activeTexture(texture0 + 2);
  ctx.bindTexture(texture2d, texture);
  ctx.pixelStorei(unpackFlipY, 0);
  ctx.bindBuffer(arrayBuffer, null);
  ctx.bindVertexArray(null);
  ctx.flush();
  expect(bridge.execs).toHaveLength(1);
  expect(bridge.execs[0][0]).toBe(WEBGL_CMD_OP.DISABLE);

  // Texture bindings are tracked per active unit, so unit 1 still holds its binding.
  bridge.execs.length = 0;
  ctx.activeTexture(texture0 + 1);
  ctx.bindTexture(texture2d, texture);
  ctx.flush();
  expect(bridge.execs).toHaveLength(1);
  expect(bridge.execs[0][0]).toBe(WEBGL_CMD_OP.ACTIVE_TEXTURE);
  expect(bridge.execs[0].length).toBe(5);
});

it("keeps invalid GL enums and negative sizes reaching Rust for getError", () => {
  const ctx = context();
  const blend = constant(ctx, "BLEND");
  const invalidEnum = constant(ctx, "INVALID_ENUM");
  const invalidValue = constant(ctx, "INVALID_VALUE");
  const noError = constant(ctx, "NO_ERROR");
  const front = constant(ctx, "FRONT");
  const back = constant(ctx, "BACK");
  const frontAndBack = constant(ctx, "FRONT_AND_BACK");
  const cw = constant(ctx, "CW");
  const ccw = constant(ctx, "CCW");
  const validCaps = new Set([
    constant(ctx, "DEPTH_TEST"),
    constant(ctx, "STENCIL_TEST"),
    blend,
    constant(ctx, "CULL_FACE"),
    constant(ctx, "SCISSOR_TEST"),
    constant(ctx, "POLYGON_OFFSET_FILL"),
    constant(ctx, "DITHER"),
    constant(ctx, "SAMPLE_ALPHA_TO_COVERAGE"),
    constant(ctx, "SAMPLE_COVERAGE"),
    constant(ctx, "RASTERIZER_DISCARD"),
  ]);

  bridge.onExec = (bytes) => {
    const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
    const op = bytes[0];
    if (op === WEBGL_CMD_OP.ENABLE || op === WEBGL_CMD_OP.DISABLE) {
      if (!validCaps.has(view.getUint32(1, true))) bridge.error = invalidEnum;
    } else if (op === WEBGL_CMD_OP.VIEWPORT || op === WEBGL_CMD_OP.SCISSOR) {
      if (view.getInt32(9, true) < 0 || view.getInt32(13, true) < 0) {
        bridge.error = invalidValue;
      }
    } else if (op === WEBGL_CMD_OP.DEPTH_FUNC) {
      const value = view.getUint32(1, true);
      if (value < 0x0200 || value > 0x0207) bridge.error = invalidEnum;
    } else if (op === WEBGL_CMD_OP.CULL_FACE) {
      const value = view.getUint32(1, true);
      if (value !== front && value !== back && value !== frontAndBack) bridge.error = invalidEnum;
    } else if (op === WEBGL_CMD_OP.FRONT_FACE) {
      const value = view.getUint32(1, true);
      if (value !== cw && value !== ccw) bridge.error = invalidEnum;
    }
  };

  ctx.enable(0xdead);
  expect(ctx.getError()).toBe(invalidEnum);
  expect(ctx.getError()).toBe(noError);

  ctx.enable(blend);
  expect(ctx.getError()).toBe(noError);
  bridge.execs.length = 0;
  ctx.enable(blend);
  ctx.flush();
  expect(bridge.execs).toHaveLength(0);

  ctx.viewport(0, 0, -1, 4);
  expect(ctx.getError()).toBe(invalidValue);
  ctx.viewport(0, 0, -1, 4);
  expect(ctx.getError()).toBe(invalidValue);

  ctx.depthFunc(0xdead);
  expect(ctx.getError()).toBe(invalidEnum);
  ctx.depthFunc(0xdead);
  expect(ctx.getError()).toBe(invalidEnum);

  ctx.cullFace(0xdead);
  expect(ctx.getError()).toBe(invalidEnum);
  ctx.frontFace(0xdead);
  expect(ctx.getError()).toBe(invalidEnum);
});

it("invalidates state shadows on delete, context loss, and the Boa flush hook", () => {
  const ctx = context();
  const texture2d = constant(ctx, "TEXTURE_2D");
  const blend = constant(ctx, "BLEND");
  const linkStatus = constant(ctx, "LINK_STATUS");
  const texture = ctx.createTexture();
  const program = ctx.createProgram();
  if (!texture || !program) throw new Error("object creation failed");
  const [, programId] = bridge.createIds;
  let linked = true;
  bridge.getProgramParameter = (_nodeId, programName, pname) =>
    pname === linkStatus && programName === programId && linked ? 1 : 0;

  ctx.linkProgram(program);
  bridge.execs.length = 0;
  ctx.useProgram(program);
  ctx.flush();
  expect(bridge.execs).toHaveLength(1);
  expect(bridge.execs[0][0]).toBe(WEBGL_CMD_OP.USE_PROGRAM);
  bridge.execs.length = 0;
  ctx.useProgram(program);
  ctx.flush();
  expect(bridge.execs).toHaveLength(0);

  // A failed relink invalidates the cached current program.
  linked = false;
  ctx.linkProgram(program);
  bridge.execs.length = 0;
  ctx.useProgram(program);
  ctx.flush();
  expect(bridge.execs).toHaveLength(1);
  linked = true;
  ctx.linkProgram(program);
  bridge.execs.length = 0;
  ctx.useProgram(program);
  ctx.flush();
  expect(bridge.execs).toHaveLength(1);
  bridge.execs.length = 0;
  ctx.deleteProgram(program);
  ctx.useProgram(program);
  ctx.flush();
  expect(bridge.execs).toHaveLength(1);

  ctx.bindTexture(texture2d, texture);
  ctx.flush();
  bridge.execs.length = 0;
  ctx.bindTexture(texture2d, texture);
  ctx.flush();
  expect(bridge.execs).toHaveLength(0);
  ctx.deleteTexture(texture);
  bridge.execs.length = 0;
  ctx.bindTexture(texture2d, texture);
  ctx.flush();
  expect(bridge.execs).toHaveLength(0);
  expect(ctx.getError()).toBe(constant(ctx, "INVALID_OPERATION"));

  ctx.enable(blend);
  ctx.flush();
  bridge.execs.length = 0;
  ctx.enable(blend);
  ctx.flush();
  expect(bridge.execs).toHaveLength(0);
  Reflect.set(ctx.canvas, "dispatchEvent", (event: unknown): boolean => {
    if (String(Reflect.get(Object(event), "type")) === "webglcontextlost") {
      const preventDefault: unknown = Reflect.get(Object(event), "preventDefault");
      if (typeof preventDefault === "function") preventDefault.call(event);
    }
    return true;
  });
  vi.useFakeTimers();
  try {
    ctx.forceContextLoss();
    expect(ctx.isContextLost()).toBe(true);
    vi.advanceTimersByTime(0);
    ctx.restoreContext();
    expect(ctx.isContextLost()).toBe(true);
    vi.advanceTimersByTime(0);
    expect(ctx.isContextLost()).toBe(false);
  } finally {
    vi.useRealTimers();
  }
  bridge.execs.length = 0;
  ctx.enable(blend);
  ctx.flush();
  expect(bridge.execs).toHaveLength(1);

  const binding = bridge.binding;
  if (!binding) throw new Error("webglBindFastPath was not called");
  bridge.execs.length = 0;
  ctx.enable(blend);
  ctx.flush();
  expect(bridge.execs).toHaveLength(0);
  binding.flush();
  bridge.execs.length = 0;
  ctx.enable(blend);
  ctx.flush();
  expect(bridge.execs).toHaveLength(1);
  bridge.execs.length = 0;
  ctx.enable(blend);
  ctx.flush();
  expect(bridge.execs).toHaveLength(0);
});

it("cancels a pending WebGL push timer when pending pushes are drained", () => {
  vi.useFakeTimers();
  const pending = getInternalState().pendingCanvasPushes;
  try {
    pending.clear();
    context();
    const binding = bridge.binding;
    if (!binding) throw new Error("webglBindFastPath was not called");

    const timersBefore = vi.getTimerCount();
    binding.markDrawn();
    expect(pending.size).toBe(1);
    expect(vi.getTimerCount()).toBe(timersBefore + 1);
    const push = [...pending][0];

    push();
    expect(pending.size).toBe(0);
    expect(bridge.presents).toBe(1);
    expect(vi.getTimerCount()).toBe(timersBefore);

    // The cleared timer must not present a second time.
    vi.advanceTimersByTime(1000);
    expect(bridge.presents).toBe(1);

    // Calling the drained callback again without a new draw does nothing.
    push();
    expect(bridge.presents).toBe(1);

    // Negative control: a new draw schedules a new present.
    binding.markDrawn();
    expect(pending.size).toBe(1);
    vi.advanceTimersByTime(1000);
    expect(bridge.presents).toBe(2);
  } finally {
    vi.clearAllTimers();
    vi.useRealTimers();
    pending.clear();
  }
});

it("cancels a pending Canvas 2D push timer when pending pushes are drained", () => {
  vi.useFakeTimers();
  const pending = getInternalState().pendingCanvasPushes;
  const canvas = { _id: 51, width: 4, height: 4, isConnected: true };
  canvas2dCache.set(51, { deref: () => canvas });
  try {
    pending.clear();
    const ctx = makeCanvas2DContext(canvas);
    ctx.fillStyle = "#000";
    ctx.fillRect(0, 0, 1, 1);
    expect(pending.size).toBe(1);
    expect(vi.getTimerCount()).toBeGreaterThan(0);
    const push = [...pending][0];

    push();
    expect(pending.size).toBe(0);
    expect(bridge.canvasFlushes).toBe(1);

    // The cleared trailing timer must not flush the canvas a second time.
    vi.advanceTimersByTime(1000);
    expect(bridge.canvasFlushes).toBe(1);
  } finally {
    vi.clearAllTimers();
    vi.useRealTimers();
    pending.clear();
    canvas2dCache.delete(51);
  }
});

it("caches canvas dimensions and invalidates them from attribute changes", () => {
  bridge.attributes.set(31, ["width", "640", "height", "480"]);
  const canvas = new HTMLCanvasElement(
    31,
    { nodeType: 1, nodeName: "CANVAS", localName: "canvas", nodeValue: "" },
    InternalElementCtorToken,
  );
  expect(canvas.width).toBe(640);
  expect(canvas.height).toBe(480);
  const reads = bridge.attributeListCalls;
  expect(reads).toBe(1);
  expect(canvas.width).toBe(640);
  expect(canvas.height).toBe(480);
  expect(bridge.attributeListCalls).toBe(reads);

  const ctx = makeWebGLContext(canvas, "webgl2", {});
  if (!ctx) throw new Error("context creation failed");
  Object.defineProperty(canvas, "__ksWebglCtx", { value: ctx, configurable: true });
  bridge.resizes.length = 0;

  canvas.width = 320;
  expect(canvas.width).toBe(320);
  expect(canvas.height).toBe(480);
  expect(bridge.resizes).toEqual([[31, 320, 480]]);

  canvas.setAttribute("width", "200");
  expect(canvas.width).toBe(200);
  expect(bridge.resizes.at(-1)).toEqual([31, 200, 480]);

  canvas.removeAttribute("height");
  expect(canvas.height).toBe(150);
  expect(bridge.resizes.at(-1)).toEqual([31, 200, 150]);

  canvas.setAttributeNS(null, "height", "240");
  expect(canvas.height).toBe(240);
  expect(canvas.width).toBe(200);
  expect(bridge.resizes.at(-1)).toEqual([31, 200, 240]);

  canvas.removeAttribute("width");
  expect(canvas.width).toBe(300);
  expect(canvas.height).toBe(240);
  expect(bridge.resizes.at(-1)).toEqual([31, 300, 240]);

  canvas.setAttribute("width", "not-a-number");
  canvas.setAttribute("height", "-4");
  expect(canvas.width).toBe(300);
  expect(canvas.height).toBe(150);
});

it("encodes uniform float vectors and matrices with exact command bytes", () => {
  const floats = new Float32Array([-0, NaN, Infinity, -Infinity, 1.5, -2.25, 3, 4]);
  const plain = Array.from(floats);
  const typed = encode((ctx) => {
    ctx.uniform1fv({}, floats);
    ctx.uniform2fv({}, floats, 1, 2);
    ctx.uniform3fv({}, floats, 2, 3);
    ctx.uniform4fv({}, floats, 4, 4);
    ctx.uniformMatrix4fv({}, false, floats);
    ctx.uniformMatrix4fv({}, true, floats, 2, 6);
  });
  const expectedTyped = concatBytes([
    uniformBytes(WEBGL_CMD_OP.UNIFORM1FV, -1, -1, 8, typedFloatBytes(floats)),
    uniformBytes(WEBGL_CMD_OP.UNIFORM2FV, -1, -1, 2, typedFloatBytes(floats, 1, 2)),
    uniformBytes(WEBGL_CMD_OP.UNIFORM3FV, -1, -1, 3, typedFloatBytes(floats, 2, 3)),
    uniformBytes(WEBGL_CMD_OP.UNIFORM4FV, -1, -1, 4, typedFloatBytes(floats, 4, 4)),
    uniformBytes(WEBGL_CMD_OP.UNIFORM_MATRIX4FV, -1, 0, 8, typedFloatBytes(floats)),
    uniformBytes(WEBGL_CMD_OP.UNIFORM_MATRIX4FV, -1, 1, 6, typedFloatBytes(floats, 2, 6)),
  ]);
  expect([...typed]).toEqual([...expectedTyped]);

  const plainEncoded = encode((ctx) => {
    ctx.uniform1fv({}, plain);
    ctx.uniform2fv({}, plain, 1, 2);
    ctx.uniform3fv({}, plain, 2, 3);
    ctx.uniform4fv({}, plain, 4, 4);
    ctx.uniformMatrix4fv({}, false, plain);
    ctx.uniformMatrix4fv({}, true, plain, 2, 6);
  });
  const expectedPlain = concatBytes([
    uniformBytes(WEBGL_CMD_OP.UNIFORM1FV, -1, -1, 8, plainFloatBytes(plain)),
    uniformBytes(WEBGL_CMD_OP.UNIFORM2FV, -1, -1, 2, plainFloatBytes(plain, 1, 2)),
    uniformBytes(WEBGL_CMD_OP.UNIFORM3FV, -1, -1, 3, plainFloatBytes(plain, 2, 3)),
    uniformBytes(WEBGL_CMD_OP.UNIFORM4FV, -1, -1, 4, plainFloatBytes(plain, 4, 4)),
    uniformBytes(WEBGL_CMD_OP.UNIFORM_MATRIX4FV, -1, 0, 8, plainFloatBytes(plain)),
    uniformBytes(WEBGL_CMD_OP.UNIFORM_MATRIX4FV, -1, 1, 6, plainFloatBytes(plain, 2, 6)),
  ]);
  expect([...plainEncoded]).toEqual([...expectedPlain]);
});

it("encodes uniform int vectors with exact command bytes", () => {
  const ints = new Int32Array([-1, 2, -3, 4, 5, -6]);
  const plain = [-1, 2, -3, 4294967297, -0, NaN];
  const typed = encode((ctx) => {
    ctx.uniform1iv({}, ints);
    ctx.uniform2iv({}, ints, 1, 2);
    ctx.uniform3iv({}, ints, 2, 3);
    ctx.uniform4iv({}, ints, 0, 4);
  });
  const expectedTyped = concatBytes([
    uniformBytes(WEBGL_CMD_OP.UNIFORM1IV, -1, -1, 6, typedIntBytes(ints)),
    uniformBytes(WEBGL_CMD_OP.UNIFORM2IV, -1, -1, 2, typedIntBytes(ints, 1, 2)),
    uniformBytes(WEBGL_CMD_OP.UNIFORM3IV, -1, -1, 3, typedIntBytes(ints, 2, 3)),
    uniformBytes(WEBGL_CMD_OP.UNIFORM4IV, -1, -1, 4, typedIntBytes(ints, 0, 4)),
  ]);
  expect([...typed]).toEqual([...expectedTyped]);

  const plainEncoded = encode((ctx) => {
    ctx.uniform1iv({}, plain);
    ctx.uniform2iv({}, plain, 1, 2);
    ctx.uniform3iv({}, plain, 2, 3);
    ctx.uniform4iv({}, plain, 0, 4);
  });
  const expectedPlain = concatBytes([
    uniformBytes(WEBGL_CMD_OP.UNIFORM1IV, -1, -1, 6, plainIntBytes(plain)),
    uniformBytes(WEBGL_CMD_OP.UNIFORM2IV, -1, -1, 2, plainIntBytes(plain, 1, 2)),
    uniformBytes(WEBGL_CMD_OP.UNIFORM3IV, -1, -1, 3, plainIntBytes(plain, 2, 3)),
    uniformBytes(WEBGL_CMD_OP.UNIFORM4IV, -1, -1, 4, plainIntBytes(plain, 0, 4)),
  ]);
  expect([...plainEncoded]).toEqual([...expectedPlain]);
});

it("clamps uniform sub-ranges like the float view does", () => {
  const floats = new Float32Array([1, 2, 3, 4]);
  const actual = encode((ctx) => {
    ctx.uniform1fv({}, floats, 2, 99);
    ctx.uniform1fv({}, floats, -5, 2);
    ctx.uniform1fv({}, floats, 9);
  });
  const expected = concatBytes([
    uniformBytes(WEBGL_CMD_OP.UNIFORM1FV, -1, -1, 2, typedFloatBytes(floats, 2, 2)),
    uniformBytes(WEBGL_CMD_OP.UNIFORM1FV, -1, -1, 2, typedFloatBytes(floats, 0, 2)),
    uniformBytes(WEBGL_CMD_OP.UNIFORM1FV, -1, -1, 0, new Uint8Array(0)),
  ]);
  expect([...actual]).toEqual([...expected]);
});

it("encodes large uniform arrays through the bulk copy path", () => {
  const floats = new Float32Array(80);
  const ints = new Int32Array(80);
  for (let i = 0; i < 80; i++) {
    floats[i] = i * 0.5 - 7;
    ints[i] = i * 1000 - 40000;
  }
  const plain = Array.from({ length: 80 }, (_, i) => i - 20);
  const actual = encode((ctx) => {
    ctx.uniform1fv({}, floats);
    ctx.uniform4fv({}, floats, 5, 70);
    ctx.uniform1iv({}, ints);
    ctx.uniform4iv({}, ints, 3, 70);
    ctx.uniform2fv({}, plain, 2, 70);
  });
  const expected = concatBytes([
    uniformBytes(WEBGL_CMD_OP.UNIFORM1FV, -1, -1, 80, typedFloatBytes(floats)),
    uniformBytes(WEBGL_CMD_OP.UNIFORM4FV, -1, -1, 70, typedFloatBytes(floats, 5, 70)),
    uniformBytes(WEBGL_CMD_OP.UNIFORM1IV, -1, -1, 80, typedIntBytes(ints)),
    uniformBytes(WEBGL_CMD_OP.UNIFORM4IV, -1, -1, 70, typedIntBytes(ints, 3, 70)),
    uniformBytes(WEBGL_CMD_OP.UNIFORM2FV, -1, -1, 70, plainFloatBytes(plain, 2, 70)),
  ]);
  expect([...actual]).toEqual([...expected]);
});

function recordRgba8Uploads(): unknown[][] {
  const calls: unknown[][] = [];
  bridge.uploadRgba8 = (...args) => {
    calls.push(args);
    return true;
  };
  bridge.uploadRgba8Calls = calls;
  return calls;
}

function recordDomImageRectUploads(): unknown[][] {
  const calls: unknown[][] = [];
  bridge.uploadDomImageRect = (...args) => {
    calls.push(args);
    return true;
  };
  bridge.uploadDomImageRectCalls = calls;
  return calls;
}

it("routes WebGL 2 explicit-size texImage2D and texSubImage2D ImageData to webglUploadRgba8", () => {
  const gl = context();
  const texture2d = constant(gl, "TEXTURE_2D");
  const rgba = constant(gl, "RGBA");
  const rgba8 = constant(gl, "RGBA8");
  const unsignedByte = constant(gl, "UNSIGNED_BYTE");
  const pixels = new Uint8ClampedArray(2 * 2 * 4).fill(7);
  const image = { width: 2, height: 2, data: pixels };
  const calls = recordRgba8Uploads();

  gl.texImage2D(texture2d, 0, rgba8, 5, 6, 0, rgba, unsignedByte, image);
  gl.texSubImage2D(texture2d, 0, 3, 4, 5, 6, rgba, unsignedByte, image);
  gl.flush();

  expect(calls).toHaveLength(2);
  expect(calls[0].slice(0, 15)).toEqual([
    1,
    texture2d,
    0,
    rgba8,
    5,
    6,
    1,
    rgba,
    unsignedByte,
    false,
    false,
    0,
    0,
    0,
    2,
  ]);
  expect(calls[0][15]).toBe(2);
  expect([...(calls[0][16] as Uint8Array)]).toEqual(new Array(16).fill(7));
  expect(calls[0][17]).toBe(false);

  expect(calls[1].slice(0, 15)).toEqual([
    1,
    texture2d,
    0,
    rgba,
    5,
    6,
    1,
    rgba,
    unsignedByte,
    true,
    false,
    3,
    4,
    0,
    2,
  ]);
  expect(calls[1][15]).toBe(2);
  expect(calls[1][17]).toBe(false);
  expect(bridge.execs).toHaveLength(0);
});

it("routes WebGL 2 explicit-size ImageBitmap uploads to webglUploadRgba8 with isImageBitmap", () => {
  const gl = context();
  const texture2d = constant(gl, "TEXTURE_2D");
  const rgba = constant(gl, "RGBA");
  const rgba8 = constant(gl, "RGBA8");
  const unsignedByte = constant(gl, "UNSIGNED_BYTE");
  const bitmap = {
    width: 2,
    height: 2,
    close() {},
    get [Symbol.toStringTag](): string {
      return "ImageBitmap";
    },
  };
  const drawn: unknown[] = [];
  const scratch = {
    _id: 92,
    width: 0,
    height: 0,
    getContext: () => ({
      drawImage: (source: unknown) => drawn.push(source),
      getImageData: (_x: number, _y: number, w: number, h: number) => {
        const data = new Uint8ClampedArray(w * h * 4);
        data.fill(200);
        return { width: w, height: h, data };
      },
    }),
  };
  const saved = Object.getOwnPropertyDescriptor(globalThis, "document");
  Reflect.set(globalThis, "document", {
    createElement: (tag: string) => (tag === "canvas" ? scratch : null),
  });
  const calls = recordRgba8Uploads();
  try {
    gl.texImage2D(texture2d, 0, rgba8, 3, 4, 0, rgba, unsignedByte, bitmap);
    gl.texSubImage2D(texture2d, 0, 1, 2, 3, 4, rgba, unsignedByte, bitmap);
    gl.flush();
  } finally {
    if (saved) Object.defineProperty(globalThis, "document", saved);
    else Reflect.deleteProperty(globalThis, "document");
  }

  expect(drawn).toEqual([bitmap, bitmap]);
  expect(calls).toHaveLength(2);
  expect(calls[0].slice(0, 15)).toEqual([
    1,
    texture2d,
    0,
    rgba8,
    3,
    4,
    1,
    rgba,
    unsignedByte,
    false,
    false,
    0,
    0,
    0,
    2,
  ]);
  expect(calls[0][15]).toBe(2);
  expect([...(calls[0][16] as Uint8Array)]).toEqual(new Array(16).fill(200));
  expect(calls[0][17]).toBe(true);
  expect(calls[1].slice(0, 15)).toEqual([
    1,
    texture2d,
    0,
    rgba,
    3,
    4,
    1,
    rgba,
    unsignedByte,
    true,
    false,
    1,
    2,
    0,
    2,
  ]);
  expect(calls[1][17]).toBe(true);
});

it("routes WebGL 2 explicit-size canvas uploads to webglUploadDomImageRect", () => {
  const gl = context();
  const texture2d = constant(gl, "TEXTURE_2D");
  const rgba = constant(gl, "RGBA");
  const rgba8 = constant(gl, "RGBA8");
  const unsignedByte = constant(gl, "UNSIGNED_BYTE");
  const canvas = { _id: 42, width: 2, height: 2 };
  const calls = recordDomImageRectUploads();

  gl.texImage2D(texture2d, 0, rgba8, 7, 8, 0, rgba, unsignedByte, canvas);
  gl.texSubImage2D(texture2d, 0, 1, 2, 7, 8, rgba, unsignedByte, canvas);
  gl.flush();

  expect(calls).toEqual([
    [1, texture2d, 0, rgba8, 7, 8, 1, rgba, unsignedByte, false, false, 0, 0, 0, 42],
    [1, texture2d, 0, rgba, 7, 8, 1, rgba, unsignedByte, true, false, 1, 2, 0, 42],
  ]);
  expect(bridge.uploadRgba8Calls).toHaveLength(0);
  expect(bridge.execs).toHaveLength(0);
});

it("unwraps OffscreenCanvas backing canvases for WebGL uploads and flushes them", () => {
  const gl = context();
  const texture2d = constant(gl, "TEXTURE_2D");
  const rgba = constant(gl, "RGBA");
  const unsignedByte = constant(gl, "UNSIGNED_BYTE");
  let flushed = 0;
  const backing = {
    _id: 43,
    width: 2,
    height: 2,
    __ks2dCtx: {
      __ksFlushForRead() {
        flushed += 1;
      },
    },
  };
  const offscreen = { __ksBackingCanvas: backing };
  const calls = recordDomImageRectUploads();

  gl.texImage2D(texture2d, 0, rgba, rgba, unsignedByte, offscreen);
  gl.texSubImage2D(texture2d, 0, 0, 0, rgba, unsignedByte, offscreen);
  gl.flush();

  expect(flushed).toBe(2);
  expect(calls).toEqual([
    [1, texture2d, 0, rgba, undefined, undefined, 1, rgba, unsignedByte, false, false, 0, 0, 0, 43],
    [1, texture2d, 0, rgba, undefined, undefined, 1, rgba, unsignedByte, true, false, 0, 0, 0, 43],
  ]);

  // Negative control: an object without _id or __ksBackingCanvas is not a TexImageSource.
  calls.length = 0;
  expect(() => {
    gl.texImage2D(texture2d, 0, rgba, rgba, unsignedByte, {});
  }).toThrow(TypeError);
  expect(calls).toHaveLength(0);
});

it("routes WebGL 2 texImage3D and texSubImage3D ImageData through webglUploadRgba8", () => {
  const gl = context();
  const texture3d = constant(gl, "TEXTURE_3D");
  const rgba = constant(gl, "RGBA");
  const rgba8 = constant(gl, "RGBA8");
  const unsignedByte = constant(gl, "UNSIGNED_BYTE");
  const image = { width: 2, height: 2, data: new Uint8ClampedArray(16).fill(9) };
  const calls = recordRgba8Uploads();

  gl.texImage3D(texture3d, 0, rgba8, 4, 5, 6, 0, rgba, unsignedByte, image);
  gl.texImage3D(texture3d, 0, rgba8, 4, 5, 6, rgba, unsignedByte, image);
  gl.texSubImage3D(texture3d, 0, 1, 2, 3, 4, 5, 6, rgba, unsignedByte, image);
  gl.flush();

  expect(calls).toHaveLength(3);
  const expectedImage = [1, texture3d, 0];
  expect(calls[0].slice(0, 14)).toEqual([
    ...expectedImage,
    rgba8,
    4,
    5,
    6,
    rgba,
    unsignedByte,
    false,
    true,
    0,
    0,
    0,
  ]);
  expect(calls[0][14]).toBe(2);
  expect(calls[0][15]).toBe(2);
  expect([...(calls[0][16] as Uint8Array)]).toEqual(new Array(16).fill(9));
  expect(calls[0][17]).toBe(false);
  expect(calls[1]).toEqual(calls[0]);
  expect(calls[2].slice(0, 14)).toEqual([
    ...expectedImage,
    rgba,
    4,
    5,
    6,
    rgba,
    unsignedByte,
    true,
    true,
    1,
    2,
    3,
  ]);
  expect(calls[2][14]).toBe(2);
  expect(calls[2][17]).toBe(false);
  expect(bridge.execs).toHaveLength(0);
});

it("routes WebGL 2 3D canvas uploads to webglUploadDomImageRect with depth and z", () => {
  const gl = context();
  const texture3d = constant(gl, "TEXTURE_3D");
  const rgba = constant(gl, "RGBA");
  const rgba8 = constant(gl, "RGBA8");
  const unsignedByte = constant(gl, "UNSIGNED_BYTE");
  const canvas = { _id: 43, width: 2, height: 2 };
  const calls = recordDomImageRectUploads();

  gl.texImage3D(texture3d, 0, rgba8, 4, 5, 6, 0, rgba, unsignedByte, canvas);
  gl.texSubImage3D(texture3d, 0, 1, 2, 3, 4, 5, 6, rgba, unsignedByte, canvas);
  gl.flush();

  expect(calls).toEqual([
    [1, texture3d, 0, rgba8, 4, 5, 6, rgba, unsignedByte, false, true, 0, 0, 0, 43],
    [1, texture3d, 0, rgba, 4, 5, 6, rgba, unsignedByte, true, true, 1, 2, 3, 43],
  ]);
  expect(bridge.execs).toHaveLength(0);
});

it("keeps 9-arg texImage2D with a typed array on the command-buffer path", () => {
  const gl = context();
  const texture2d = constant(gl, "TEXTURE_2D");
  const rgba = constant(gl, "RGBA");
  const unsignedByte = constant(gl, "UNSIGNED_BYTE");
  const payload = new Uint8Array(16).fill(3);
  const calls = recordRgba8Uploads();

  gl.texImage2D(texture2d, 0, rgba, 2, 2, 0, rgba, unsignedByte, payload);
  gl.flush();

  expect(calls).toHaveLength(0);
  expect(bridge.execs).toHaveLength(1);
  const bytes = bridge.execs[0];
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  expect(bytes[0]).toBe(WEBGL_CMD_OP.TEX_IMAGE_2D);
  expect(view.getInt32(13, true)).toBe(2);
  expect(view.getInt32(17, true)).toBe(2);
  expect([...bytes.subarray(34)]).toEqual(new Array(16).fill(3));
});

it("reports GL errors for compressedTex, non-zero border, PBO DOM uploads, and huge srcOffset", () => {
  const gl = context();
  const texture2d = constant(gl, "TEXTURE_2D");
  const texture3d = constant(gl, "TEXTURE_3D");
  const rgba = constant(gl, "RGBA");
  const rgba8 = constant(gl, "RGBA8");
  const unsignedByte = constant(gl, "UNSIGNED_BYTE");
  const invalidEnum = constant(gl, "INVALID_ENUM");
  const invalidValue = constant(gl, "INVALID_VALUE");
  const invalidOperation = constant(gl, "INVALID_OPERATION");
  const noError = constant(gl, "NO_ERROR");
  const unpackBuf = constant(gl, "PIXEL_UNPACK_BUFFER");

  expect(() => gl.compressedTexImage2D()).toThrow(TypeError);
  expect(() => gl.compressedTexImage2D(0, 0, 0, 0, 0, 0, null)).toThrow(TypeError);
  gl.compressedTexImage2D(0, 0, 0, 0, 0, 0, new Uint8Array(4));
  expect(gl.getError()).toBe(invalidEnum);
  expect(gl.getError()).toBe(noError);
  expect(() => gl.compressedTexSubImage2D()).toThrow(TypeError);
  expect(() => gl.compressedTexSubImage2D(0, 0, 0, 0, 0, 0, 0, null)).toThrow(TypeError);
  gl.compressedTexSubImage2D(0, 0, 0, 0, 0, 0, 0, new Uint8Array(4));
  expect(gl.getError()).toBe(invalidEnum);
  expect(() => gl.compressedTexImage3D()).toThrow(TypeError);
  expect(() => gl.compressedTexImage3D(0, 0, 0, 0, 0, 0, 0, null)).toThrow(TypeError);
  gl.compressedTexImage3D(0, 0, 0, 0, 0, 0, 0, new Uint8Array(4));
  expect(gl.getError()).toBe(invalidEnum);
  expect(() => gl.compressedTexSubImage3D()).toThrow(TypeError);
  expect(() => gl.compressedTexSubImage3D(0, 0, 0, 0, 0, 0, 0, 0, 0, null)).toThrow(TypeError);
  gl.compressedTexSubImage3D(0, 0, 0, 0, 0, 0, 0, 0, 0, new Uint8Array(4));
  expect(gl.getError()).toBe(invalidEnum);

  gl.texImage2D(texture2d, 0, rgba, 1, 1, 1, rgba, unsignedByte, null);
  expect(gl.getError()).toBe(invalidValue);
  gl.texImage3D(texture3d, 0, rgba8, 1, 1, 1, 1, rgba, unsignedByte, null);
  expect(gl.getError()).toBe(invalidValue);

  const pbo = gl.createBuffer();
  gl.bindBuffer(unpackBuf, pbo);
  const calls = recordDomImageRectUploads();
  gl.texSubImage2D(texture2d, 0, 0, 0, rgba, unsignedByte, { _id: 50, width: 1, height: 1 });
  expect(gl.getError()).toBe(invalidOperation);
  expect(calls).toHaveLength(0);

  // Negative control: unbinding the PBO lets the DOM upload proceed cleanly.
  gl.bindBuffer(unpackBuf, null);
  gl.texSubImage2D(texture2d, 0, 0, 0, rgba, unsignedByte, { _id: 50, width: 1, height: 1 });
  expect(gl.getError()).toBe(noError);
  expect(calls).toHaveLength(1);

  // Out-of-range srcOffset must not throw a RangeError in bytesOf.
  expect(() => {
    gl.texImage2D(texture2d, 0, rgba, 1, 1, 0, rgba, unsignedByte, new Uint8Array(4), 99);
  }).not.toThrow();
});

it("enforces WebIDL argument validation for WebGL 1 texImage2D and texSubImage2D", () => {
  const gl = webgl1Context();
  const texture2d = constant(gl, "TEXTURE_2D");
  const rgba = constant(gl, "RGBA");
  const unsignedByte = constant(gl, "UNSIGNED_BYTE");
  const invalidValue = constant(gl, "INVALID_VALUE");
  const noError = constant(gl, "NO_ERROR");
  const pixels = new Uint8Array(4);

  expect(() => gl.texImage2D(texture2d, 0, rgba, rgba, unsignedByte)).toThrow(TypeError);
  expect(() => gl.texImage2D(texture2d, 0, rgba, rgba, unsignedByte, null)).toThrow(TypeError);
  expect(() => gl.texImage2D(texture2d, 0, rgba, rgba, unsignedByte, 42)).toThrow(TypeError);
  expect(() => gl.texImage2D(texture2d, 0, rgba, rgba, unsignedByte, "x")).toThrow(TypeError);
  expect(() =>
    gl.texImage2D(texture2d, 0, rgba, 1, 1, 0, rgba, unsignedByte, 42),
  ).toThrow(TypeError);
  expect(() =>
    gl.texImage2D(texture2d, 0, rgba, 1, 1, 0, rgba, unsignedByte, "not a buffer"),
  ).toThrow(TypeError);
  expect(() => gl.texSubImage2D(texture2d, 0, 0, 0, rgba, unsignedByte)).toThrow(TypeError);
  expect(() =>
    gl.texSubImage2D(texture2d, 0, 0, 0, rgba, unsignedByte, null),
  ).toThrow(TypeError);
  expect(() =>
    gl.texSubImage2D(texture2d, 0, 0, 0, rgba, unsignedByte, 42),
  ).toThrow(TypeError);
  expect(() =>
    gl.texSubImage2D(texture2d, 0, 0, 0, rgba, unsignedByte, "x"),
  ).toThrow(TypeError);
  expect(() =>
    gl.texSubImage2D(texture2d, 0, 0, 0, 1, 1, rgba, unsignedByte, "not a buffer"),
  ).toThrow(TypeError);

  // A 9-arg texSubImage2D with null has no PBO backing on WebGL 1.
  gl.texSubImage2D(texture2d, 0, 0, 0, 1, 1, rgba, unsignedByte, null);
  expect(gl.getError()).toBe(invalidValue);

  // Negative control: buffer and TexImageSource uploads still succeed.
  gl.texImage2D(texture2d, 0, rgba, 1, 1, 0, rgba, unsignedByte, pixels);
  expect(gl.getError()).toBe(noError);
  const calls = recordDomImageRectUploads();
  gl.texSubImage2D(texture2d, 0, 0, 0, rgba, unsignedByte, { _id: 60, width: 1, height: 1 });
  expect(gl.getError()).toBe(noError);
  expect(calls).toHaveLength(1);
});

it("routes WebGL 2 numeric PBO offsets to webglTexPbo and rejects buffer or null data", () => {
  const gl = context();
  const texture2d = constant(gl, "TEXTURE_2D");
  const texture3d = constant(gl, "TEXTURE_3D");
  const rgba = constant(gl, "RGBA");
  const rgba8 = constant(gl, "RGBA8");
  const unsignedByte = constant(gl, "UNSIGNED_BYTE");
  const unpackBuf = constant(gl, "PIXEL_UNPACK_BUFFER");
  const noError = constant(gl, "NO_ERROR");
  const invalidOperation = constant(gl, "INVALID_OPERATION");
  const invalidValue = constant(gl, "INVALID_VALUE");
  const pbo = gl.createBuffer();
  gl.bindBuffer(unpackBuf, pbo);
  const calls: unknown[][] = [];
  bridge.texPbo = (...args) => {
    calls.push(args);
  };

  gl.texImage2D(texture2d, 0, rgba8, 2, 2, 0, rgba, unsignedByte, 12);
  gl.texSubImage2D(texture2d, 0, 1, 2, 3, 4, rgba, unsignedByte, 8);
  gl.texImage3D(texture3d, 0, rgba8, 2, 2, 2, 0, rgba, unsignedByte, 4);
  gl.texSubImage3D(texture3d, 0, 1, 2, 3, 2, 2, 2, rgba, unsignedByte, 16);
  expect(calls).toEqual([
    [1, false, false, texture2d, 0, rgba8, 0, 0, 0, 2, 2, 1, rgba, unsignedByte, 12],
    [1, false, true, texture2d, 0, rgba, 1, 2, 0, 3, 4, 1, rgba, unsignedByte, 8],
    [1, true, false, texture3d, 0, rgba8, 0, 0, 0, 2, 2, 2, rgba, unsignedByte, 4],
    [1, true, true, texture3d, 0, rgba, 1, 2, 3, 2, 2, 2, rgba, unsignedByte, 16],
  ]);
  expect(gl.getError()).toBe(noError);
  // The bind command was flushed before the first bridge PBO call.
  expect(bridge.execs).toHaveLength(1);
  expect(bridge.execs[0][0]).toBe(WEBGL_CMD_OP.BIND_BUFFER);

  // WebIDL converts a non-numeric offset to zero.
  gl.texImage2D(texture2d, 0, rgba8, 1, 1, 0, rgba, unsignedByte, "not a number");
  expect(calls[4][14]).toBe(0);

  // ArrayBufferView and null data are INVALID_OPERATION while a PBO is bound.
  gl.texImage2D(texture2d, 0, rgba8, 2, 2, 0, rgba, unsignedByte, new Uint8Array(16));
  expect(gl.getError()).toBe(invalidOperation);
  gl.texSubImage2D(texture2d, 0, 0, 0, 2, 2, rgba, unsignedByte, new Uint8Array(16));
  expect(gl.getError()).toBe(invalidOperation);
  gl.texImage2D(texture2d, 0, rgba8, 2, 2, 0, rgba, unsignedByte, null);
  expect(gl.getError()).toBe(invalidOperation);
  gl.texSubImage2D(texture2d, 0, 0, 0, 2, 2, rgba, unsignedByte, null);
  expect(gl.getError()).toBe(invalidOperation);
  gl.texImage3D(texture3d, 0, rgba8, 2, 2, 2, 0, rgba, unsignedByte, new Uint8Array(24));
  expect(gl.getError()).toBe(invalidOperation);
  gl.texImage3D(texture3d, 0, rgba8, 2, 2, 2, 0, rgba, unsignedByte, null);
  expect(gl.getError()).toBe(invalidOperation);
  gl.texSubImage3D(texture3d, 0, 0, 0, 0, 1, 1, 1, rgba, unsignedByte, new Uint8Array(4));
  expect(gl.getError()).toBe(invalidOperation);
  gl.texSubImage3D(texture3d, 0, 0, 0, 0, 1, 1, 1, rgba, unsignedByte, null);
  expect(gl.getError()).toBe(invalidOperation);
  expect(calls).toHaveLength(5);

  // Negative control: unbinding restores uploads and makes null sub-images INVALID_VALUE.
  gl.bindBuffer(unpackBuf, null);
  gl.texImage2D(texture2d, 0, rgba8, 2, 2, 0, rgba, unsignedByte, new Uint8Array(16));
  expect(gl.getError()).toBe(noError);
  gl.texSubImage2D(texture2d, 0, 0, 0, 2, 2, rgba, unsignedByte, null);
  expect(gl.getError()).toBe(invalidValue);
  gl.texSubImage3D(texture3d, 0, 0, 0, 0, 1, 1, 1, rgba, unsignedByte, null);
  expect(gl.getError()).toBe(invalidValue);
  expect(calls).toHaveLength(5);
});

it("rejects mismatched typed arrays and DataView for texture uploads", () => {
  const gl = context();
  const texture2d = constant(gl, "TEXTURE_2D");
  const texture3d = constant(gl, "TEXTURE_3D");
  const rgba = constant(gl, "RGBA");
  const rgba8 = constant(gl, "RGBA8");
  const unsignedByte = constant(gl, "UNSIGNED_BYTE");
  const float = constant(gl, "FLOAT");
  const invalidOperation = constant(gl, "INVALID_OPERATION");
  const invalidValue = constant(gl, "INVALID_VALUE");
  const noError = constant(gl, "NO_ERROR");
  const u8 = new Uint8Array(256);
  const u16 = new Uint16Array(128);
  const dv = new DataView(new ArrayBuffer(256));

  gl.texImage2D(texture2d, 0, rgba8, 4, 4, 0, rgba, unsignedByte, u16);
  expect(gl.getError()).toBe(invalidOperation);
  gl.texImage2D(texture2d, 0, rgba8, 4, 4, 0, rgba, float, u8);
  expect(gl.getError()).toBe(invalidOperation);
  gl.texImage2D(texture2d, 0, rgba8, 4, 4, 0, rgba, unsignedByte, dv);
  expect(gl.getError()).toBe(invalidOperation);
  gl.texImage2D(texture2d, 0, rgba8, 4, 4, 0, rgba, unsignedByte, u8);
  expect(gl.getError()).toBe(noError);

  gl.texSubImage2D(texture2d, 0, 0, 0, 4, 4, rgba, unsignedByte, u16);
  expect(gl.getError()).toBe(invalidOperation);
  gl.texSubImage2D(texture2d, 0, 0, 0, 4, 4, rgba, float, u8);
  expect(gl.getError()).toBe(invalidOperation);
  gl.texSubImage2D(texture2d, 0, 0, 0, 4, 4, rgba, unsignedByte, dv);
  expect(gl.getError()).toBe(invalidOperation);
  gl.texSubImage2D(texture2d, 0, 0, 0, 4, 4, rgba, unsignedByte, u8);
  expect(gl.getError()).toBe(noError);

  gl.texImage3D(texture3d, 0, rgba8, 4, 4, 4, 0, rgba, unsignedByte, u16);
  expect(gl.getError()).toBe(invalidOperation);
  gl.texImage3D(texture3d, 0, rgba8, 4, 4, 4, 0, rgba, float, u8);
  expect(gl.getError()).toBe(invalidOperation);
  gl.texImage3D(texture3d, 0, rgba8, 4, 4, 4, 0, rgba, unsignedByte, dv);
  expect(gl.getError()).toBe(invalidOperation);
  gl.texImage3D(texture3d, 0, rgba8, 4, 4, 4, 0, rgba, unsignedByte, u8);
  expect(gl.getError()).toBe(noError);

  gl.texSubImage3D(texture3d, 0, 0, 0, 0, 4, 4, 4, rgba, unsignedByte, u16);
  expect(gl.getError()).toBe(invalidOperation);
  gl.texSubImage3D(texture3d, 0, 0, 0, 0, 4, 4, 4, rgba, float, u8);
  expect(gl.getError()).toBe(invalidOperation);
  gl.texSubImage3D(texture3d, 0, 0, 0, 0, 4, 4, 4, rgba, unsignedByte, dv);
  expect(gl.getError()).toBe(invalidOperation);
  gl.texSubImage3D(texture3d, 0, 0, 0, 0, 4, 4, 4, rgba, unsignedByte, u8);
  expect(gl.getError()).toBe(noError);

  gl.texImage2D(texture2d, 0, rgba8, 4, 4, 1, rgba, unsignedByte, u16);
  expect(gl.getError()).toBe(invalidValue);
  gl.texImage3D(texture3d, 0, rgba8, 4, 4, 4, 1, rgba, unsignedByte, u16);
  expect(gl.getError()).toBe(invalidValue);
});

it("validates copyTexImage2D border", () => {
  const gl = context();
  const texture2d = constant(gl, "TEXTURE_2D");
  const rgba = constant(gl, "RGBA");
  const invalidValue = constant(gl, "INVALID_VALUE");
  const noError = constant(gl, "NO_ERROR");

  gl.copyTexImage2D(texture2d, 0, rgba, 0, 0, 1, 1, 1);
  expect(gl.getError()).toBe(invalidValue);
  gl.copyTexImage2D(texture2d, 0, rgba, 0, 0, 1, 1, 0);
  expect(gl.getError()).toBe(noError);
});

it("rejects cross-origin texture sources without tainting the WebGL canvas", () => {
  const gl = context();
  const texture2d = constant(gl, "TEXTURE_2D");
  const rgba = constant(gl, "RGBA");
  const unsignedByte = constant(gl, "UNSIGNED_BYTE");
  const noError = constant(gl, "NO_ERROR");
  const errorName = (run: () => void): string => {
    try {
      run();
    } catch (error) {
      return String(Reflect.get(Object(error), "name"));
    }
    return "no throw";
  };

  bridge.canvasSource = { kind: "canvas", src: "" };
  bridge.canvasOriginClean = false;
  expect(
    errorName(() => {
      gl.texImage2D(texture2d, 0, rgba, rgba, unsignedByte, { _id: 70, width: 1, height: 1 });
    }),
  ).toBe("SecurityError");

  bridge.canvasSource = { kind: "img", src: "https://cross.example/x.png" };
  bridge.canvasOriginClean = true;
  expect(
    errorName(() => {
      gl.texSubImage2D(texture2d, 0, 0, 0, rgba, unsignedByte, {
        _id: 71,
        width: 1,
        height: 1,
      });
    }),
  ).toBe("SecurityError");

  const bitmap = {
    width: 2,
    height: 2,
    originClean: false,
    close() {},
    get [Symbol.toStringTag](): string {
      return "ImageBitmap";
    },
  };
  expect(
    errorName(() => {
      gl.texImage2D(texture2d, 0, rgba, rgba, unsignedByte, bitmap);
    }),
  ).toBe("SecurityError");

  expect(bridge.taintedIds).toEqual([]);
  expect(gl.getError()).toBe(noError);
});

it("exposes WebGL methods and accessors as enumerable prototype members", () => {
  const gl1 = webgl1Context();
  const gl2 = context();
  const keysOf = (value: object): string[] => {
    const keys: string[] = [];
    for (const key in value) keys.push(key);
    return keys;
  };
  const keys1 = keysOf(gl1);
  expect(keys1).toEqual(
    expect.arrayContaining([
      "useProgram",
      "clearColor",
      "createFramebuffer",
      "canvas",
      "drawingBufferWidth",
    ]),
  );
  expect(keys1).not.toContain("constructor");
  // WebGL 1 keeps WebGL 2-only methods absent from its interface.
  expect(keys1).not.toContain("texImage3D");
  const keys2 = keysOf(gl2);
  expect(keys2).toContain("texImage3D");
  expect(keys2).toContain("useProgram");
  expect(keys2).toContain("canvas");
});

it("exposes WebGLObject with a label and an illegal constructor guard", () => {
  const gl = context();
  const texture = gl.createTexture();
  if (!texture) throw new Error("texture creation failed");
  expect(texture).toBeInstanceOf(WebGLObject);
  expect(Reflect.get(globalThis, "WebGLObject")).toBe(WebGLObject);
  expect(texture.label).toBe("");
  texture.label = "tex";
  expect(texture.label).toBe("tex");
  Reflect.set(texture, "label", 7);
  expect(texture.label).toBe("7");
  expect(() => Reflect.construct(WebGLObject, [])).toThrow(TypeError);
  const descriptor = Object.getOwnPropertyDescriptor(WebGLObject.prototype, "label");
  expect(descriptor?.enumerable).toBe(true);
});

it("exposes WebGL 1 framebuffer and renderbuffer constants on WebGL 1", () => {
  const gl1 = webgl1Context();
  const expected: [string, number][] = [
    ["FRAMEBUFFER_ATTACHMENT_OBJECT_TYPE", 0x8cd0],
    ["FRAMEBUFFER_ATTACHMENT_OBJECT_NAME", 0x8cd1],
    ["FRAMEBUFFER_ATTACHMENT_TEXTURE_LEVEL", 0x8cd2],
    ["FRAMEBUFFER_ATTACHMENT_TEXTURE_CUBE_MAP_FACE", 0x8cd3],
    ["RENDERBUFFER_WIDTH", 0x8d42],
    ["RENDERBUFFER_HEIGHT", 0x8d43],
    ["RENDERBUFFER_INTERNAL_FORMAT", 0x8d44],
    ["RENDERBUFFER_RED_SIZE", 0x8d50],
    ["RENDERBUFFER_GREEN_SIZE", 0x8d51],
    ["RENDERBUFFER_BLUE_SIZE", 0x8d52],
    ["RENDERBUFFER_ALPHA_SIZE", 0x8d53],
    ["RENDERBUFFER_DEPTH_SIZE", 0x8d54],
    ["RENDERBUFFER_STENCIL_SIZE", 0x8d55],
  ];
  for (const [name, value] of expected) {
    expect(Reflect.get(WebGLRenderingContext, name)).toBe(value);
    expect(Reflect.get(gl1, name)).toBe(value);
  }
  // WebGL 2-only constants stay off the WebGL 1 interface.
  expect(
    Reflect.get(WebGLRenderingContext, "FRAMEBUFFER_ATTACHMENT_TEXTURE_LAYER"),
  ).toBeUndefined();
  expect(Reflect.get(WebGLRenderingContext, "RENDERBUFFER_SAMPLES")).toBeUndefined();
});

it("implements hint state and gates derivative hints on OES_standard_derivatives", () => {
  const gl1 = webgl1Context();
  const gl2 = context();
  const generateMipmapHint = constant(gl1, "GENERATE_MIPMAP_HINT");
  const fastest = constant(gl1, "FASTEST");
  const nicest = constant(gl1, "NICEST");
  const dontCare = constant(gl1, "DONT_CARE");
  const invalidEnum = constant(gl1, "INVALID_ENUM");
  const noError = constant(gl1, "NO_ERROR");
  const derivativeHint = 0x8b8b;

  expect(gl1.getParameter(generateMipmapHint)).toBe(dontCare);
  gl1.hint(generateMipmapHint, fastest);
  expect(gl1.getParameter(generateMipmapHint)).toBe(fastest);
  gl1.hint(generateMipmapHint, nicest);
  expect(gl1.getParameter(generateMipmapHint)).toBe(nicest);
  gl1.hint(generateMipmapHint, dontCare);
  expect(gl1.getParameter(generateMipmapHint)).toBe(dontCare);
  expect(gl1.getError()).toBe(noError);

  // Invalid mode or target latches INVALID_ENUM and leaves the stored hint unchanged.
  gl1.hint(generateMipmapHint, 0xdead);
  expect(gl1.getError()).toBe(invalidEnum);
  expect(gl1.getParameter(generateMipmapHint)).toBe(dontCare);
  gl1.hint(0xdead, fastest);
  expect(gl1.getError()).toBe(invalidEnum);
  expect(gl1.getParameter(generateMipmapHint)).toBe(dontCare);

  // WebGL 1 needs OES_standard_derivatives for FRAGMENT_SHADER_DERIVATIVE_HINT; WebGL 2 has it.
  expect(gl1.getParameter(derivativeHint)).toBeNull();
  expect(gl1.getError()).toBe(invalidEnum);
  gl1.hint(derivativeHint, fastest);
  expect(gl1.getError()).toBe(invalidEnum);
  gl1.getExtension("OES_standard_derivatives");
  gl1.hint(derivativeHint, fastest);
  expect(gl1.getParameter(derivativeHint)).toBe(fastest);
  expect(gl2.getParameter(derivativeHint)).toBe(dontCare);
  gl2.hint(derivativeHint, nicest);
  expect(gl2.getParameter(derivativeHint)).toBe(nicest);
});

it("reports null attributes while lost and refuses restore without preventDefault", () => {
  const events: string[] = [];
  const refusingCanvas = {
    _id: 5,
    width: 4,
    height: 4,
    dispatchEvent(event: unknown): boolean {
      events.push(String(Reflect.get(Object(event), "type")));
      return true;
    },
  };
  const gl = makeWebGLContext(refusingCanvas, "webgl", {});
  if (!gl) throw new Error("context creation failed");
  const invalidOperation = constant(gl, "INVALID_OPERATION");
  const noError = constant(gl, "NO_ERROR");
  const contextLost = constant(gl, "CONTEXT_LOST_WEBGL");

  expect(gl.getContextAttributes()).not.toBeNull();
  gl.restoreContext();
  expect(gl.getError()).toBe(invalidOperation);
  expect(gl.isContextLost()).toBe(false);

  vi.useFakeTimers();
  try {
    gl.forceContextLoss();
    expect(gl.isContextLost()).toBe(true);
    expect(events).toEqual([]);
    expect(gl.getContextAttributes()).toBeNull();
    expect(gl.getError()).toBe(contextLost);
    expect(gl.getError()).toBe(noError);
    vi.advanceTimersByTime(0);
    expect(events).toEqual(["webglcontextlost"]);
    gl.restoreContext();
    expect(gl.getError()).toBe(invalidOperation);
    expect(gl.isContextLost()).toBe(true);
    expect(gl.getContextAttributes()).toBeNull();

    const restoredEvents: string[] = [];
    const restoringCanvas = {
      _id: 6,
      width: 4,
      height: 4,
      dispatchEvent(event: unknown): boolean {
        const type = String(Reflect.get(Object(event), "type"));
        restoredEvents.push(type);
        if (type === "webglcontextlost") {
          const preventDefault: unknown = Reflect.get(Object(event), "preventDefault");
          if (typeof preventDefault === "function") preventDefault.call(event);
        }
        return true;
      },
    };
    const restored = makeWebGLContext(restoringCanvas, "webgl", {});
    if (!restored) throw new Error("context creation failed");
    restored.forceContextLoss();
    expect(restored.isContextLost()).toBe(true);
    expect(restoredEvents).toEqual([]);
    vi.advanceTimersByTime(0);
    expect(restoredEvents).toEqual(["webglcontextlost"]);
    restored.restoreContext();
    expect(restored.isContextLost()).toBe(true);
    vi.advanceTimersByTime(0);
    expect(restored.isContextLost()).toBe(false);
    expect(restoredEvents).toEqual(["webglcontextlost", "webglcontextrestored"]);
    // Restoring clears the pending CONTEXT_LOST_WEBGL error.
    expect(restored.getError()).toBe(noError);
    restored.restoreContext();
    expect(restored.getError()).toBe(invalidOperation);
  } finally {
    vi.useRealTimers();
  }
});

it("gates extension-only parameters, equations, attachments, and shader status", () => {
  const gl1 = webgl1Context();
  const gl2 = context();
  const invalidEnum = constant(gl1, "INVALID_ENUM");
  const noError = constant(gl1, "NO_ERROR");
  const unmaskedVendor = 0x9245;
  const unmaskedRenderer = 0x9246;
  const vaoBinding = 0x85b5;
  const attribDivisor = 0x88fe;
  const minExt = 0x8007;
  const maxExt = 0x8008;
  const colorAttachment0 = constant(gl1, "COLOR_ATTACHMENT0");
  const colorAttachment1 = 0x8ce1;
  const colorAttachment15 = 0x8cef;
  const completionStatus = 0x91b1;
  const framebuffer = constant(gl1, "FRAMEBUFFER");
  const renderbuffer = constant(gl1, "RENDERBUFFER");
  const texture2d = constant(gl1, "TEXTURE_2D");
  const vertexShader = constant(gl1, "VERTEX_SHADER");

  // Debug renderer info stays hidden until WEBGL_debug_renderer_info is enabled.
  expect(gl1.getParameter(unmaskedVendor)).toBeNull();
  expect(gl1.getError()).toBe(invalidEnum);
  expect(gl1.getParameter(unmaskedRenderer)).toBeNull();
  expect(gl1.getError()).toBe(invalidEnum);
  gl1.getExtension("WEBGL_debug_renderer_info");
  expect(gl1.getParameter(unmaskedVendor)).toBe("Kitesurf");
  expect(gl1.getParameter(unmaskedRenderer)).toBe("Kitesurf Software WebGL");

  // VERTEX_ARRAY_BINDING is core only in WebGL 2; WebGL 1 needs OES_vertex_array_object.
  expect(gl1.getParameter(vaoBinding)).toBeNull();
  expect(gl1.getError()).toBe(invalidEnum);
  gl1.getExtension("OES_vertex_array_object");
  gl1.getParameter(vaoBinding);
  expect(gl1.getError()).toBe(noError);
  gl2.getParameter(vaoBinding);
  expect(gl2.getError()).toBe(noError);

  // VERTEX_ATTRIB_ARRAY_DIVISOR is core only in WebGL 2; WebGL 1 needs ANGLE_instanced_arrays.
  expect(gl1.getVertexAttrib(0, attribDivisor)).toBeNull();
  expect(gl1.getError()).toBe(invalidEnum);
  gl1.getExtension("ANGLE_instanced_arrays");
  expect(gl1.getVertexAttrib(0, attribDivisor)).toBe(0);
  expect(gl1.getError()).toBe(noError);
  expect(gl2.getVertexAttrib(0, attribDivisor)).toBe(0);
  expect(gl2.getError()).toBe(noError);

  // MIN_EXT/MAX_EXT blend equations need EXT_blend_minmax in WebGL 1.
  gl1.blendEquation(minExt);
  expect(gl1.getError()).toBe(invalidEnum);
  gl1.blendEquationSeparate(constant(gl1, "FUNC_ADD"), maxExt);
  expect(gl1.getError()).toBe(invalidEnum);
  gl1.getExtension("EXT_blend_minmax");
  gl1.blendEquation(minExt);
  expect(gl1.getError()).toBe(noError);
  gl1.blendEquationSeparate(minExt, maxExt);
  expect(gl1.getError()).toBe(noError);
  gl2.blendEquation(minExt);
  expect(gl2.getError()).toBe(noError);

  // COLOR_ATTACHMENT1..15 need WEBGL_draw_buffers in WebGL 1 and are core in WebGL 2.
  gl1.framebufferTexture2D(framebuffer, colorAttachment1, texture2d, null, 0);
  expect(gl1.getError()).toBe(invalidEnum);
  gl1.framebufferRenderbuffer(framebuffer, colorAttachment1, renderbuffer, null);
  expect(gl1.getError()).toBe(invalidEnum);
  gl1.framebufferTexture2D(framebuffer, colorAttachment0, texture2d, null, 0);
  expect(gl1.getError()).toBe(noError);
  const drawBuffers = gl1.getExtension("WEBGL_draw_buffers") as Record<string, unknown>;
  expect(drawBuffers.COLOR_ATTACHMENT0_WEBGL).toBe(0x8ce0);
  expect(drawBuffers.COLOR_ATTACHMENT1_WEBGL).toBe(0x8ce1);
  expect(drawBuffers.COLOR_ATTACHMENT15_WEBGL).toBe(0x8cef);
  expect(drawBuffers.DRAW_BUFFER0_WEBGL).toBe(0x8825);
  expect(drawBuffers.DRAW_BUFFER15_WEBGL).toBe(0x8834);
  gl1.framebufferTexture2D(framebuffer, colorAttachment1, texture2d, null, 0);
  expect(gl1.getError()).toBe(noError);
  gl1.framebufferRenderbuffer(framebuffer, colorAttachment1, renderbuffer, null);
  expect(gl1.getError()).toBe(noError);
  gl2.framebufferTexture2D(framebuffer, colorAttachment15, texture2d, null, 0);
  expect(gl2.getError()).toBe(noError);

  const srgb = gl1.getExtension("EXT_sRGB") as Record<string, unknown>;
  expect(srgb.SRGB_EXT).toBe(0x8c40);
  expect(srgb.FRAMEBUFFER_ATTACHMENT_COLOR_ENCODING_EXT).toBe(0x8210);

  // COMPLETION_STATUS_KHR stays rejected unless KHR_parallel_shader_compile is enabled.
  const shader = gl1.createShader(vertexShader);
  const program = gl1.createProgram();
  if (!shader || !program) throw new Error("object creation failed");
  expect(gl1.getShaderParameter(shader, completionStatus)).toBeNull();
  expect(gl1.getError()).toBe(invalidEnum);
  expect(gl1.getProgramParameter(program, completionStatus)).toBeNull();
  expect(gl1.getError()).toBe(invalidEnum);
});

it("validates compressedTexImage2D and compressedTexSubImage2D data arguments", () => {
  const gl1 = webgl1Context();
  const gl2 = context();
  const invalidEnum = constant(gl1, "INVALID_ENUM");
  const noError = constant(gl1, "NO_ERROR");
  const bytes = new Uint8Array(4);

  expect(() => gl1.compressedTexImage2D(0, 0, 0, 1, 1, 0, null)).toThrow(TypeError);
  expect(() => gl1.compressedTexImage2D(0, 0, 0, 1, 1, 0, undefined)).toThrow(TypeError);
  expect(() => gl1.compressedTexImage2D(0, 0, 0, 1, 1, 0, "x")).toThrow(TypeError);
  expect(() => gl1.compressedTexSubImage2D(0, 0, 0, 0, 1, 1, 0, null)).toThrow(TypeError);
  expect(() => gl1.compressedTexSubImage2D(0, 0, 0, 0, 1, 1, 0, "x")).toThrow(TypeError);

  gl1.compressedTexImage2D(0, 0, 0, 1, 1, 0, bytes);
  expect(gl1.getError()).toBe(invalidEnum);
  gl1.compressedTexSubImage2D(0, 0, 0, 0, 1, 1, 0, bytes);
  expect(gl1.getError()).toBe(invalidEnum);
  expect(gl1.getError()).toBe(noError);

  // WebGL 2's PBO overload passes numeric imageSize and offset instead of a view.
  gl2.compressedTexImage2D(0, 0, 0, 1, 1, 0, 16, 0);
  expect(gl2.getError()).toBe(invalidEnum);
  gl2.compressedTexSubImage2D(0, 0, 0, 0, 1, 1, 0, 16, 0);
  expect(gl2.getError()).toBe(invalidEnum);
  expect(() => gl2.compressedTexImage2D(0, 0, 0, 1, 1, 0, null, 0)).toThrow(TypeError);
});

it("advertises and returns the compressed texture extensions in both WebGL versions", () => {
  const gl1 = webgl1Context();
  const gl2 = context();
  const expected: Record<string, Record<string, number>> = {
    WEBGL_compressed_texture_s3tc: {
      COMPRESSED_RGB_S3TC_DXT1_EXT: 0x83f0,
      COMPRESSED_RGBA_S3TC_DXT1_EXT: 0x83f1,
      COMPRESSED_RGBA_S3TC_DXT3_EXT: 0x83f2,
      COMPRESSED_RGBA_S3TC_DXT5_EXT: 0x83f3,
    },
    WEBGL_compressed_texture_s3tc_srgb: {
      COMPRESSED_SRGB_S3TC_DXT1_EXT: 0x8c4c,
      COMPRESSED_SRGB_ALPHA_S3TC_DXT1_EXT: 0x8c4d,
      COMPRESSED_SRGB_ALPHA_S3TC_DXT3_EXT: 0x8c4e,
      COMPRESSED_SRGB_ALPHA_S3TC_DXT5_EXT: 0x8c4f,
    },
    EXT_texture_compression_rgtc: {
      COMPRESSED_RED_RGTC1_EXT: 0x8dbb,
      COMPRESSED_SIGNED_RED_RGTC1_EXT: 0x8dbc,
      COMPRESSED_RED_GREEN_RGTC2_EXT: 0x8dbd,
      COMPRESSED_SIGNED_RED_GREEN_RGTC2_EXT: 0x8dbe,
    },
  };

  for (const gl of [gl1, gl2]) {
    expect(gl.getSupportedExtensions()).toEqual(expect.arrayContaining(Object.keys(expected)));
    for (const [name, constants] of Object.entries(expected)) {
      const ext = gl.getExtension(name) as Record<string, number> | null;
      if (!ext) throw new Error(`missing ${name}`);
      expect(ext).toEqual(constants);
    }
  }
});

it("encodes compressedTex commands for every WebGL 2 overload", () => {
  const gl = context();
  const s3tc = gl.getExtension("WEBGL_compressed_texture_s3tc") as Record<string, number> | null;
  if (!s3tc) throw new Error("missing WEBGL_compressed_texture_s3tc");
  const format = s3tc.COMPRESSED_RGBA_S3TC_DXT1_EXT;
  const texture2d = constant(gl, "TEXTURE_2D");
  const texture3d = constant(gl, "TEXTURE_3D");
  const noError = constant(gl, "NO_ERROR");
  const payload = new Uint8Array([1, 2, 3, 4, 5, 6, 7, 8]);
  const viewOf = (bytes: Uint8Array): DataView =>
    new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const flushExec = (): Uint8Array => {
    gl.flush();
    expect(bridge.execs).toHaveLength(1);
    const bytes = bridge.execs[0];
    bridge.execs.length = 0;
    return bytes;
  };

  gl.compressedTexImage2D(texture2d, 1, format, 4, 2, 0, payload);
  let bytes = flushExec();
  let view = viewOf(bytes);
  expect(bytes[0]).toBe(WEBGL_CMD_OP.COMPRESSED_TEX_IMAGE_2D);
  expect(view.getUint32(1, true)).toBe(texture2d);
  expect(view.getInt32(5, true)).toBe(1);
  expect(view.getUint32(9, true)).toBe(format);
  expect(view.getInt32(13, true)).toBe(4);
  expect(view.getInt32(17, true)).toBe(2);
  expect(view.getInt32(21, true)).toBe(0);
  expect(bytes[25]).toBe(0);
  expect(view.getUint32(26, true)).toBe(payload.length);
  expect([...bytes.subarray(30)]).toEqual([...payload]);
  expect(bytes).toHaveLength(30 + payload.length);

  gl.compressedTexImage2D(texture2d, 1, format, 4, 2, 0, 16, 12);
  bytes = flushExec();
  view = viewOf(bytes);
  expect(bytes[0]).toBe(WEBGL_CMD_OP.COMPRESSED_TEX_IMAGE_2D);
  expect(bytes[25]).toBe(1);
  expect(view.getInt32(26, true)).toBe(16);
  expect(view.getUint32(30, true)).toBe(12);
  expect(bytes).toHaveLength(34);

  gl.compressedTexSubImage2D(texture2d, 1, 2, 3, 4, 2, format, payload);
  bytes = flushExec();
  view = viewOf(bytes);
  expect(bytes[0]).toBe(WEBGL_CMD_OP.COMPRESSED_TEX_SUB_IMAGE_2D);
  expect(view.getUint32(1, true)).toBe(texture2d);
  expect(view.getInt32(5, true)).toBe(1);
  expect(view.getInt32(9, true)).toBe(2);
  expect(view.getInt32(13, true)).toBe(3);
  expect(view.getInt32(17, true)).toBe(4);
  expect(view.getInt32(21, true)).toBe(2);
  expect(view.getUint32(25, true)).toBe(format);
  expect(bytes[29]).toBe(0);
  expect(view.getUint32(30, true)).toBe(payload.length);
  expect([...bytes.subarray(34)]).toEqual([...payload]);
  expect(bytes).toHaveLength(34 + payload.length);

  gl.compressedTexSubImage2D(texture2d, 1, 2, 3, 4, 2, format, 12, 20);
  bytes = flushExec();
  view = viewOf(bytes);
  expect(bytes[0]).toBe(WEBGL_CMD_OP.COMPRESSED_TEX_SUB_IMAGE_2D);
  expect(bytes[29]).toBe(1);
  expect(view.getInt32(30, true)).toBe(12);
  expect(view.getUint32(34, true)).toBe(20);
  expect(bytes).toHaveLength(38);

  gl.compressedTexImage3D(texture3d, 1, format, 4, 2, 3, 0, payload);
  bytes = flushExec();
  view = viewOf(bytes);
  expect(bytes[0]).toBe(WEBGL_CMD_OP.COMPRESSED_TEX_IMAGE_3D);
  expect(view.getUint32(1, true)).toBe(texture3d);
  expect(view.getInt32(5, true)).toBe(1);
  expect(view.getUint32(9, true)).toBe(format);
  expect(view.getInt32(13, true)).toBe(4);
  expect(view.getInt32(17, true)).toBe(2);
  expect(view.getInt32(21, true)).toBe(3);
  expect(view.getInt32(25, true)).toBe(0);
  expect(bytes[29]).toBe(0);
  expect(view.getUint32(30, true)).toBe(payload.length);
  expect([...bytes.subarray(34)]).toEqual([...payload]);
  expect(bytes).toHaveLength(34 + payload.length);

  gl.compressedTexImage3D(texture3d, 1, format, 4, 2, 3, 0, 16, 8);
  bytes = flushExec();
  view = viewOf(bytes);
  expect(bytes[0]).toBe(WEBGL_CMD_OP.COMPRESSED_TEX_IMAGE_3D);
  expect(bytes[29]).toBe(1);
  expect(view.getInt32(30, true)).toBe(16);
  expect(view.getUint32(34, true)).toBe(8);
  expect(bytes).toHaveLength(38);

  gl.compressedTexSubImage3D(texture3d, 1, 2, 3, 4, 4, 2, 3, format, payload);
  bytes = flushExec();
  view = viewOf(bytes);
  expect(bytes[0]).toBe(WEBGL_CMD_OP.COMPRESSED_TEX_SUB_IMAGE_3D);
  expect(view.getUint32(1, true)).toBe(texture3d);
  expect(view.getInt32(5, true)).toBe(1);
  expect(view.getInt32(9, true)).toBe(2);
  expect(view.getInt32(13, true)).toBe(3);
  expect(view.getInt32(17, true)).toBe(4);
  expect(view.getInt32(21, true)).toBe(4);
  expect(view.getInt32(25, true)).toBe(2);
  expect(view.getInt32(29, true)).toBe(3);
  expect(view.getUint32(33, true)).toBe(format);
  expect(bytes[37]).toBe(0);
  expect(view.getUint32(38, true)).toBe(payload.length);
  expect([...bytes.subarray(42)]).toEqual([...payload]);
  expect(bytes).toHaveLength(42 + payload.length);

  gl.compressedTexSubImage3D(texture3d, 1, 2, 3, 4, 4, 2, 3, format, 12, 24);
  bytes = flushExec();
  view = viewOf(bytes);
  expect(bytes[0]).toBe(WEBGL_CMD_OP.COMPRESSED_TEX_SUB_IMAGE_3D);
  expect(bytes[37]).toBe(1);
  expect(view.getInt32(38, true)).toBe(12);
  expect(view.getUint32(42, true)).toBe(24);
  expect(bytes).toHaveLength(46);
  expect(gl.getError()).toBe(noError);
});

it("honors WebGL 2 compressed texture source ranges and PBO offset limits", () => {
  const gl = context();
  const s3tc = gl.getExtension("WEBGL_compressed_texture_s3tc") as Record<string, number> | null;
  if (!s3tc) throw new Error("missing WEBGL_compressed_texture_s3tc");
  const format = s3tc.COMPRESSED_RGBA_S3TC_DXT3_EXT;
  const srgbFormat = 0x8c4c;
  const texture2d = constant(gl, "TEXTURE_2D");
  const texture3d = constant(gl, "TEXTURE_3D");
  const invalidEnum = constant(gl, "INVALID_ENUM");
  const invalidValue = constant(gl, "INVALID_VALUE");
  const invalidOperation = constant(gl, "INVALID_OPERATION");
  const noError = constant(gl, "NO_ERROR");
  const bytes = new Uint8Array(16);
  for (let i = 0; i < bytes.length; i++) bytes[i] = i + 1;
  const words = new Uint32Array(bytes.buffer);
  const flushOne = (): Uint8Array => {
    gl.flush();
    expect(bridge.execs).toHaveLength(1);
    const exec = bridge.execs[0];
    bridge.execs.length = 0;
    return exec;
  };
  const payloadOf = (exec: Uint8Array): Uint8Array => {
    const view = new DataView(exec.buffer, exec.byteOffset, exec.byteLength);
    const sub = exec[0] === WEBGL_CMD_OP.COMPRESSED_TEX_SUB_IMAGE_2D;
    const start = sub ? 34 : 30;
    const length = view.getUint32(start - 4, true);
    return exec.subarray(start, start + length);
  };

  gl.compressedTexImage2D(texture2d, 0, format, 4, 2, 0, words, 1, 2);
  expect([...payloadOf(flushOne())]).toEqual([5, 6, 7, 8, 9, 10, 11, 12]);
  gl.compressedTexImage2D(texture2d, 0, format, 4, 2, 0, words, 2);
  expect([...payloadOf(flushOne())]).toEqual([9, 10, 11, 12, 13, 14, 15, 16]);
  gl.compressedTexImage2D(texture2d, 0, format, 4, 2, 0, words, 3, 0);
  expect([...payloadOf(flushOne())]).toEqual([13, 14, 15, 16]);
  gl.compressedTexImage2D(texture2d, 0, format, 4, 2, 0, words, Number.NaN, 0);
  expect([...payloadOf(flushOne())]).toEqual([...bytes]);
  gl.compressedTexSubImage2D(texture2d, 0, 0, 0, 4, 2, format, words, 1, 2);
  expect([...payloadOf(flushOne())]).toEqual([5, 6, 7, 8, 9, 10, 11, 12]);
  expect(gl.getError()).toBe(noError);

  gl.compressedTexImage2D(texture2d, 0, format, 4, 2, 0, words, 17);
  expect(gl.getError()).toBe(invalidValue);
  gl.compressedTexImage2D(texture2d, 0, format, 4, 2, 0, words, 12, 8);
  expect(gl.getError()).toBe(invalidValue);
  gl.compressedTexImage2D(texture2d, 0, format, 4, 2, 0, words, -1);
  expect(gl.getError()).toBe(invalidValue);
  gl.compressedTexImage2D(texture2d, 0, format, 4, 2, 0, words, 0, -1);
  expect(gl.getError()).toBe(invalidValue);
  gl.compressedTexSubImage2D(texture2d, 0, 0, 0, 4, 2, format, words, 1, 99);
  expect(gl.getError()).toBe(invalidValue);
  gl.compressedTexImage3D(texture3d, 0, format, 4, 2, 1, 0, words, 17);
  expect(gl.getError()).toBe(invalidValue);

  gl.compressedTexImage2D(texture2d, 0, format, 4, 2, 0, 16, -1);
  expect(gl.getError()).toBe(invalidValue);
  gl.compressedTexImage2D(texture2d, 0, format, 4, 2, 0, 16, 0x1_0000_0000);
  expect(gl.getError()).toBe(invalidOperation);
  gl.compressedTexSubImage3D(texture3d, 0, 0, 0, 0, 1, 1, 1, format, 16, 0x1_0000_0000);
  expect(gl.getError()).toBe(invalidOperation);

  gl.compressedTexImage2D(texture2d, 0, srgbFormat, 4, 2, 0, bytes);
  expect(gl.getError()).toBe(invalidEnum);
  gl.compressedTexImage3D(texture3d, 0, srgbFormat, 4, 2, 1, 0, bytes);
  expect(gl.getError()).toBe(invalidEnum);
  gl.compressedTexSubImage3D(texture3d, 0, 0, 0, 0, 1, 1, 1, srgbFormat, bytes);
  expect(gl.getError()).toBe(invalidEnum);
  gl.flush();
  expect(bridge.execs).toHaveLength(0);
});

it("encodes compressedTex commands on WebGL 1 and ignores extra source arguments", () => {
  const gl = webgl1Context();
  const texture2d = constant(gl, "TEXTURE_2D");
  const invalidEnum = constant(gl, "INVALID_ENUM");
  const noError = constant(gl, "NO_ERROR");
  const payload = new Uint8Array([9, 8, 7, 6]);
  bridge.execs.length = 0;

  gl.compressedTexImage2D(texture2d, 0, 0x83f0, 4, 4, 0, payload);
  expect(gl.getError()).toBe(invalidEnum);
  gl.flush();
  expect(bridge.execs).toHaveLength(0);

  gl.getExtension("WEBGL_compressed_texture_s3tc");
  gl.compressedTexImage2D(texture2d, 2, 0x83f0, 4, 4, 0, payload, 1, 2);
  gl.compressedTexSubImage2D(texture2d, 2, 1, 2, 4, 4, 0x83f0, payload);
  gl.flush();
  expect(bridge.execs).toHaveLength(1);
  const bytes = bridge.execs[0];
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  expect(bytes[0]).toBe(WEBGL_CMD_OP.COMPRESSED_TEX_IMAGE_2D);
  expect(view.getUint32(26, true)).toBe(payload.length);
  expect([...bytes.subarray(30, 34)]).toEqual([9, 8, 7, 6]);
  expect(bytes[34]).toBe(WEBGL_CMD_OP.COMPRESSED_TEX_SUB_IMAGE_2D);
  expect(view.getUint32(64, true)).toBe(payload.length);
  expect([...bytes.subarray(68, 72)]).toEqual([9, 8, 7, 6]);
  expect(bytes).toHaveLength(30 + payload.length + 34 + payload.length);
  expect(gl.getError()).toBe(noError);
});

it("rejects invalid bind targets per WebGL version without forwarding commands", () => {
  const gl1 = webgl1Context();
  const gl2 = context();
  const invalidEnum = constant(gl1, "INVALID_ENUM");
  const noError = constant(gl1, "NO_ERROR");
  const framebufferTarget = constant(gl1, "FRAMEBUFFER");
  const texture2d = constant(gl1, "TEXTURE_2D");
  const textureCube = constant(gl1, "TEXTURE_CUBE_MAP");
  const readFramebuffer = constant(gl2, "READ_FRAMEBUFFER");
  const drawFramebuffer = constant(gl2, "DRAW_FRAMEBUFFER");
  const texture3d = constant(gl2, "TEXTURE_3D");
  const texture2dArray = constant(gl2, "TEXTURE_2D_ARRAY");
  const rejected = gl1.createTexture();
  const accepted = gl1.createTexture();
  if (!rejected || !accepted) throw new Error("texture creation failed");
  bridge.execs.length = 0;

  gl1.bindFramebuffer(readFramebuffer, null);
  expect(gl1.getError()).toBe(invalidEnum);
  gl1.bindFramebuffer(drawFramebuffer, null);
  expect(gl1.getError()).toBe(invalidEnum);
  gl1.bindFramebuffer(0xdead, null);
  expect(gl1.getError()).toBe(invalidEnum);
  gl1.bindTexture(texture3d, rejected);
  expect(gl1.getError()).toBe(invalidEnum);
  gl1.bindTexture(texture2dArray, rejected);
  expect(gl1.getError()).toBe(invalidEnum);
  gl1.bindTexture(0xdead, rejected);
  expect(gl1.getError()).toBe(invalidEnum);
  expect(gl1.isTexture(rejected)).toBe(false);
  gl1.flush();
  expect(bridge.execs).toHaveLength(0);

  // Negative controls: valid targets reach Rust, and WebGL 2 accepts its extra targets.
  gl1.bindFramebuffer(framebufferTarget, null);
  gl1.bindTexture(texture2d, accepted);
  gl1.bindTexture(textureCube, null);
  gl2.bindFramebuffer(readFramebuffer, null);
  gl2.bindFramebuffer(drawFramebuffer, null);
  gl2.bindTexture(texture3d, null);
  gl2.bindTexture(texture2dArray, null);
  gl1.flush();
  gl2.flush();
  expect(gl1.getError()).toBe(noError);
  expect(gl2.getError()).toBe(noError);
  expect(gl1.isTexture(accepted)).toBe(true);
  expect(bridge.execs.length).toBeGreaterThanOrEqual(2);
});

it("validates bufferData arguments, tracks BUFFER_USAGE, and validates getBufferParameter", () => {
  const gl1 = webgl1Context();
  const gl2 = context();
  const invalidEnum = constant(gl1, "INVALID_ENUM");
  const invalidValue = constant(gl1, "INVALID_VALUE");
  const invalidOperation = constant(gl1, "INVALID_OPERATION");
  const noError = constant(gl1, "NO_ERROR");
  const arrayBuffer = constant(gl1, "ARRAY_BUFFER");
  const elementBuffer = constant(gl1, "ELEMENT_ARRAY_BUFFER");
  const uniformBuffer = constant(gl2, "UNIFORM_BUFFER");
  const staticDraw = constant(gl1, "STATIC_DRAW");
  const dynamicDraw = constant(gl1, "DYNAMIC_DRAW");
  const streamDraw = constant(gl1, "STREAM_DRAW");
  const staticRead = constant(gl2, "STATIC_READ");
  const dynamicCopy = constant(gl2, "DYNAMIC_COPY");
  const bufferSize = constant(gl1, "BUFFER_SIZE");
  const bufferUsage = constant(gl1, "BUFFER_USAGE");

  // Invalid usage and data are rejected before any command is queued.
  gl1.bufferData(arrayBuffer, new Uint8Array(4), 0xdead);
  expect(gl1.getError()).toBe(invalidEnum);
  gl1.bufferData(arrayBuffer, new Uint8Array(4), staticRead);
  expect(gl1.getError()).toBe(invalidEnum);
  gl1.bufferData(arrayBuffer, null, staticDraw);
  expect(gl1.getError()).toBe(invalidValue);
  gl1.bufferData(arrayBuffer, undefined, staticDraw);
  expect(gl1.getError()).toBe(invalidValue);
  gl1.bufferData(arrayBuffer, -4, staticDraw);
  expect(gl1.getError()).toBe(invalidValue);
  gl1.bufferData(arrayBuffer, Number.NaN, staticDraw);
  expect(gl1.getError()).toBe(invalidValue);
  gl1.bufferData(arrayBuffer, Number.POSITIVE_INFINITY, staticDraw);
  expect(gl1.getError()).toBe(invalidValue);
  gl1.flush();
  expect(bridge.execs).toHaveLength(0);

  const buffer = gl1.createBuffer();
  if (!buffer) throw new Error("buffer creation failed");
  gl1.bindBuffer(arrayBuffer, buffer);
  gl1.bufferData(arrayBuffer, 0, staticDraw);
  expect(gl1.getError()).toBe(noError);
  expect(gl1.getBufferParameter(arrayBuffer, bufferUsage)).toBe(staticDraw);
  gl1.bufferData(arrayBuffer, new Uint8Array(4), dynamicDraw);
  expect(gl1.getError()).toBe(noError);
  bridge.getBufferParameter = (_nodeId, _target, pname) => (pname === bufferSize ? 4 : 0);
  expect(gl1.getBufferParameter(arrayBuffer, bufferSize)).toBe(4);
  gl1.bufferData(arrayBuffer, 0, streamDraw);
  expect(gl1.getBufferParameter(arrayBuffer, bufferUsage)).toBe(streamDraw);

  // WebGL 2 accepts the extra usage hints and buffer targets.
  const buffer2 = gl2.createBuffer();
  if (!buffer2) throw new Error("buffer creation failed");
  gl2.bindBuffer(arrayBuffer, buffer2);
  gl2.bufferData(arrayBuffer, new Uint8Array(2), staticRead);
  expect(gl2.getError()).toBe(noError);
  expect(gl2.getBufferParameter(arrayBuffer, bufferUsage)).toBe(staticRead);
  gl2.bufferData(arrayBuffer, 6, dynamicCopy);
  expect(gl2.getError()).toBe(noError);
  expect(gl2.getBufferParameter(arrayBuffer, bufferUsage)).toBe(dynamicCopy);

  // Error paths: invalid target/pname, missing binding, and WebGL 1 target gating.
  expect(gl1.getBufferParameter(0xdead, bufferSize)).toBeNull();
  expect(gl1.getError()).toBe(invalidEnum);
  expect(gl1.getBufferParameter(arrayBuffer, 0xdead)).toBeNull();
  expect(gl1.getError()).toBe(invalidEnum);
  expect(gl1.getBufferParameter(elementBuffer, bufferUsage)).toBeNull();
  expect(gl1.getError()).toBe(invalidOperation);
  expect(gl1.getBufferParameter(uniformBuffer, bufferUsage)).toBeNull();
  expect(gl1.getError()).toBe(invalidEnum);
  expect(gl2.getBufferParameter(uniformBuffer, bufferUsage)).toBeNull();
  expect(gl2.getError()).toBe(invalidOperation);
  gl2.bindBuffer(uniformBuffer, buffer2);
  gl2.bufferData(uniformBuffer, new Uint8Array(4), staticRead);
  expect(gl2.getBufferParameter(uniformBuffer, bufferUsage)).toBe(staticRead);

  // Negative control: a valid element-array binding reports BUFFER_SIZE and usage.
  const element = gl1.createBuffer();
  if (!element) throw new Error("buffer creation failed");
  gl1.bindBuffer(elementBuffer, element);
  gl1.bufferData(elementBuffer, new Uint8Array(6), staticDraw);
  bridge.getBufferParameter = (_nodeId, _target, pname) => (pname === bufferSize ? 6 : 0);
  expect(gl1.getBufferParameter(elementBuffer, bufferSize)).toBe(6);
  expect(gl1.getBufferParameter(elementBuffer, bufferUsage)).toBe(staticDraw);
});

it("returns null from getBufferParameter when the context is lost", () => {
  const { canvas } = canvasWithEvents(13);
  const ctx = makeWebGLContext(canvas, "webgl2", {});
  if (!ctx) throw new Error("context creation failed");
  const arrayBuffer = constant(ctx, "ARRAY_BUFFER");
  const buffer = ctx.createBuffer();
  if (!buffer) throw new Error("buffer creation failed");
  ctx.bindBuffer(arrayBuffer, buffer);
  ctx.bufferData(arrayBuffer, new Uint8Array(4), constant(ctx, "STATIC_DRAW"));
  vi.useFakeTimers();
  try {
    ctx.forceContextLoss();
    expect(ctx.getBufferParameter(arrayBuffer, constant(ctx, "BUFFER_SIZE"))).toBeNull();
  } finally {
    vi.clearAllTimers();
    vi.useRealTimers();
  }
});

it("validates getUniformLocation program ownership, name length, and errors", () => {
  const gl1 = webgl1Context();
  const gl2 = context();
  const invalidValue = constant(gl1, "INVALID_VALUE");
  const invalidOperation = constant(gl1, "INVALID_OPERATION");
  const noError = constant(gl1, "NO_ERROR");
  const unlinked = gl1.createProgram();
  const deleted = createLinkedProgram(gl1);
  const valid = createLinkedProgram(gl1);
  const foreign = createLinkedProgram(gl2);
  if (!unlinked) throw new Error("program creation failed");
  gl1.deleteProgram(deleted);

  expect(gl1.getUniformLocation(valid, "u_color")).not.toBeNull();
  expect(gl1.getError()).toBe(noError);
  expect(gl1.getUniformLocation(valid, "u_absent")).not.toBeNull();
  expect(gl1.getError()).toBe(noError);

  const callsBefore = bridge.uniformLocationCalls.length;
  expect(gl1.getUniformLocation(valid, "gl_ignored")).toBeNull();
  expect(gl1.getError()).toBe(noError);
  expect(bridge.uniformLocationCalls.length).toBe(callsBefore);

  expect(gl1.getUniformLocation(deleted, "u_color")).toBeNull();
  expect(gl1.getError()).toBe(invalidValue);
  expect(gl1.getUniformLocation(foreign, "u_color")).toBeNull();
  expect(gl1.getError()).toBe(invalidOperation);
  expect(gl1.getUniformLocation(unlinked, "u_color")).toBeNull();
  expect(gl1.getError()).toBe(invalidOperation);
  expect(() => gl1.getUniformLocation(null, "u_color")).toThrow(TypeError);
  expect(gl1.getError()).toBe(noError);
  expect(gl1.getUniformLocation(valid, "a".repeat(256))).not.toBeNull();
  expect(gl1.getError()).toBe(noError);
  expect(gl1.getUniformLocation(valid, "a".repeat(257))).toBeNull();
  expect(gl1.getError()).toBe(invalidValue);
  expect(gl2.getUniformLocation(foreign, "a".repeat(1024))).not.toBeNull();
  expect(gl2.getError()).toBe(noError);
  expect(gl2.getUniformLocation(foreign, "a".repeat(1025))).toBeNull();
  expect(gl2.getError()).toBe(invalidValue);
  expect(gl1.getUniformLocation(valid, "u_\u00e0")).toBeNull();
  expect(gl1.getError()).toBe(invalidValue);
});

it("rejects uniform setters for non-current, foreign, and relinked locations", () => {
  const gl1 = webgl1Context();
  const gl2 = context();
  const invalidOperation = constant(gl1, "INVALID_OPERATION");
  const invalidValue = constant(gl1, "INVALID_VALUE");
  const noError = constant(gl1, "NO_ERROR");
  const program = createLinkedProgram(gl1);
  const other = createLinkedProgram(gl1);
  const location = gl1.getUniformLocation(program, "u");
  if (!location) throw new Error("uniform setup failed");
  bridge.execs.length = 0;

  // Null and undefined locations are silent no-ops.
  gl1.uniform1f(null, 1);
  gl1.uniform1f(undefined, 1);
  expect(gl1.getError()).toBe(noError);
  gl1.flush();
  expect(bridge.execs).toHaveLength(0);

  // A location from a non-current program is INVALID_OPERATION.
  gl1.useProgram(other);
  gl1.flush();
  bridge.execs.length = 0;
  gl1.uniform1f(location, 1);
  expect(gl1.getError()).toBe(invalidOperation);
  gl1.flush();
  expect(bridge.execs).toHaveLength(0);

  // With the owning program current the setter encodes.
  gl1.useProgram(program);
  gl1.flush();
  bridge.execs.length = 0;
  gl1.uniform1f(location, 2);
  expect(gl1.getError()).toBe(noError);
  gl1.flush();
  expect(bridge.execs).toHaveLength(1);
  expect(bridge.execs[0][0]).toBe(WEBGL_CMD_OP.UNIFORM1FV);

  // A foreign-context location is rejected before the current-program check.
  const foreignProgram = createLinkedProgram(gl2);
  const foreignLocation = gl2.getUniformLocation(foreignProgram, "u");
  if (!foreignLocation) throw new Error("uniform setup failed");
  gl1.flush();
  bridge.execs.length = 0;
  gl1.uniform1f(foreignLocation, 3);
  expect(gl1.getError()).toBe(invalidOperation);
  gl1.flush();
  expect(bridge.execs).toHaveLength(0);

  // WebGL 1 rejects matrix transpose before encoding.
  gl1.uniformMatrix4fv(location, true, new Float32Array(16));
  expect(gl1.getError()).toBe(invalidValue);
  gl1.flush();
  expect(bridge.execs).toHaveLength(0);
  gl1.uniformMatrix4fv(location, false, new Float32Array(16));
  expect(gl1.getError()).toBe(noError);
  gl1.flush();

  // Relinking invalidates old locations for both setters and getUniform.
  gl1.linkProgram(program);
  gl1.useProgram(program);
  gl1.flush();
  bridge.execs.length = 0;
  gl1.uniform1f(location, 4);
  expect(gl1.getError()).toBe(invalidOperation);
  gl1.flush();
  expect(bridge.execs).toHaveLength(0);
  bridge.getUniform = () => new Float32Array([1, 2, 3, 4]);
  expect(gl1.getUniform(program, location)).toBeNull();
  expect(gl1.getError()).toBe(invalidOperation);

  // Negative control: a fresh location from the relinked program works again, and
  // getUniform still works while a different program is current.
  gl1.useProgram(program);
  gl1.flush();
  bridge.execs.length = 0;
  const fresh = gl1.getUniformLocation(program, "u");
  if (!fresh) throw new Error("uniform setup failed");
  gl1.uniform1f(fresh, 5);
  expect(gl1.getError()).toBe(noError);
  gl1.flush();
  expect(bridge.execs).toHaveLength(1);
  expect(bridge.execs[0][0]).toBe(WEBGL_CMD_OP.UNIFORM1FV);
  gl1.useProgram(other);
  gl1.flush();
  expect(gl1.getUniform(program, fresh)).toEqual(new Float32Array([1, 2, 3, 4]));
  expect(gl1.getError()).toBe(noError);
});

it("gates vertexAttribPointer types and validates arguments before mutating state", () => {
  const gl1 = webgl1Context();
  const gl2 = context();
  const invalidEnum = constant(gl1, "INVALID_ENUM");
  const invalidValue = constant(gl1, "INVALID_VALUE");
  const invalidOperation = constant(gl1, "INVALID_OPERATION");
  const noError = constant(gl1, "NO_ERROR");
  const float = constant(gl1, "FLOAT");
  const short = constant(gl1, "SHORT");
  const byte = constant(gl1, "BYTE");

  for (const type of [
    constant(gl2, "INT"),
    constant(gl2, "UNSIGNED_INT"),
    constant(gl2, "HALF_FLOAT"),
    constant(gl2, "INT_2_10_10_10_REV"),
    constant(gl2, "UNSIGNED_INT_2_10_10_10_REV"),
  ]) {
    gl1.vertexAttribPointer(0, 2, type, false, 0, 0);
    expect(gl1.getError()).toBe(invalidEnum);
  }
  gl1.vertexAttribPointer(0, 1, 0x140c, false, 0, 0);
  expect(gl1.getError()).toBe(invalidEnum);
  gl1.vertexAttribPointer(0, 0, float, false, 0, 0);
  expect(gl1.getError()).toBe(invalidValue);
  gl1.vertexAttribPointer(0, 5, float, false, 0, 0);
  expect(gl1.getError()).toBe(invalidValue);
  gl1.vertexAttribPointer(0, 2, float, false, 256, 0);
  expect(gl1.getError()).toBe(invalidValue);
  gl1.vertexAttribPointer(0, 2, float, false, -1, 0);
  expect(gl1.getError()).toBe(invalidValue);
  gl1.vertexAttribPointer(0, 2, float, false, 0, -1);
  expect(gl1.getError()).toBe(invalidValue);
  gl1.vertexAttribPointer(0, 2, float, false, 2, 0);
  expect(gl1.getError()).toBe(invalidOperation);
  gl1.vertexAttribPointer(0, 2, float, false, 0, 2);
  expect(gl1.getError()).toBe(invalidOperation);
  gl1.vertexAttribPointer(0, 2, short, false, 2, 1);
  expect(gl1.getError()).toBe(invalidOperation);
  gl1.flush();
  expect(bridge.execs).toHaveLength(0);

  const size = constant(gl1, "VERTEX_ATTRIB_ARRAY_SIZE");
  const typeName = constant(gl1, "VERTEX_ATTRIB_ARRAY_TYPE");
  expect(gl1.getVertexAttrib(0, size)).toBe(4);
  expect(gl1.getVertexAttrib(0, typeName)).toBe(float);

  gl1.vertexAttribPointer(0, 2, short, true, 4, 2);
  expect(gl1.getError()).toBe(noError);
  expect(gl1.getVertexAttrib(0, size)).toBe(2);
  expect(gl1.getVertexAttrib(0, typeName)).toBe(short);
  gl1.flush();
  expect(bridge.execs).toHaveLength(1);
  expect(bridge.execs[0][0]).toBe(WEBGL_CMD_OP.VERTEX_ATTRIB_POINTER);

  // A rejected call after valid state leaves shadow state unchanged and emits nothing.
  bridge.execs.length = 0;
  gl1.vertexAttribPointer(0, 3, float, false, 3, 0);
  expect(gl1.getError()).toBe(invalidOperation);
  expect(gl1.getVertexAttrib(0, size)).toBe(2);
  expect(gl1.getVertexAttrib(0, typeName)).toBe(short);
  gl1.flush();
  expect(bridge.execs).toHaveLength(0);

  // WebGL 2 accepts the extra types and alignment rules.
  gl2.vertexAttribPointer(0, 2, constant(gl2, "HALF_FLOAT"), false, 4, 2);
  expect(gl2.getError()).toBe(noError);
  gl2.vertexAttribPointer(0, 4, constant(gl2, "INT_2_10_10_10_REV"), true, 8, 4);
  expect(gl2.getError()).toBe(noError);
  gl2.vertexAttribPointer(0, 2, byte, false, 1, 1);
  expect(gl2.getError()).toBe(noError);
  gl2.flush();
  expect(bridge.execs).toHaveLength(3);
  expect(bridge.execs.every((exec) => exec[0] === WEBGL_CMD_OP.VERTEX_ATTRIB_POINTER)).toBe(true);
});

it("exposes drawingBufferFormat and color space attributes with validation", () => {
  const gl1 = webgl1Context();
  const gl2 = context();
  expect(gl1.drawingBufferFormat).toBe(0x8058);
  expect(gl2.drawingBufferFormat).toBe(0x8058);
  expect(gl1.drawingBufferColorSpace).toBe("srgb");
  expect(gl1.unpackColorSpace).toBe("srgb");
  gl1.drawingBufferColorSpace = "display-p3";
  expect(gl1.drawingBufferColorSpace).toBe("display-p3");
  gl1.drawingBufferColorSpace = "srgb";
  gl2.unpackColorSpace = "display-p3";
  expect(gl2.unpackColorSpace).toBe("display-p3");
  expect(() => {
    gl1.drawingBufferColorSpace = "rec2020";
  }).toThrow(TypeError);
  expect(gl1.drawingBufferColorSpace).toBe("srgb");
  expect(() => {
    gl1.unpackColorSpace = "p3";
  }).toThrow(TypeError);
  expect(gl1.unpackColorSpace).toBe("srgb");
  expect(() => {
    gl2.drawingBufferColorSpace = 5 as unknown as string;
  }).toThrow(TypeError);

  const keys: string[] = [];
  for (const key in gl1) keys.push(key);
  expect(keys).toEqual(
    expect.arrayContaining(["drawingBufferFormat", "drawingBufferColorSpace", "unpackColorSpace"]),
  );
});

it("validates WebGLContextEvent constructor arguments", () => {
  expect(() => Reflect.construct(WebGLContextEvent, [])).toThrow(TypeError);
  expect(() => Reflect.construct(WebGLContextEvent, ["webglcontextlost", 5])).toThrow(TypeError);
  expect(() => Reflect.construct(WebGLContextEvent, ["webglcontextlost", null])).not.toThrow();
  const event = new WebGLContextEvent("webglcontextlost", { statusMessage: "lost" });
  expect(event.type).toBe("webglcontextlost");
  expect(event.statusMessage).toBe("lost");
  const plain = new WebGLContextEvent("webglcontextrestored");
  expect(plain.statusMessage).toBe("");
});

it("exposes WebGL 1 constants without EXTENSIONS, HALF_FLOAT, or __ks hooks", () => {
  const gl1 = webgl1Context();
  const gl2 = context();
  const keys: string[] = [];
  for (const key in gl1) keys.push(key);
  expect(keys.some((key) => key.startsWith("__ks"))).toBe(false);
  expect("EXTENSIONS" in gl1).toBe(false);
  expect("EXTENSIONS" in WebGLRenderingContext).toBe(false);
  expect("HALF_FLOAT" in gl1).toBe(false);
  expect(Reflect.get(gl2, "HALF_FLOAT")).toBe(0x140b);
  expect(Reflect.get(gl1, "FLOAT")).toBe(0x1406);
  expect(keys).toEqual(expect.arrayContaining(["drawingBufferWidth", "useProgram"]));
});

it("maps bridge parameter None values to null while keeping zero", () => {
  const gl = context();
  const arrayBuffer = constant(gl, "ARRAY_BUFFER");
  const bufferSize = constant(gl, "BUFFER_SIZE");
  const renderbufferTarget = constant(gl, "RENDERBUFFER");
  const rbWidth = constant(gl, "RENDERBUFFER_WIDTH");
  const framebufferTarget = constant(gl, "FRAMEBUFFER");
  const colorAttachment0 = constant(gl, "COLOR_ATTACHMENT0");
  const componentType = 0x8211;
  const buffer = gl.createBuffer();
  const renderbuffer = gl.createRenderbuffer();
  const framebuffer = gl.createFramebuffer();
  if (!buffer || !renderbuffer || !framebuffer) throw new Error("object creation failed");
  gl.bindBuffer(arrayBuffer, buffer);
  gl.bufferData(arrayBuffer, new Uint8Array(4), constant(gl, "STATIC_DRAW"));
  gl.bindRenderbuffer(renderbufferTarget, renderbuffer);
  gl.bindFramebuffer(framebufferTarget, framebuffer);

  bridge.getBufferParameter = () => undefined;
  expect(gl.getBufferParameter(arrayBuffer, bufferSize)).toBeNull();
  bridge.getBufferParameter = () => 0;
  expect(gl.getBufferParameter(arrayBuffer, bufferSize)).toBe(0);
  bridge.getBufferParameter = () => 7;
  expect(gl.getBufferParameter(arrayBuffer, bufferSize)).toBe(7);

  bridge.getRenderbufferParameter = () => undefined;
  expect(gl.getRenderbufferParameter(renderbufferTarget, rbWidth)).toBeNull();
  bridge.getRenderbufferParameter = () => 0;
  expect(gl.getRenderbufferParameter(renderbufferTarget, rbWidth)).toBe(0);

  bridge.getFramebufferAttachmentParameter = () => undefined;
  expect(gl.getFramebufferAttachmentParameter(framebufferTarget, colorAttachment0, componentType)).toBeNull();
  bridge.getFramebufferAttachmentParameter = () => 0;
  expect(gl.getFramebufferAttachmentParameter(framebufferTarget, colorAttachment0, componentType)).toBe(0);
});

it("queues lost events and returns lost-state values until restored", () => {
  const events: string[] = [];
  const canvas = {
    _id: 71,
    width: 4,
    height: 4,
    dispatchEvent(event: unknown): boolean {
      events.push(String(Reflect.get(Object(event), "type")));
      return true;
    },
  };
  const gl = makeWebGLContext(canvas, "webgl", {});
  if (!gl) throw new Error("context creation failed");
  const arrayBuffer = constant(gl, "ARRAY_BUFFER");
  const buffer = gl.createBuffer();
  const renderbuffer = gl.createRenderbuffer();
  const shader = gl.createShader(constant(gl, "VERTEX_SHADER"));
  const program = gl.createProgram();
  if (!buffer || !renderbuffer || !shader || !program) throw new Error("creation failed");
  gl.bindBuffer(arrayBuffer, buffer);
  gl.bindRenderbuffer(constant(gl, "RENDERBUFFER"), renderbuffer);
  gl.bindFramebuffer(constant(gl, "FRAMEBUFFER"), gl.createFramebuffer());
  gl.attachShader(program, shader);
  gl.compileShader(shader);
  gl.shaderSource(shader, "void main() {}");
  const ext = gl.getExtension("WEBGL_lose_context") as {
    loseContext(): void;
    restoreContext(): void;
  } | null;
  if (!ext) throw new Error("missing WEBGL_lose_context");

  vi.useFakeTimers();
  try {
    ext.loseContext();
    expect(gl.isContextLost()).toBe(true);
    expect(events).toEqual([]);
    expect(gl.getError()).toBe(constant(gl, "CONTEXT_LOST_WEBGL"));
    expect(gl.getError()).toBe(constant(gl, "NO_ERROR"));
    expect(gl.checkFramebufferStatus(constant(gl, "FRAMEBUFFER"))).toBe(
      constant(gl, "FRAMEBUFFER_UNSUPPORTED"),
    );
    expect(gl.getAttachedShaders(program)).toBeNull();
    expect(gl.getBufferParameter(arrayBuffer, constant(gl, "BUFFER_SIZE"))).toBeNull();
    expect(gl.getRenderbufferParameter(constant(gl, "RENDERBUFFER"), constant(gl, "RENDERBUFFER_WIDTH"))).toBeNull();
    expect(
      gl.getFramebufferAttachmentParameter(
        constant(gl, "FRAMEBUFFER"),
        constant(gl, "COLOR_ATTACHMENT0"),
        constant(gl, "FRAMEBUFFER_ATTACHMENT_OBJECT_NAME"),
      ),
    ).toBeNull();
    expect(gl.getProgramInfoLog(program)).toBeNull();
    expect(gl.getShaderInfoLog(shader)).toBeNull();
    expect(gl.getShaderSource(shader)).toBeNull();
    expect(gl.getSupportedExtensions()).toBeNull();
    expect(gl.getExtension("OES_texture_float")).toBeNull();

    ext.loseContext();
    expect(gl.getError()).toBe(constant(gl, "INVALID_OPERATION"));
    vi.advanceTimersByTime(0);
    expect(events).toEqual(["webglcontextlost"]);
    ext.restoreContext();
    expect(gl.getError()).toBe(constant(gl, "INVALID_OPERATION"));
    expect(gl.isContextLost()).toBe(true);
  } finally {
    vi.useRealTimers();
  }
});

it("rejects foreign and wrongly typed WebGL objects before forwarding", () => {
  const gl1 = webgl1Context();
  const gl2 = context();
  const arrayBuffer = constant(gl1, "ARRAY_BUFFER");
  const texture2d = constant(gl1, "TEXTURE_2D");
  const bufferA = gl1.createBuffer();
  const bufferB = gl2.createBuffer();
  const framebufferB = gl2.createFramebuffer();
  const renderbufferB = gl2.createRenderbuffer();
  const textureB = gl2.createTexture();
  const shaderB = gl2.createShader(constant(gl2, "VERTEX_SHADER"));
  const programB = gl2.createProgram();
  const programA = gl1.createProgram();
  const shaderA = gl1.createShader(constant(gl1, "VERTEX_SHADER"));
  if (
    !bufferA ||
    !bufferB ||
    !framebufferB ||
    !renderbufferB ||
    !textureB ||
    !shaderB ||
    !programB ||
    !programA ||
    !shaderA
  ) {
    throw new Error("object creation failed");
  }
  const invalidOperation = constant(gl1, "INVALID_OPERATION");
  const noError = constant(gl1, "NO_ERROR");

  expect(() => gl1.compileShader(null)).toThrow(TypeError);
  expect(() => gl1.linkProgram(0)).toThrow(TypeError);
  expect(() => gl1.attachShader(programA, null)).toThrow(TypeError);
  expect(() => gl1.attachShader(programA, textureB)).toThrow(TypeError);
  expect(() => gl1.bindBuffer(arrayBuffer, 0)).toThrow(TypeError);
  expect(() => gl1.bindBuffer(arrayBuffer, textureB)).toThrow(TypeError);
  expect(() => gl1.isBuffer(programA)).toThrow(TypeError);
  expect(gl1.isBuffer(null)).toBe(false);
  expect(gl1.isBuffer(undefined)).toBe(false);
  expect(gl1.isBuffer(bufferB)).toBe(false);
  expect(gl1.getError()).toBe(noError);

  bridge.execs.length = 0;
  gl1.bindBuffer(arrayBuffer, bufferB);
  expect(gl1.getError()).toBe(invalidOperation);
  gl1.bindTexture(texture2d, textureB);
  expect(gl1.getError()).toBe(invalidOperation);
  gl1.bindFramebuffer(constant(gl1, "FRAMEBUFFER"), framebufferB);
  expect(gl1.getError()).toBe(invalidOperation);
  gl1.bindRenderbuffer(constant(gl1, "RENDERBUFFER"), renderbufferB);
  expect(gl1.getError()).toBe(invalidOperation);
  gl1.attachShader(programA, shaderB);
  expect(gl1.getError()).toBe(invalidOperation);
  gl1.compileShader(shaderB);
  expect(gl1.getError()).toBe(invalidOperation);
  gl1.linkProgram(programB);
  expect(gl1.getError()).toBe(invalidOperation);
  gl1.deleteBuffer(bufferB);
  expect(gl1.getError()).toBe(invalidOperation);
  gl1.getActiveAttrib(programB, 0);
  expect(gl1.getError()).toBe(invalidOperation);
  gl1.framebufferTexture2D(
    constant(gl1, "FRAMEBUFFER"),
    constant(gl1, "COLOR_ATTACHMENT0"),
    texture2d,
    textureB,
    0,
  );
  expect(gl1.getError()).toBe(invalidOperation);
  gl1.flush();
  expect(bridge.execs).toHaveLength(0);

  gl1.bindBuffer(arrayBuffer, bufferA);
  expect(gl1.getError()).toBe(noError);
  gl1.deleteBuffer(bufferA);
  expect(gl1.getError()).toBe(noError);
  const deletesBefore = bridge.deleteCalls.length;
  gl1.deleteBuffer(bufferA);
  expect(gl1.getError()).toBe(noError);
  expect(bridge.deleteCalls.length).toBe(deletesBefore);
  gl1.bindBuffer(arrayBuffer, bufferA);
  expect(gl1.getError()).toBe(invalidOperation);
  expect(gl1.isBuffer(bufferA)).toBe(false);
  gl1.bindBuffer(arrayBuffer, null);
  expect(gl1.getError()).toBe(noError);
  expect(() => gl1.getUniformLocation(null, "u")).toThrow(TypeError);
  expect(() => gl1.getUniform(programA, null)).toThrow(TypeError);
});

it("handles zero-sized canvases, clamps drawing buffers, and rejects negative offsets", () => {
  const canvas = { _id: 81, width: 0, height: 0 };
  bridge.bindings.set(0x84e8, 2048);
  const gl = makeWebGLContext(canvas, "webgl", {});
  if (!gl) throw new Error("context creation failed");
  expect(gl.isContextLost()).toBe(false);
  expect(gl.drawingBufferWidth).toBe(1);
  expect(gl.drawingBufferHeight).toBe(1);
  expect(bridge.resizes.at(-1)).toEqual([81, 1, 1]);

  canvas.width = 2;
  expect(gl.drawingBufferWidth).toBe(2);
  canvas.width = 0;
  expect(gl.drawingBufferWidth).toBe(1);
  canvas.width = 8192;
  canvas.height = 8192;
  expect(gl.drawingBufferWidth).toBe(2048);
  expect(gl.drawingBufferHeight).toBe(2048);
  canvas.width = 4;
  canvas.height = 4;
  expect(gl.drawingBufferWidth).toBe(4);
  expect(gl.drawingBufferHeight).toBe(4);

  vi.useFakeTimers();
  try {
    const invalidValue = constant(gl, "INVALID_VALUE");
    bridge.execs.length = 0;
    gl.drawElements(constant(gl, "POINTS"), 0, constant(gl, "UNSIGNED_SHORT"), -1);
    expect(gl.getError()).toBe(invalidValue);
    gl.flush();
    expect(bridge.execs).toHaveLength(0);
    gl.drawElements(constant(gl, "POINTS"), 0, constant(gl, "UNSIGNED_SHORT"), 0);
    gl.flush();
    expect(bridge.execs).toHaveLength(1);
    const gl2 = context();
    gl2.drawElementsInstanced(
      constant(gl2, "POINTS"),
      0,
      constant(gl2, "UNSIGNED_SHORT"),
      -4,
      1,
    );
    expect(gl2.getError()).toBe(constant(gl2, "INVALID_VALUE"));
  } finally {
    vi.clearAllTimers();
    vi.useRealTimers();
    getInternalState().pendingCanvasPushes.clear();
  }
});

it("binds, encodes and deletes WebGL 2 transform feedback objects", () => {
  const gl = context();
  const target = constant(gl, "TRANSFORM_FEEDBACK");
  const binding = constant(gl, "TRANSFORM_FEEDBACK_BINDING");
  const tf = gl.createTransformFeedback();
  if (!tf) throw new Error("createTransformFeedback failed");
  const name = bridge.createIds.at(-1) ?? 0;
  expect(name).toBeGreaterThan(0);
  expect(gl.isTransformFeedback(tf)).toBe(false);
  expect(() => gl.bindTransformFeedback(target, {} as WebGLTransformFeedback)).toThrow(TypeError);

  bridge.bindings.set(binding, name);
  bridge.execs.length = 0;
  gl.bindTransformFeedback(target, tf);
  expect(gl.isTransformFeedback(tf)).toBe(true);
  expect(gl.getParameter(binding)).toBe(tf);
  gl.flush();
  expect(bridge.execs).toHaveLength(1);
  const bytes = bridge.execs[0];
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  expect(bytes[0]).toBe(WEBGL_CMD_OP.BIND_TRANSFORM_FEEDBACK);
  expect(view.getUint32(1, true)).toBe(target);
  expect(view.getUint32(5, true)).toBe(name);

  // A refused Rust delete keeps the wrapper live.
  bridge.deleteResult = false;
  gl.deleteTransformFeedback(tf);
  expect(gl.isTransformFeedback(tf)).toBe(true);
  expect(bridge.deleteCalls.at(-1)).toEqual([1, 9, name]);

  bridge.deleteResult = undefined;
  gl.deleteTransformFeedback(tf);
  expect(gl.isTransformFeedback(tf)).toBe(false);
  expect(gl.getParameter(binding)).toBeNull();
});

it("encodes transform feedback begin, pause, resume and end commands", () => {
  const gl = context();
  bridge.execs.length = 0;
  gl.beginTransformFeedback(constant(gl, "POINTS"));
  gl.pauseTransformFeedback();
  gl.resumeTransformFeedback();
  gl.endTransformFeedback();
  gl.flush();
  const bytes = bridge.execs.flatMap((chunk) => [...chunk]);
  expect(bytes).toEqual([
    WEBGL_CMD_OP.BEGIN_TRANSFORM_FEEDBACK,
    0,
    0,
    0,
    0,
    WEBGL_CMD_OP.PAUSE_TRANSFORM_FEEDBACK,
    WEBGL_CMD_OP.RESUME_TRANSFORM_FEEDBACK,
    WEBGL_CMD_OP.END_TRANSFORM_FEEDBACK,
  ]);
});

it("forwards transform feedback varyings and reflects feedback outputs", () => {
  const gl = context();
  const program = gl.createProgram();
  if (!program) throw new Error("createProgram failed");
  const programName = bridge.createIds.at(-1) ?? 0;
  const interleaved = constant(gl, "INTERLEAVED_ATTRIBS");
  gl.transformFeedbackVaryings(program, ["out_add", "out_mul"], interleaved);
  expect(bridge.transformFeedbackVaryings).toEqual([
    { program: programName, varyings: ["out_add", "out_mul"], mode: interleaved },
  ]);
  expect(() => gl.transformFeedbackVaryings(null as unknown as WebGLProgram, [], interleaved)).toThrow(
    TypeError,
  );

  const floatVec4 = constant(gl, "FLOAT_VEC4");
  bridge.transformFeedbackVaryingInfo = (_program, index) =>
    index === 0 ? { name: "out_add", size: 1, type: floatVec4 } : null;
  const info = gl.getTransformFeedbackVarying(program, 0);
  expect(info?.name).toBe("out_add");
  expect(info?.size).toBe(1);
  expect(info?.type).toBe(floatVec4);
  expect(gl.getTransformFeedbackVarying(program, 1)).toBeNull();
  expect(() => gl.getTransformFeedbackVarying(null as unknown as WebGLProgram, 0)).toThrow(TypeError);
});

it("resolves indexed buffer parameters to WebGL wrappers and numbers", () => {
  const gl = context();
  const bindingTarget = constant(gl, "TRANSFORM_FEEDBACK_BUFFER_BINDING");
  const startTarget = constant(gl, "TRANSFORM_FEEDBACK_BUFFER_START");
  const sizeTarget = constant(gl, "TRANSFORM_FEEDBACK_BUFFER_SIZE");
  const buffer = gl.createBuffer();
  if (!buffer) throw new Error("createBuffer failed");
  const bufferName = bridge.createIds.at(-1) ?? 0;

  bridge.indexedParameter = (target, index) => {
    if (target === bindingTarget) return index === 0 ? bufferName : 0;
    if (target === startTarget) return 16;
    if (target === sizeTarget) return 64;
    return null;
  };
  expect(gl.getIndexedParameter(bindingTarget, 0)).toBe(buffer);
  expect(gl.getIndexedParameter(bindingTarget, 1)).toBeNull();
  expect(gl.getIndexedParameter(startTarget, 0)).toBe(16);
  expect(gl.getIndexedParameter(sizeTarget, 0)).toBe(64);
});

it("defers query result availability until a later task", () => {
  vi.useFakeTimers();
  try {
    const gl = context();
    const tfTarget = constant(gl, "TRANSFORM_FEEDBACK_PRIMITIVES_WRITTEN");
    const anyTarget = constant(gl, "ANY_SAMPLES_PASSED");
    const current = constant(gl, "CURRENT_QUERY");
    const available = constant(gl, "QUERY_RESULT_AVAILABLE");
    const result = constant(gl, "QUERY_RESULT");
    const invalidOperation = constant(gl, "INVALID_OPERATION");

    const query = gl.createQuery();
    if (!query) throw new Error("createQuery failed");
    gl.beginQuery(tfTarget, query);
    expect(bridge.beginQueryCalls).toEqual([tfTarget]);
    expect(gl.getQuery(tfTarget, current)).toBe(query);
    expect(gl.getQueryParameter(query, available)).toBeNull();
    expect(gl.getError()).toBe(invalidOperation);

    bridge.queryResult = 3;
    gl.endQuery(tfTarget);
    expect(bridge.endQueryCalls).toEqual([tfTarget]);
    expect(gl.getQuery(tfTarget, current)).toBeNull();
    expect(gl.getQueryParameter(query, available)).toBe(false);
    expect(gl.getQueryParameter(query, result)).toBeNull();
    expect(gl.getError()).toBe(invalidOperation);
    vi.advanceTimersByTime(1);
    expect(gl.getQueryParameter(query, available)).toBe(true);
    expect(gl.getQueryParameter(query, result)).toBe(3);

    const samples = gl.createQuery();
    if (!samples) throw new Error("createQuery failed");
    gl.beginQuery(anyTarget, samples);
    bridge.queryResult = 1;
    gl.endQuery(anyTarget);
    expect(gl.getQueryParameter(samples, available)).toBe(false);
    vi.advanceTimersByTime(1);
    expect(gl.getQueryParameter(samples, available)).toBe(true);
    const occlusionResult = gl.getQueryParameter(samples, result);
    expect(occlusionResult).toBe(1);
    expect(typeof occlusionResult).toBe("number");

    gl.deleteQuery(query);
    expect(gl.isQuery(query)).toBe(false);
    expect(() => gl.beginQuery(tfTarget, null as unknown as WebGLQuery)).toThrow(TypeError);
    expect(() => gl.getQueryParameter(null as unknown as WebGLQuery, available)).toThrow(TypeError);
  } finally {
    vi.clearAllTimers();
    vi.useRealTimers();
  }
});

it("isolates active queries per target and rejects occlusion overlap", () => {
  vi.useFakeTimers();
  try {
    const gl = context();
    const other = context();
    const tf = constant(gl, "TRANSFORM_FEEDBACK_PRIMITIVES_WRITTEN");
    const any = constant(gl, "ANY_SAMPLES_PASSED");
    const anyConservative = constant(gl, "ANY_SAMPLES_PASSED_CONSERVATIVE");
    const current = constant(gl, "CURRENT_QUERY");
    const available = constant(gl, "QUERY_RESULT_AVAILABLE");
    const result = constant(gl, "QUERY_RESULT");
    const invalidEnum = constant(gl, "INVALID_ENUM");
    const invalidOperation = constant(gl, "INVALID_OPERATION");
    const noError = constant(gl, "NO_ERROR");

    const q1 = gl.createQuery();
    const q2 = gl.createQuery();
    if (!q1 || !q2) throw new Error("createQuery failed");

    // A fresh query is not a query object until beginQuery binds it.
    expect(gl.isQuery(q1)).toBe(false);
    expect(gl.getQueryParameter(q1, available)).toBeNull();
    expect(gl.getError()).toBe(invalidOperation);

    gl.beginQuery(any, q1);
    expect(gl.getError()).toBe(noError);
    expect(gl.isQuery(q1)).toBe(true);
    expect(gl.getQuery(any, current)).toBe(q1);
    // Negative control: the query is active only on its exact target.
    expect(gl.getQuery(anyConservative, current)).toBeNull();
    expect(gl.getQuery(tf, current)).toBeNull();

    gl.beginQuery(anyConservative, q2);
    expect(gl.getError()).toBe(invalidOperation);
    expect(gl.getQuery(anyConservative, current)).toBeNull();

    // Unrelated transform feedback queries may overlap with occlusion queries.
    gl.beginQuery(tf, q2);
    expect(gl.getError()).toBe(noError);
    expect(gl.getQuery(tf, current)).toBe(q2);

    gl.endQuery(tf);
    expect(gl.getError()).toBe(noError);
    gl.endQuery(any);
    expect(gl.getError()).toBe(noError);
    gl.endQuery(any);
    expect(gl.getError()).toBe(invalidOperation);
    gl.endQuery(0);
    expect(gl.getError()).toBe(invalidEnum);
    vi.advanceTimersByTime(1);

    // q1 stays bound to ANY_SAMPLES_PASSED and cannot move to another target.
    gl.beginQuery(tf, q1);
    expect(gl.getError()).toBe(invalidOperation);
    expect(gl.getQuery(tf, current)).toBeNull();
    gl.beginQuery(any, q1);
    expect(gl.getError()).toBe(noError);
    gl.endQuery(any);
    expect(gl.getError()).toBe(noError);
    vi.advanceTimersByTime(1);

    expect(gl.getQueryParameter(q1, result)).toBe(0);
    expect(gl.getQueryParameter(q1, -1)).toBeNull();
    expect(gl.getError()).toBe(invalidEnum);
    expect(gl.getQuery(any, -1)).toBeNull();
    expect(gl.getError()).toBe(invalidEnum);
    expect(gl.getQuery(0, current)).toBeNull();
    expect(gl.getError()).toBe(invalidEnum);

    // Deleting an active query clears its target slot immediately.
    gl.beginQuery(any, q1);
    gl.deleteQuery(q1);
    expect(gl.getError()).toBe(noError);
    expect(gl.getQuery(any, current)).toBeNull();
    expect(gl.isQuery(q1)).toBe(false);
    gl.beginQuery(any, q1);
    expect(gl.getError()).toBe(invalidOperation);
    expect(gl.getQueryParameter(q1, available)).toBeNull();
    expect(gl.getError()).toBe(invalidOperation);

    // Foreign queries and active queries reject getQueryParameter.
    const foreign = other.createQuery();
    if (!foreign) throw new Error("foreign createQuery failed");
    gl.beginQuery(any, foreign);
    expect(gl.getError()).toBe(invalidOperation);
    expect(gl.getQueryParameter(foreign, available)).toBeNull();
    expect(gl.getError()).toBe(invalidOperation);

    // Conservative occlusion blocks ANY_SAMPLES_PASSED in the other direction too.
    const q3 = gl.createQuery();
    const q4 = gl.createQuery();
    if (!q3 || !q4) throw new Error("createQuery failed");
    gl.beginQuery(anyConservative, q3);
    expect(gl.getError()).toBe(noError);
    expect(gl.getQueryParameter(q3, available)).toBeNull();
    expect(gl.getError()).toBe(invalidOperation);
    gl.beginQuery(any, q4);
    expect(gl.getError()).toBe(invalidOperation);
    expect(gl.getQuery(any, current)).toBeNull();
    gl.endQuery(anyConservative);
    expect(gl.getError()).toBe(noError);

    expect(() => gl.beginQuery(any, null as unknown as WebGLQuery)).toThrow(TypeError);
    expect(() => gl.getQueryParameter(null as unknown as WebGLQuery, available)).toThrow(
      TypeError,
    );
  } finally {
    vi.clearAllTimers();
    vi.useRealTimers();
  }
});

it("fences syncs, defers signaling, and maps sync state", () => {
  vi.useFakeTimers();
  try {
    const gl = context();
    const other = context();
    const noError = constant(gl, "NO_ERROR");
    const invalidEnum = constant(gl, "INVALID_ENUM");
    const invalidValue = constant(gl, "INVALID_VALUE");
    const invalidOperation = constant(gl, "INVALID_OPERATION");
    const gpuCommandsComplete = constant(gl, "SYNC_GPU_COMMANDS_COMPLETE");
    const unsignaled = constant(gl, "UNSIGNALED");
    const signaled = constant(gl, "SIGNALED");
    const alreadySignaled = constant(gl, "ALREADY_SIGNALED");
    const timeoutExpired = constant(gl, "TIMEOUT_EXPIRED");
    const waitFailed = constant(gl, "WAIT_FAILED");
    const timeoutIgnored = constant(gl, "TIMEOUT_IGNORED");

    expect(gl.getParameter(constant(gl, "MAX_CLIENT_WAIT_TIMEOUT_WEBGL"))).toBe(0);
    expect(gl.getError()).toBe(noError);

    expect(gl.fenceSync(0, 0)).toBeNull();
    expect(gl.getError()).toBe(invalidEnum);
    expect(gl.fenceSync(gpuCommandsComplete, 1)).toBeNull();
    expect(gl.getError()).toBe(invalidValue);

    const sync = gl.fenceSync(gpuCommandsComplete, 0);
    if (!sync) throw new Error("fenceSync failed");
    expect(gl.getError()).toBe(noError);
    expect(gl.isSync(sync)).toBe(true);
    expect(gl.isSync(null)).toBe(false);
    expect(gl.isSync(undefined)).toBe(false);
    expect(() => gl.isSync({})).toThrow(TypeError);
    expect(gl.getSyncParameter(sync, constant(gl, "OBJECT_TYPE"))).toBe(constant(gl, "SYNC_FENCE"));
    expect(gl.getSyncParameter(sync, constant(gl, "SYNC_CONDITION"))).toBe(gpuCommandsComplete);
    expect(gl.getSyncParameter(sync, constant(gl, "SYNC_FLAGS"))).toBe(0);

    // Not signaled in the creating turn, matching sync-webgl-specific.html.
    expect(gl.getSyncParameter(sync, constant(gl, "SYNC_STATUS"))).toBe(unsignaled);
    expect(gl.clientWaitSync(sync, 0, 0)).toBe(timeoutExpired);
    expect(gl.getError()).toBe(noError);

    // Negative control: timeout and flag validation.
    expect(gl.clientWaitSync(sync, 0, 1)).toBe(waitFailed);
    expect(gl.getError()).toBe(invalidOperation);
    expect(gl.clientWaitSync(sync, 0, -1)).toBe(waitFailed);
    expect(gl.getError()).toBe(invalidValue);
    expect(gl.clientWaitSync(sync, 4, 0)).toBe(waitFailed);
    expect(gl.getError()).toBe(invalidValue);

    expect(() => gl.clientWaitSync(null, 0, 0)).toThrow(TypeError);
    expect(() => gl.waitSync(null, 0, timeoutIgnored)).toThrow(TypeError);
    expect(() => gl.getSyncParameter(null, constant(gl, "OBJECT_TYPE"))).toThrow(TypeError);

    vi.advanceTimersByTime(1);
    expect(gl.getSyncParameter(sync, constant(gl, "SYNC_STATUS"))).toBe(signaled);
    expect(gl.clientWaitSync(sync, 0, 0)).toBe(alreadySignaled);
    expect(gl.clientWaitSync(sync, constant(gl, "SYNC_FLUSH_COMMANDS_BIT"), 0)).toBe(
      alreadySignaled,
    );

    gl.waitSync(sync, 0, timeoutIgnored);
    expect(gl.getError()).toBe(noError);
    gl.waitSync(sync, 0x10, timeoutIgnored);
    expect(gl.getError()).toBe(invalidValue);
    gl.waitSync(sync, 0, 0);
    expect(gl.getError()).toBe(invalidValue);

    expect(gl.getSyncParameter(sync, -1)).toBeNull();
    expect(gl.getError()).toBe(invalidEnum);
    const foreign = other.fenceSync(gpuCommandsComplete, 0);
    if (!foreign) throw new Error("foreign fenceSync failed");
    expect(gl.isSync(foreign)).toBe(false);
    expect(gl.clientWaitSync(foreign, 0, 0)).toBe(waitFailed);
    expect(gl.getError()).toBe(invalidOperation);
    expect(gl.getSyncParameter(foreign, constant(gl, "OBJECT_TYPE"))).toBeNull();
    expect(gl.getError()).toBe(invalidOperation);
    gl.waitSync(foreign, 0, timeoutIgnored);
    expect(gl.getError()).toBe(invalidOperation);
    gl.deleteSync(foreign);
    expect(gl.getError()).toBe(invalidOperation);

    // deleteSync lifecycle: null/undefined are quiet, repeat delete is quiet.
    gl.deleteSync(null);
    gl.deleteSync(undefined);
    expect(gl.getError()).toBe(noError);
    expect(() => gl.deleteSync({})).toThrow(TypeError);
    gl.deleteSync(sync);
    expect(gl.isSync(sync)).toBe(false);
    expect(gl.clientWaitSync(sync, 0, 0)).toBe(waitFailed);
    expect(gl.getError()).toBe(invalidOperation);
    gl.deleteSync(sync);
    expect(gl.getError()).toBe(noError);
  } finally {
    vi.clearAllTimers();
    vi.useRealTimers();
  }
});

it("returns WAIT_FAILED and null from sync calls on a lost context", () => {
  vi.useFakeTimers();
  try {
    const gl = context();
    const gpuCommandsComplete = constant(gl, "SYNC_GPU_COMMANDS_COMPLETE");
    const sync = gl.fenceSync(gpuCommandsComplete, 0);
    if (!sync) throw new Error("fenceSync failed");
    gl.forceContextLoss();
    expect(gl.isContextLost()).toBe(true);
    expect(gl.fenceSync(gpuCommandsComplete, 0)).toBeNull();
    expect(gl.clientWaitSync(sync, 0, 0)).toBe(constant(gl, "WAIT_FAILED"));
    gl.waitSync(sync, 0, constant(gl, "TIMEOUT_IGNORED"));
    expect(gl.getSyncParameter(sync, constant(gl, "OBJECT_TYPE"))).toBeNull();
    expect(gl.isSync(sync)).toBe(false);
  } finally {
    vi.clearAllTimers();
    vi.useRealTimers();
  }
});

it("maps missing program and shader parameter replies to null", () => {
  const gl = context();
  const noError = constant(gl, "NO_ERROR");
  const invalidEnum = constant(gl, "INVALID_ENUM");
  const invalidOperation = constant(gl, "INVALID_OPERATION");
  const linkStatus = constant(gl, "LINK_STATUS");
  const activeUniforms = constant(gl, "ACTIVE_UNIFORMS");
  const compileStatus = constant(gl, "COMPILE_STATUS");
  const vertexShader = constant(gl, "VERTEX_SHADER");
  const program = gl.createProgram();
  const shader = gl.createShader(vertexShader);
  if (!program || !shader) throw new Error("object creation failed");

  // Rust Option<i32> None arrives as null/undefined and must stay null, not 0.
  bridge.getProgramParameter = () => null;
  expect(gl.getProgramParameter(program, linkStatus)).toBeNull();
  expect(gl.getProgramParameter(program, activeUniforms)).toBeNull();
  bridge.getProgramParameter = () => undefined;
  expect(gl.getProgramParameter(program, linkStatus)).toBeNull();
  // Negative control: present values still map to booleans and integers.
  bridge.getProgramParameter = (_nodeId, _program, pname) => (pname === linkStatus ? 1 : 4);
  expect(gl.getProgramParameter(program, linkStatus)).toBe(true);
  expect(gl.getProgramParameter(program, activeUniforms)).toBe(4);

  bridge.getShaderParameter = () => null;
  expect(gl.getShaderParameter(shader, compileStatus)).toBeNull();
  bridge.getShaderParameter = () => undefined;
  expect(gl.getShaderParameter(shader, compileStatus)).toBeNull();
  bridge.getShaderParameter = () => 1;
  expect(gl.getShaderParameter(shader, compileStatus)).toBe(true);
  // Invalid pname is still rejected before the bridge.
  expect(gl.getShaderParameter(shader, linkStatus)).toBeNull();
  expect(gl.getError()).toBe(invalidEnum);

  // Unsupported IMPLEMENTATION_COLOR_READ_* replies map to null with the GL error intact.
  const readFormat = constant(gl, "IMPLEMENTATION_COLOR_READ_FORMAT");
  const readType = constant(gl, "IMPLEMENTATION_COLOR_READ_TYPE");
  bridge.getParameter = (_nodeId, pname) => {
    if (pname === readFormat || pname === readType) {
      bridge.error = invalidOperation;
      return null;
    }
    return 0x1234;
  };
  expect(gl.getParameter(readFormat)).toBeNull();
  expect(gl.getError()).toBe(invalidOperation);
  expect(gl.getParameter(readType)).toBeNull();
  expect(gl.getError()).toBe(invalidOperation);
  // Negative control: a supported reply passes through unchanged.
  bridge.getParameter = () => 0x8892;
  expect(gl.getParameter(readFormat)).toBe(0x8892);
  expect(gl.getError()).toBe(noError);
});

it("exposes the complete WebGL 2 constants and omits removed enums", () => {
  const gl2 = context();
  const gl1 = webgl1Context();
  const expected: [string, number][] = [
    ["SAMPLER_2D_SHADOW", 0x8b62],
    ["FRAMEBUFFER_DEFAULT", 0x8218],
    ["UNSIGNED_NORMALIZED", 0x8c17],
    ["MAX_COLOR_ATTACHMENTS", 0x8cdf],
    ["SAMPLER_2D_ARRAY_SHADOW", 0x8dc4],
    ["SAMPLER_CUBE_SHADOW", 0x8dc5],
    ["INT_SAMPLER_2D", 0x8dca],
    ["UNSIGNED_INT_SAMPLER_2D", 0x8dd2],
  ];
  for (const [name, value] of expected) {
    expect(Reflect.get(WebGL2RenderingContext, name)).toBe(value);
    expect(Reflect.get(gl2, name)).toBe(value);
    expect(Reflect.get(WebGLRenderingContext, name)).toBeUndefined();
    expect(Reflect.get(gl1, name)).toBeUndefined();
  }
  for (const name of [
    "INFO_LOG_LENGTH",
    "UNIFORM_NAME_LENGTH",
    "STENCIL_INDEX1",
    "STENCIL_INDEX4",
    "STENCIL_INDEX16",
    "MAX_TRANSFORM_FEEDBACK_BUFFERS",
  ]) {
    expect(Reflect.get(WebGL2RenderingContext, name)).toBeUndefined();
    expect(name in gl2).toBe(false);
  }
});

it("hides OES_texture_half_float_linear from WebGL 2 only", () => {
  const gl1 = webgl1Context();
  const gl2 = context();
  expect(gl1.getSupportedExtensions()).toContain("OES_texture_half_float_linear");
  expect(gl1.getExtension("OES_texture_half_float_linear")).not.toBeNull();
  expect(gl2.getSupportedExtensions()).not.toContain("OES_texture_half_float_linear");
  expect(gl2.getExtension("OES_texture_half_float_linear")).toBeNull();
  expect(gl2.getExtension("oes_texture_half_float_linear")).toBeNull();
  expect(gl2.getExtension("OES_texture_float_linear")).not.toBeNull();
});

it("gives both context prototypes the plain Object prototype chain", () => {
  expect(Object.getPrototypeOf(WebGLRenderingContext.prototype)).toBe(Object.prototype);
  expect(Object.getPrototypeOf(WebGL2RenderingContext.prototype)).toBe(Object.prototype);
  const gl1 = webgl1Context();
  const gl2 = context();
  expect(gl1).toBeInstanceOf(WebGLRenderingContext);
  expect(gl1).not.toBeInstanceOf(WebGL2RenderingContext);
  expect(gl2).toBeInstanceOf(WebGL2RenderingContext);
  expect(gl2).not.toBeInstanceOf(WebGLRenderingContext);
  expect(typeof gl2.drawArrays).toBe("function");
  expect(typeof gl2.getSamplerParameter).toBe("function");
  expect("getSamplerParameter" in gl1).toBe(false);
});

it("clears every buffer binding when a buffer is deleted", () => {
  const gl = context();
  const arrayBuffer = constant(gl, "ARRAY_BUFFER");
  const uniformBuffer = constant(gl, "UNIFORM_BUFFER");
  const copyRead = constant(gl, "COPY_READ_BUFFER");
  const copyWrite = constant(gl, "COPY_WRITE_BUFFER");
  const pixelPack = constant(gl, "PIXEL_PACK_BUFFER");
  const pixelUnpack = constant(gl, "PIXEL_UNPACK_BUFFER");
  const tfBuffer = constant(gl, "TRANSFORM_FEEDBACK_BUFFER");
  const bufferBinding = constant(gl, "VERTEX_ATTRIB_ARRAY_BUFFER_BINDING");
  const invalidOperation = constant(gl, "INVALID_OPERATION");
  const buffer = gl.createBuffer();
  if (!buffer) throw new Error("buffer creation failed");
  gl.bindBuffer(arrayBuffer, buffer);
  gl.bindBuffer(uniformBuffer, buffer);
  gl.bindBuffer(copyRead, buffer);
  gl.bindBuffer(copyWrite, buffer);
  gl.bindBuffer(pixelPack, buffer);
  gl.bindBuffer(pixelUnpack, buffer);
  gl.bindBuffer(tfBuffer, buffer);
  gl.vertexAttribPointer(0, 1, constant(gl, "FLOAT"), false, 0, 0);
  expect(gl.getVertexAttrib(0, bufferBinding)).toBe(buffer);

  gl.deleteBuffer(buffer);

  expect(gl.isBuffer(buffer)).toBe(false);
  expect(gl.getVertexAttrib(0, bufferBinding)).toBeNull();
  expect(gl.getParameter(constant(gl, "ARRAY_BUFFER_BINDING"))).toBeNull();
  expect(gl.getParameter(constant(gl, "UNIFORM_BUFFER_BINDING"))).toBeNull();
  expect(gl.getParameter(constant(gl, "COPY_READ_BUFFER_BINDING"))).toBeNull();
  expect(gl.getParameter(constant(gl, "COPY_WRITE_BUFFER_BINDING"))).toBeNull();
  expect(gl.getParameter(constant(gl, "PIXEL_PACK_BUFFER_BINDING"))).toBeNull();
  expect(gl.getParameter(constant(gl, "PIXEL_UNPACK_BUFFER_BINDING"))).toBeNull();
  expect(gl.getParameter(constant(gl, "TRANSFORM_FEEDBACK_BUFFER_BINDING"))).toBeNull();
  gl.bindBuffer(uniformBuffer, buffer);
  expect(gl.getError()).toBe(invalidOperation);

  const element = gl.createBuffer();
  if (!element) throw new Error("buffer creation failed");
  gl.bindBuffer(constant(gl, "ELEMENT_ARRAY_BUFFER"), element);
  gl.deleteBuffer(element);
  expect(gl.getParameter(constant(gl, "ELEMENT_ARRAY_BUFFER_BINDING"))).toBeNull();
  expect(gl.isBuffer(element)).toBe(false);
});

it("keeps deleted attached shaders and the current deleted program alive until released", () => {
  const gl = context();
  const vertexShader = gl.createShader(constant(gl, "VERTEX_SHADER"));
  const fragmentShader = gl.createShader(constant(gl, "FRAGMENT_SHADER"));
  const program = gl.createProgram();
  if (!vertexShader || !fragmentShader || !program) throw new Error("creation failed");
  gl.attachShader(program, vertexShader);
  gl.attachShader(program, fragmentShader);
  gl.deleteShader(vertexShader);
  expect(gl.isShader(vertexShader)).toBe(true);
  expect(gl.getShaderParameter(vertexShader, constant(gl, "DELETE_STATUS"))).toBe(true);
  gl.detachShader(program, vertexShader);
  expect(gl.isShader(vertexShader)).toBe(false);

  const unattached = gl.createShader(constant(gl, "VERTEX_SHADER"));
  if (!unattached) throw new Error("shader creation failed");
  gl.deleteShader(unattached);
  expect(gl.isShader(unattached)).toBe(false);

  gl.deleteShader(fragmentShader);
  expect(gl.isShader(fragmentShader)).toBe(true);
  const linkStatus = constant(gl, "LINK_STATUS");
  bridge.getProgramParameter = (_nodeId, _programName, pname) =>
    pname === linkStatus ? 1 : 0;
  gl.linkProgram(program);
  gl.useProgram(program);
  gl.deleteProgram(program);
  expect(gl.isProgram(program)).toBe(true);
  expect(gl.getProgramParameter(program, constant(gl, "DELETE_STATUS"))).toBe(true);
  gl.useProgram(null);
  expect(gl.isProgram(program)).toBe(false);
  expect(gl.isShader(fragmentShader)).toBe(false);

  const other = gl.createProgram();
  if (!other) throw new Error("program creation failed");
  gl.deleteProgram(other);
  expect(gl.isProgram(other)).toBe(false);
  expect(gl.getProgramParameter(other, constant(gl, "DELETE_STATUS"))).toBe(true);
});

it("tracks sampler parameters and validates sampler arguments", () => {
  const gl = context();
  const other = context();
  const sampler = gl.createSampler();
  if (!sampler) throw new Error("sampler creation failed");
  const noError = constant(gl, "NO_ERROR");
  const invalidEnum = constant(gl, "INVALID_ENUM");
  const invalidValue = constant(gl, "INVALID_VALUE");
  const invalidOperation = constant(gl, "INVALID_OPERATION");

  expect(gl.getSamplerParameter(sampler, constant(gl, "TEXTURE_WRAP_S"))).toBe(
    constant(gl, "REPEAT"),
  );
  expect(gl.getSamplerParameter(sampler, constant(gl, "TEXTURE_WRAP_T"))).toBe(
    constant(gl, "REPEAT"),
  );
  expect(gl.getSamplerParameter(sampler, constant(gl, "TEXTURE_WRAP_R"))).toBe(
    constant(gl, "REPEAT"),
  );
  expect(gl.getSamplerParameter(sampler, constant(gl, "TEXTURE_MIN_FILTER"))).toBe(
    constant(gl, "NEAREST_MIPMAP_LINEAR"),
  );
  expect(gl.getSamplerParameter(sampler, constant(gl, "TEXTURE_MAG_FILTER"))).toBe(
    constant(gl, "LINEAR"),
  );
  expect(gl.getSamplerParameter(sampler, constant(gl, "TEXTURE_COMPARE_MODE"))).toBe(
    constant(gl, "NONE"),
  );
  expect(gl.getSamplerParameter(sampler, constant(gl, "TEXTURE_COMPARE_FUNC"))).toBe(
    constant(gl, "LEQUAL"),
  );
  expect(gl.getSamplerParameter(sampler, constant(gl, "TEXTURE_MIN_LOD"))).toBe(-1000);
  expect(gl.getSamplerParameter(sampler, constant(gl, "TEXTURE_MAX_LOD"))).toBe(1000);
  expect(gl.getError()).toBe(noError);

  const aniso = 0x84fe;
  expect(gl.getSamplerParameter(sampler, aniso)).toBeNull();
  expect(gl.getError()).toBe(invalidEnum);
  gl.samplerParameterf(sampler, aniso, 1);
  expect(gl.getError()).toBe(invalidEnum);
  gl.getExtension("EXT_texture_filter_anisotropic");
  expect(gl.getSamplerParameter(sampler, aniso)).toBe(1);
  gl.samplerParameterf(sampler, aniso, 1.5);
  expect(gl.getError()).toBe(noError);
  expect(gl.getSamplerParameter(sampler, aniso)).toBe(1.5);
  gl.samplerParameterf(sampler, aniso, 0.5);
  expect(gl.getError()).toBe(invalidValue);
  gl.samplerParameterf(sampler, aniso, 100);
  expect(gl.getError()).toBe(noError);
  expect(gl.getSamplerParameter(sampler, aniso)).toBe(16);

  gl.samplerParameteri(sampler, constant(gl, "TEXTURE_MAG_FILTER"), constant(gl, "NEAREST"));
  expect(gl.getError()).toBe(noError);
  expect(gl.getSamplerParameter(sampler, constant(gl, "TEXTURE_MAG_FILTER"))).toBe(
    constant(gl, "NEAREST"),
  );
  gl.samplerParameteri(
    sampler,
    constant(gl, "TEXTURE_MAG_FILTER"),
    constant(gl, "LINEAR_MIPMAP_NEAREST"),
  );
  expect(gl.getError()).toBe(invalidEnum);
  const immutableFormat = constant(gl, "TEXTURE_IMMUTABLE_FORMAT");
  expect(gl.getSamplerParameter(sampler, immutableFormat)).toBeNull();
  expect(gl.getError()).toBe(invalidEnum);
  gl.samplerParameterf(sampler, immutableFormat, 1);
  expect(gl.getError()).toBe(invalidEnum);

  expect(() => gl.samplerParameteri(null, constant(gl, "TEXTURE_MAG_FILTER"), 1)).toThrow(
    TypeError,
  );
  expect(() => gl.samplerParameterf(undefined, constant(gl, "TEXTURE_MAX_LOD"), 1)).toThrow(
    TypeError,
  );
  expect(() => gl.getSamplerParameter(null, constant(gl, "TEXTURE_MAX_LOD"))).toThrow(TypeError);

  const foreign = other.createSampler();
  if (!foreign) throw new Error("sampler creation failed");
  gl.samplerParameteri(foreign, constant(gl, "TEXTURE_MAG_FILTER"), constant(gl, "NEAREST"));
  expect(gl.getError()).toBe(invalidOperation);
  gl.deleteSampler(sampler);
  expect(gl.getSamplerParameter(sampler, constant(gl, "TEXTURE_WRAP_S"))).toBeNull();
  expect(gl.getError()).toBe(invalidOperation);
  gl.samplerParameterf(sampler, constant(gl, "TEXTURE_MAX_LOD"), 1);
  expect(gl.getError()).toBe(invalidOperation);
});

it("rejects removed shader and program parameter enums", () => {
  const gl = webgl1Context();
  const shader = gl.createShader(constant(gl, "VERTEX_SHADER"));
  const program = gl.createProgram();
  if (!shader || !program) throw new Error("creation failed");
  const invalidEnum = constant(gl, "INVALID_ENUM");
  const noError = constant(gl, "NO_ERROR");
  expect(gl.getShaderParameter(shader, 0x8b84)).toBeNull();
  expect(gl.getError()).toBe(invalidEnum);
  expect(gl.getShaderParameter(shader, 0x8b88)).toBeNull();
  expect(gl.getError()).toBe(invalidEnum);
  expect(gl.getProgramParameter(program, 0x8b84)).toBeNull();
  expect(gl.getError()).toBe(invalidEnum);
  expect(gl.getProgramParameter(program, 0x8b8a)).toBeNull();
  expect(gl.getError()).toBe(invalidEnum);
  expect(gl.getProgramParameter(program, 0x8b87)).toBeNull();
  expect(gl.getError()).toBe(invalidEnum);
  expect(gl.getShaderParameter(shader, constant(gl, "SHADER_TYPE"))).toBe(
    constant(gl, "VERTEX_SHADER"),
  );
  expect(gl.getError()).toBe(noError);
  expect(gl.getProgramParameter(program, constant(gl, "ATTACHED_SHADERS"))).toBe(0);
  expect(gl.getError()).toBe(noError);
});

it("rejects WebGL 1-only texture parameter targets and framebuffer attachment queries", () => {
  const gl1 = webgl1Context();
  const gl2 = context();
  const invalidEnum = constant(gl1, "INVALID_ENUM");
  const noError = constant(gl1, "NO_ERROR");
  const texture2d = constant(gl1, "TEXTURE_2D");
  const texture3d = constant(gl2, "TEXTURE_3D");
  const textureArray = constant(gl2, "TEXTURE_2D_ARRAY");
  const magFilter = constant(gl1, "TEXTURE_MAG_FILTER");
  const nearest = constant(gl1, "NEAREST");

  gl1.texParameteri(texture3d, magFilter, nearest);
  expect(gl1.getError()).toBe(invalidEnum);
  gl1.texParameterf(textureArray, magFilter, nearest);
  expect(gl1.getError()).toBe(invalidEnum);
  gl1.flush();
  expect(bridge.execs).toHaveLength(0);
  gl1.texParameteri(texture2d, magFilter, nearest);
  expect(gl1.getError()).toBe(noError);
  gl1.flush();
  expect(bridge.execs).toHaveLength(1);
  gl2.texParameteri(texture3d, magFilter, nearest);
  expect(gl2.getError()).toBe(noError);

  const framebuffer = constant(gl1, "FRAMEBUFFER");
  const attachmentType = constant(gl1, "FRAMEBUFFER_ATTACHMENT_OBJECT_TYPE");
  const color0 = constant(gl1, "COLOR_ATTACHMENT0");
  const color1 = 0x8ce1;
  const readFramebuffer = constant(gl2, "READ_FRAMEBUFFER");
  const drawFramebuffer = constant(gl2, "DRAW_FRAMEBUFFER");
  expect(
    gl1.getFramebufferAttachmentParameter(readFramebuffer, color0, attachmentType),
  ).toBeNull();
  expect(gl1.getError()).toBe(invalidEnum);
  expect(
    gl1.getFramebufferAttachmentParameter(drawFramebuffer, color0, attachmentType),
  ).toBeNull();
  expect(gl1.getError()).toBe(invalidEnum);
  expect(gl1.getFramebufferAttachmentParameter(framebuffer, color1, attachmentType)).toBeNull();
  expect(gl1.getError()).toBe(invalidEnum);
  gl1.getExtension("WEBGL_draw_buffers");
  gl1.getFramebufferAttachmentParameter(framebuffer, color1, attachmentType);
  expect(gl1.getError()).toBe(noError);
  gl2.getFramebufferAttachmentParameter(readFramebuffer, color1, attachmentType);
  expect(gl2.getError()).toBe(noError);
});

it("validates and stores UNPACK_COLORSPACE_CONVERSION_WEBGL", () => {
  const gl = webgl1Context();
  const pname = constant(gl, "UNPACK_COLORSPACE_CONVERSION_WEBGL");
  const browserDefault = constant(gl, "BROWSER_DEFAULT_WEBGL");
  const none = constant(gl, "NONE");
  expect(gl.getParameter(pname)).toBe(browserDefault);
  gl.pixelStorei(pname, none);
  expect(gl.getError()).toBe(constant(gl, "NO_ERROR"));
  expect(gl.getParameter(pname)).toBe(none);
  gl.pixelStorei(pname, 0x1234);
  expect(gl.getError()).toBe(constant(gl, "INVALID_VALUE"));
  expect(gl.getParameter(pname)).toBe(none);
  gl.pixelStorei(pname, browserDefault);
  expect(gl.getError()).toBe(constant(gl, "NO_ERROR"));
  expect(gl.getParameter(pname)).toBe(browserDefault);
});

it("validates attrib locations and bindAttribLocation reserved names", () => {
  const gl1 = webgl1Context();
  const gl2 = context();
  const invalidValue = constant(gl1, "INVALID_VALUE");
  const invalidOperation = constant(gl1, "INVALID_OPERATION");
  const noError = constant(gl1, "NO_ERROR");
  const valid = createLinkedProgram(gl1);
  const unlinked = gl1.createProgram();
  const deleted = createLinkedProgram(gl1);
  const foreign = createLinkedProgram(gl2);
  const valid2 = createLinkedProgram(gl2);
  if (!unlinked) throw new Error("program creation failed");
  gl1.deleteProgram(deleted);
  bridge.getAttribLocation = (_nodeId, _program, name) =>
    name === "vPosition" || name.length === 1024 ? 2 : -1;
  expect(gl1.getAttribLocation(valid, "vPosition")).toBe(2);
  expect(gl1.getError()).toBe(noError);
  expect(gl1.getAttribLocation(valid, "missing")).toBe(-1);
  expect(gl1.getError()).toBe(noError);
  expect(gl1.getAttribLocation(valid, "a".repeat(257))).toBe(-1);
  expect(gl1.getError()).toBe(invalidValue);
  expect(gl1.getAttribLocation(valid, "a\u00e0")).toBe(-1);
  expect(gl1.getError()).toBe(invalidValue);
  expect(gl1.getAttribLocation(valid, "a$b")).toBe(-1);
  expect(gl1.getError()).toBe(invalidValue);
  expect(gl1.getAttribLocation(deleted, "vPosition")).toBe(-1);
  expect(gl1.getError()).toBe(invalidValue);
  expect(gl1.getAttribLocation(foreign, "vPosition")).toBe(-1);
  expect(gl1.getError()).toBe(invalidOperation);
  expect(gl1.getAttribLocation(unlinked, "vPosition")).toBe(-1);
  expect(gl1.getError()).toBe(invalidOperation);
  expect(gl2.getAttribLocation(valid2, "a".repeat(1024))).toBe(2);
  expect(gl2.getError()).toBe(noError);
  expect(gl2.getAttribLocation(valid2, "a".repeat(1025))).toBe(-1);
  expect(gl2.getError()).toBe(invalidValue);

  const program = gl1.createProgram();
  if (!program) throw new Error("program creation failed");
  for (const name of ["gl_a", "webgl_a", "_webgl_a"]) {
    gl1.bindAttribLocation(program, 0, name);
    expect(gl1.getError()).toBe(invalidOperation);
  }
  gl1.bindAttribLocation(program, 0, "a".repeat(257));
  expect(gl1.getError()).toBe(invalidValue);
  gl1.bindAttribLocation(program, 0, "a$b");
  expect(gl1.getError()).toBe(invalidValue);
  gl1.bindAttribLocation(program, 0, "a".repeat(256));
  expect(gl1.getError()).toBe(noError);
  const program2 = gl2.createProgram();
  if (!program2) throw new Error("program creation failed");
  gl2.bindAttribLocation(program2, 0, "a".repeat(1024));
  expect(gl2.getError()).toBe(noError);
  gl2.bindAttribLocation(program2, 0, "a".repeat(1025));
  expect(gl2.getError()).toBe(invalidValue);
});

it("validates buffer sub-ranges and getBufferSubData arguments", () => {
  const gl = context();
  const arrayBuffer = constant(gl, "ARRAY_BUFFER");
  const staticDraw = constant(gl, "STATIC_DRAW");
  const invalidValue = constant(gl, "INVALID_VALUE");
  const invalidOperation = constant(gl, "INVALID_OPERATION");
  const noError = constant(gl, "NO_ERROR");
  const buffer = gl.createBuffer();
  if (!buffer) throw new Error("buffer creation failed");
  gl.bindBuffer(arrayBuffer, buffer);
  const source = new Float32Array(4);
  gl.bufferData(arrayBuffer, source, staticDraw);
  gl.bufferData(arrayBuffer, new Uint8Array(16), staticDraw);

  gl.bufferData(arrayBuffer, source, staticDraw, 5);
  expect(gl.getError()).toBe(invalidValue);
  gl.bufferData(arrayBuffer, source, staticDraw, 0, 5);
  expect(gl.getError()).toBe(invalidValue);
  gl.bufferSubData(arrayBuffer, -1, source);
  expect(gl.getError()).toBe(invalidValue);
  gl.bufferSubData(arrayBuffer, 0, source, 5);
  expect(gl.getError()).toBe(invalidValue);
  gl.bufferSubData(arrayBuffer, 0, source, 0, 5);
  expect(gl.getError()).toBe(invalidValue);
  expect(() => gl.bufferSubData(arrayBuffer, 0, 42)).toThrow(TypeError);
  expect(() => gl.bufferSubData(arrayBuffer, 0, null)).toThrow(TypeError);
  expect(() => gl.bufferSubData(arrayBuffer, 0, [1, 2])).toThrow(TypeError);
  expect(gl.getError()).toBe(noError);
  gl.bufferData(arrayBuffer, source, staticDraw, 2);
  expect(gl.getError()).toBe(noError);
  gl.bufferSubData(arrayBuffer, 0, source, 2);
  expect(gl.getError()).toBe(noError);

  expect(() => gl.getBufferSubData(arrayBuffer, 0, new ArrayBuffer(4))).toThrow(TypeError);
  expect(() => gl.getBufferSubData(arrayBuffer, 0, null)).toThrow(TypeError);
  expect(gl.getError()).toBe(noError);
  const dst = new Float32Array(4);
  gl.getBufferSubData(arrayBuffer, -1, dst);
  expect(gl.getError()).toBe(invalidValue);
  gl.getBufferSubData(arrayBuffer, 0, dst, 5);
  expect(gl.getError()).toBe(invalidValue);
  gl.getBufferSubData(arrayBuffer, 0, dst, 3, 2);
  expect(gl.getError()).toBe(invalidValue);
  gl.getBufferSubData(arrayBuffer, 0, new Float32Array(5));
  expect(gl.getError()).toBe(invalidValue);
  gl.getBufferSubData(arrayBuffer, 1, dst);
  expect(gl.getError()).toBe(invalidValue);
  const ok = new Uint8Array(8);
  bridge.bufferSubData = new Uint8Array([1, 2, 3, 4, 5, 6, 7, 8]);
  bridge.bufferSubDataLengths.length = 0;
  gl.getBufferSubData(arrayBuffer, 0, ok);
  expect(gl.getError()).toBe(noError);
  expect(bridge.bufferSubDataLengths).toEqual([8]);
  expect([...ok]).toEqual([1, 2, 3, 4, 5, 6, 7, 8]);
  gl.bindBuffer(arrayBuffer, null);
  gl.getBufferSubData(arrayBuffer, 0, ok);
  expect(gl.getError()).toBe(invalidOperation);
});

it("validates uniform array lengths and sub-ranges for real locations", () => {
  const gl2 = context();
  const gl1 = webgl1Context();
  const invalidValue = constant(gl2, "INVALID_VALUE");
  const noError = constant(gl2, "NO_ERROR");
  const program = createLinkedProgram(gl2);
  const location = gl2.getUniformLocation(program, "u");
  if (!location) throw new Error("uniform setup failed");
  gl2.useProgram(program);
  gl2.flush();
  bridge.execs.length = 0;

  gl2.uniform1fv(location, new Float32Array(0));
  expect(gl2.getError()).toBe(invalidValue);
  gl2.uniform2fv(location, new Float32Array(3));
  expect(gl2.getError()).toBe(invalidValue);
  gl2.uniform2fv(location, new Float32Array(4), 5);
  expect(gl2.getError()).toBe(invalidValue);
  gl2.uniform2fv(location, new Float32Array(4), 1, 4);
  expect(gl2.getError()).toBe(invalidValue);
  gl2.uniform1fv(location, new Float32Array(4), 4);
  expect(gl2.getError()).toBe(invalidValue);
  gl2.uniformMatrix4fv(location, false, new Float32Array(15));
  expect(gl2.getError()).toBe(invalidValue);
  gl2.uniformMatrix2x3fv(location, false, new Float32Array(11), 0, 11);
  expect(gl2.getError()).toBe(invalidValue);
  gl2.flush();
  expect(bridge.execs).toHaveLength(0);

  gl2.uniform2fv(location, new Float32Array(4), 1, 2);
  expect(gl2.getError()).toBe(noError);
  gl2.flush();
  expect(bridge.execs).toHaveLength(1);
  expect(bridge.execs[0][0]).toBe(WEBGL_CMD_OP.UNIFORM2FV);
  bridge.execs.length = 0;
  gl2.uniformMatrix4fv(location, false, new Float32Array(16));
  expect(gl2.getError()).toBe(noError);
  gl2.flush();
  expect(bridge.execs).toHaveLength(1);
  expect(bridge.execs[0][0]).toBe(WEBGL_CMD_OP.UNIFORM_MATRIX4FV);
  bridge.execs.length = 0;
  gl2.uniformMatrix2x3fv(location, false, new Float32Array(12), 0, 12);
  expect(gl2.getError()).toBe(noError);
  gl2.flush();
  gl2.uniform1fv(null, new Float32Array(0));
  expect(gl2.getError()).toBe(noError);

  const program1 = createLinkedProgram(gl1);
  const location1 = gl1.getUniformLocation(program1, "u");
  if (!location1) throw new Error("uniform setup failed");
  gl1.useProgram(program1);
  gl1.flush();
  bridge.execs.length = 0;
  gl1.uniformMatrix4fv(location1, false, new Float32Array(15));
  expect(gl1.getError()).toBe(invalidValue);
  gl1.uniform2fv(location1, new Float32Array(3));
  expect(gl1.getError()).toBe(invalidValue);
  gl1.uniform2fv(location1, new Float32Array(4), 2);
  expect(gl1.getError()).toBe(noError);
  gl1.flush();
  expect(bridge.execs).toHaveLength(1);
});

it("rejects mixing element and other buffer target kinds without corrupting shadows", () => {
  const gl1 = webgl1Context();
  const gl2 = context();
  const arrayBuffer = constant(gl1, "ARRAY_BUFFER");
  const elementBuffer = constant(gl1, "ELEMENT_ARRAY_BUFFER");
  const invalidOperation = constant(gl1, "INVALID_OPERATION");
  const noError = constant(gl1, "NO_ERROR");
  const buffer = gl1.createBuffer();
  const element = gl1.createBuffer();
  if (!buffer || !element) throw new Error("buffer creation failed");
  gl1.bindBuffer(arrayBuffer, buffer);
  expect(gl1.getError()).toBe(noError);
  gl1.bindBuffer(elementBuffer, buffer);
  expect(gl1.getError()).toBe(invalidOperation);
  gl1.bindBuffer(elementBuffer, element);
  expect(gl1.getError()).toBe(noError);
  gl1.bindBuffer(arrayBuffer, element);
  expect(gl1.getError()).toBe(invalidOperation);

  const copyBuffer = gl2.createBuffer();
  const element2 = gl2.createBuffer();
  const element3 = gl2.createBuffer();
  const uniformBuffer = gl2.createBuffer();
  const array2 = gl2.createBuffer();
  if (!copyBuffer || !element2 || !element3 || !uniformBuffer || !array2) {
    throw new Error("buffer creation failed");
  }
  gl2.bindBuffer(constant(gl2, "COPY_READ_BUFFER"), copyBuffer);
  expect(gl2.getError()).toBe(noError);
  gl2.bindBuffer(constant(gl2, "ELEMENT_ARRAY_BUFFER"), copyBuffer);
  expect(gl2.getError()).toBe(invalidOperation);
  gl2.bindBuffer(constant(gl2, "ELEMENT_ARRAY_BUFFER"), element2);
  expect(gl2.getError()).toBe(noError);
  gl2.bindBuffer(constant(gl2, "COPY_READ_BUFFER"), element2);
  expect(gl2.getError()).toBe(noError);
  gl2.bindBuffer(constant(gl2, "ELEMENT_ARRAY_BUFFER"), element3);
  expect(gl2.getError()).toBe(noError);
  gl2.bindBufferBase(constant(gl2, "UNIFORM_BUFFER"), 0, element3);
  expect(gl2.getError()).toBe(invalidOperation);
  gl2.bindBuffer(constant(gl2, "UNIFORM_BUFFER"), uniformBuffer);
  expect(gl2.getError()).toBe(noError);
  gl2.bindBuffer(constant(gl2, "ELEMENT_ARRAY_BUFFER"), uniformBuffer);
  expect(gl2.getError()).toBe(invalidOperation);
  gl2.bindBuffer(constant(gl2, "ARRAY_BUFFER"), array2);
  gl2.vertexAttribPointer(0, 1, constant(gl2, "FLOAT"), false, 0, 0);
  expect(gl2.getVertexAttrib(0, constant(gl2, "VERTEX_ATTRIB_ARRAY_BUFFER_BINDING"))).toBe(
    array2,
  );
});

it("rejects invalid createShader types", () => {
  const gl = webgl1Context();
  const invalidEnum = constant(gl, "INVALID_ENUM");
  expect(gl.createShader(0)).toBeNull();
  expect(gl.getError()).toBe(invalidEnum);
  expect(gl.createShader(constant(gl, "TRIANGLES"))).toBeNull();
  expect(gl.getError()).toBe(invalidEnum);
  expect(gl.createShader(0xdead)).toBeNull();
  expect(gl.getError()).toBe(invalidEnum);
  expect(gl.createShader(constant(gl, "VERTEX_SHADER"))).not.toBeNull();
  expect(gl.getError()).toBe(constant(gl, "NO_ERROR"));
});

it("wires uniform block reflection and fragment output queries to the bridge", () => {
  const gl2 = context();
  const program = createLinkedProgram(gl2);
  const unlinked = gl2.createProgram();
  const foreign = createLinkedProgram(webgl1Context());
  if (!unlinked) throw new Error("program creation failed");
  const invalidOperation = constant(gl2, "INVALID_OPERATION");

  expect(() => gl2.getUniformIndices(null, ["u"])).toThrow(TypeError);
  expect(() => gl2.getActiveUniformBlockParameter(null, 0, 0)).toThrow(TypeError);
  expect(() => gl2.getActiveUniforms(null, [0], 0)).toThrow(TypeError);
  expect(() => gl2.getFragDataLocation(null, "outColor")).toThrow(TypeError);

  expect(gl2.getUniformIndices(unlinked, ["u"])).toBeNull();
  expect(gl2.getError()).toBe(invalidOperation);
  expect(gl2.getActiveUniformBlockParameter(foreign, 0, 0)).toBeNull();
  expect(gl2.getError()).toBe(invalidOperation);
  expect(gl2.getActiveUniforms(unlinked, [0], 0)).toBeNull();
  expect(gl2.getError()).toBe(invalidOperation);
  expect(gl2.getFragDataLocation(unlinked, "outColor")).toBe(-1);
  expect(gl2.getError()).toBe(invalidOperation);

  const joined: string[] = [];
  bridge.getUniformIndices = (_nodeId, _program, namesJoined) => {
    joined.push(namesJoined);
    return new Uint32Array([2, 0xffffffff]);
  };
  expect(gl2.getUniformIndices(program, ["u,a", "u_b"])).toEqual(
    new Uint32Array([2, 0xffffffff]),
  );
  expect(joined).toEqual(["u,a\u0000u_b"]);
  expect(gl2.getUniformIndices(program, [])).toEqual(new Uint32Array(0));

  const blockCalls: [number, number][] = [];
  bridge.getActiveUniformBlockParameter = (_nodeId, _program, blockIndex, pname) => {
    blockCalls.push([blockIndex, pname]);
    if (pname === constant(gl2, "UNIFORM_BLOCK_ACTIVE_UNIFORM_INDICES")) {
      return new Uint32Array([1, 3]);
    }
    if (
      pname === constant(gl2, "UNIFORM_BLOCK_REFERENCED_BY_VERTEX_SHADER") ||
      pname === constant(gl2, "UNIFORM_BLOCK_REFERENCED_BY_FRAGMENT_SHADER")
    ) {
      return pname === constant(gl2, "UNIFORM_BLOCK_REFERENCED_BY_FRAGMENT_SHADER");
    }
    return 16;
  };
  const activeUniforms = constant(gl2, "UNIFORM_BLOCK_ACTIVE_UNIFORMS");
  const indicesPname = constant(gl2, "UNIFORM_BLOCK_ACTIVE_UNIFORM_INDICES");
  const fragmentShader = constant(gl2, "UNIFORM_BLOCK_REFERENCED_BY_FRAGMENT_SHADER");
  expect(gl2.getActiveUniformBlockParameter(program, 2, activeUniforms)).toBe(16);
  expect(gl2.getActiveUniformBlockParameter(program, 2, indicesPname)).toEqual(
    new Uint32Array([1, 3]),
  );
  expect(gl2.getActiveUniformBlockParameter(program, 2, fragmentShader)).toBe(true);
  expect(blockCalls).toHaveLength(3);

  const seenIndices: Uint32Array[] = [];
  bridge.getActiveUniforms = (_nodeId, _program, indices, pname) => {
    seenIndices.push(indices);
    return pname === constant(gl2, "UNIFORM_IS_ROW_MAJOR") ? [true, false] : [16, -1];
  };
  const rowMajor = constant(gl2, "UNIFORM_IS_ROW_MAJOR");
  const offset = constant(gl2, "UNIFORM_OFFSET");
  expect(gl2.getActiveUniforms(program, [4, 9], rowMajor)).toEqual([true, false]);
  if (seenIndices.length !== 1) throw new Error("uniform indices were not passed");
  expect([...seenIndices[0]]).toEqual([4, 9]);
  expect(gl2.getActiveUniforms(program, [4, 9], offset)).toEqual([16, -1]);

  const names: string[] = [];
  bridge.getFragDataLocation = (_nodeId, _program, name) => {
    names.push(name);
    return name === "outColor" ? 2 : -1;
  };
  expect(gl2.getFragDataLocation(program, "outColor")).toBe(2);
  expect(gl2.getFragDataLocation(program, "gl_FragColor")).toBe(-1);
  expect(names).toEqual(["outColor", "gl_FragColor"]);
});

it("rejects a null readPixels destination and the combined depth-stencil read types", () => {
  const gl = context();
  const read = (type: number, pixels: ArrayBufferView | null): number => {
    gl.readPixels(0, 0, 1, 1, 6408, type, pixels);
    return gl.getError();
  };
  expect(read(5121, null)).toBe(constant(gl, "INVALID_VALUE"));
  expect(read(0x8dad, new Uint8Array(32))).toBe(constant(gl, "INVALID_ENUM"));
  expect(read(0x84fa, new Uint32Array(1))).toBe(constant(gl, "INVALID_ENUM"));
  expect(read(5121, new Float32Array(1))).toBe(constant(gl, "INVALID_OPERATION"));
  expect(read(5121, new Uint8Array(4))).toBe(constant(gl, "NO_ERROR"));
});

it("dispatches readPixels to a PBO offset or a client destination", () => {
  const gl2 = context();
  const pack = constant(gl2, "PIXEL_PACK_BUFFER");
  const invalidOperation = constant(gl2, "INVALID_OPERATION");
  const invalidValue = constant(gl2, "INVALID_VALUE");
  const noError = constant(gl2, "NO_ERROR");
  const buffer = gl2.createBuffer();
  if (!buffer) throw new Error("buffer creation failed");

  gl2.readPixels(0, 0, 1, 1, 6408, 5121, 0);
  expect(gl2.getError()).toBe(invalidOperation);
  expect(bridge.readPixelsToPboCalls).toEqual([]);

  gl2.bindBuffer(pack, buffer);
  gl2.readPixels(1, 2, 3, 4, 6408, 5121, 16);
  expect(gl2.getError()).toBe(noError);
  expect(bridge.readPixelsToPboCalls).toEqual([[1, 1, 2, 3, 4, 6408, 5121, 16]]);

  gl2.readPixels(0, 0, 1, 1, 6408, 5121, new Uint8Array(4));
  expect(gl2.getError()).toBe(invalidOperation);
  gl2.readPixels(0, 0, 1, 1, 6408, 5121, -1);
  expect(gl2.getError()).toBe(invalidValue);
  gl2.readPixels(0, 0, 1, 1, 6408, 5121, Number.NaN);
  expect(gl2.getError()).toBe(invalidValue);
  expect(bridge.readPixelsToPboCalls).toHaveLength(1);

  gl2.bindBuffer(pack, null);
  const dst = new Uint8Array([9, 9, 9, 9, 9, 9, 9, 9]);
  const seenTargets: Uint8Array[] = [];
  bridge.readPixelsInto = (_nodeId, _x, _y, _w, _h, _f, _t, target) => {
    seenTargets.push(target.slice());
    target.set([5, 6], 0);
    return 2;
  };
  gl2.readPixels(0, 0, 1, 1, 6408, 5121, dst, 2);
  expect(gl2.getError()).toBe(noError);
  if (seenTargets.length !== 1) throw new Error("readPixels destination was not passed");
  expect([...seenTargets[0]]).toEqual([9, 9, 9, 9, 9, 9]);
  expect([...dst]).toEqual([9, 9, 5, 6, 9, 9, 9, 9]);

  const words = new Uint32Array(3);
  bridge.readPixelsInto = (_nodeId, _x, _y, _w, _h, _f, _t, target) => {
    expect(target.byteLength).toBe(8);
    target.set([1, 2, 3, 4], 0);
    return 4;
  };
  gl2.readPixels(0, 0, 1, 1, 6408, 5125, words, 1);
  expect(words[0]).toBe(0);
  expect([...new Uint8Array(words.buffer, 4, 4)]).toEqual([1, 2, 3, 4]);

  gl2.readPixels(0, 0, 1, 1, 6408, 5121, words, 1);
  expect(gl2.getError()).toBe(invalidOperation);

  const tiny = new Uint8Array([7, 7, 7, 7]);
  bridge.readPixelsInto = (_nodeId, _x, _y, _w, _h, _f, _t, target) => {
    expect(target.byteLength).toBe(4);
    bridge.error = invalidOperation;
    return 0;
  };
  gl2.readPixels(0, 0, 2, 2, 6408, 5121, tiny);
  expect(gl2.getError()).toBe(invalidOperation);
  expect([...tiny]).toEqual([7, 7, 7, 7]);
});

it("keeps 64-bit offsets when writing getBufferSubData into a view", () => {
  const run = (byteLength: number, offset: number): void => {
    const proxy = { BYTES_PER_ELEMENT: 1, byteLength, length: byteLength };
    bridge.unwrap = (value) => (value === proxy ? new Uint8Array(8) : undefined);
    bridge.bufferSubData = new Uint8Array([1, 2, 3, 4]);
    const written: number[] = [];
    bridge.write = (value, byteOffset, data) => {
      if (value !== proxy) return false;
      written.push(byteOffset);
      expect([...data]).toEqual([1, 2, 3, 4]);
      return true;
    };
    const ctx = context();
    const buffer = ctx.createBuffer();
    if (!buffer) throw new Error("buffer creation failed");
    ctx.bindBuffer(34962, buffer);
    ctx.bufferData(34962, new Uint8Array(8), 0x88e4);
    ctx.getBufferSubData(34962, 0, proxy, offset, 4);
    expect(ctx.getError()).toBe(constant(ctx, "NO_ERROR"));
    expect(written).toEqual([offset]);
  };

  run(4294901760, 4294901756);
  run(17179869184, 17179869180);
});

it("slices texture views by their full 64-bit srcOffset without 32-bit wrap", () => {
  const rgba = 0x1908;
  const unsignedByte = 0x1401;
  const texture2d = 0x0de1;
  const wrapped = encode((ctx) => {
    ctx.texImage2D(
      texture2d,
      0,
      rgba,
      1,
      1,
      0,
      rgba,
      unsignedByte,
      new Uint8Array(8),
      2 ** 32 + 2,
    );
  });
  const wrappedView = new DataView(wrapped.buffer, wrapped.byteOffset, wrapped.byteLength);
  expect(wrappedView.getUint32(30, true)).toBe(0);

  const contiguous = encode((ctx) => {
    ctx.texImage2D(texture2d, 0, rgba, 1, 1, 0, rgba, unsignedByte, new Uint8Array(8), 2);
  });
  const contiguousView = new DataView(
    contiguous.buffer,
    contiguous.byteOffset,
    contiguous.byteLength,
  );
  expect(contiguousView.getUint32(30, true)).toBe(6);
});

it("reads pixels into a view with a byteOffset and dstOffset", () => {
  const gl = context();
  const invalidOperation = constant(gl, "INVALID_OPERATION");
  const invalidValue = constant(gl, "INVALID_VALUE");
  const noError = constant(gl, "NO_ERROR");
  const backing = new Uint8Array(12).fill(0xff);
  const view = new Uint8Array(backing.buffer, 4, 6);
  const targets: Uint8Array[] = [];
  bridge.readPixels = new Uint8Array([10, 20, 30, 40]);
  bridge.readPixelsInto = (_nodeId, _x, _y, _w, _h, _f, _t, target) => {
    targets.push(target.slice());
    if (target.length < 4) {
      bridge.error = invalidOperation;
      return 0;
    }
    target.set(bridge.readPixels, 0);
    return 4;
  };

  gl.readPixels(0, 0, 1, 1, 6408, 5121, view, 2);
  expect(gl.getError()).toBe(noError);
  expect(targets[0]?.byteLength).toBe(4);
  expect([...backing]).toEqual([255, 255, 255, 255, 255, 255, 10, 20, 30, 40, 255, 255]);

  gl.readPixels(0, 0, 1, 1, 6408, 5121, view, -1);
  expect(gl.getError()).toBe(invalidValue);
  gl.readPixels(0, 0, 1, 1, 6408, 5121, view, 7);
  expect(gl.getError()).toBe(invalidValue);
  expect(targets).toHaveLength(1);

  gl.readPixels(0, 0, 1, 1, 6408, 5121, view, 6);
  expect(gl.getError()).toBe(invalidOperation);
  expect(targets[1]?.byteLength).toBe(0);
});

it("rejects blitFramebuffer regions that overflow a 32-bit signed difference", () => {
  const gl = context();
  const invalidValue = constant(gl, "INVALID_VALUE");
  const noError = constant(gl, "NO_ERROR");
  const mask = constant(gl, "COLOR_BUFFER_BIT");
  const filter = constant(gl, "NEAREST");
  const max = 0x7fffffff;

  for (const args of [
    [0, 0, max, max, 0, 0, 8, 8],
    [0, 0, 8, 8, 0, 0, max, max],
    [-1, -1, max - 1, max - 1, 0, 0, 8, 8],
    [-1, -1, max - 1, max - 1, -1, -1, max - 1, max - 1],
  ]) {
    gl.blitFramebuffer(args[0], args[1], args[2], args[3], args[4], args[5], args[6], args[7], mask, filter);
    expect(gl.getError()).toBe(noError);
  }
  expect(bridge.execs).toHaveLength(4);

  for (const args of [
    [-1, -1, max, max, 0, 0, 8, 8],
    [max, max, -1, -1, 0, 0, 8, 8],
    [0, 0, 8, 8, -1, -1, max, max],
    [0, 0, 8, 8, max, max, -1, -1],
    [-1, -1, max, max, -1, -1, max, max],
    [-max - 1, -max - 1, max, max, -max - 1, -max - 1, max, max],
  ]) {
    gl.blitFramebuffer(args[0], args[1], args[2], args[3], args[4], args[5], args[6], args[7], mask, filter);
    expect(gl.getError()).toBe(invalidValue);
  }
  expect(bridge.execs).toHaveLength(4);
});

it("rejects WebGL 2-only parameter queries in WebGL 1", () => {
  const gl1 = webgl1Context();
  const gl2 = context();
  const invalidEnum = constant(gl1, "INVALID_ENUM");
  const noError = constant(gl1, "NO_ERROR");
  const renderbuffer = constant(gl1, "RENDERBUFFER");
  const rbWidth = constant(gl1, "RENDERBUFFER_WIDTH");
  const rbSamples = 0x8cab;
  const texture2d = constant(gl1, "TEXTURE_2D");
  const texture3d = 0x806f;
  const texture2dArray = 0x8c1a;
  const magFilter = constant(gl1, "TEXTURE_MAG_FILTER");

  let renderbufferCalls = 0;
  bridge.getRenderbufferParameter = () => {
    renderbufferCalls += 1;
    return 4;
  };
  expect(gl1.getRenderbufferParameter(renderbuffer, rbSamples)).toBeNull();
  expect(gl1.getError()).toBe(invalidEnum);
  expect(renderbufferCalls).toBe(0);
  expect(gl1.getRenderbufferParameter(renderbuffer, rbWidth)).toBe(4);
  expect(gl1.getError()).toBe(noError);
  expect(gl2.getRenderbufferParameter(renderbuffer, constant(gl2, "RENDERBUFFER_SAMPLES"))).toBe(4);
  expect(gl2.getError()).toBe(noError);

  const texture = gl1.createTexture();
  if (!texture) throw new Error("texture creation failed");
  gl1.bindTexture(texture2d, texture);
  let texCalls = 0;
  bridge.getTexParameter = () => {
    texCalls += 1;
    return 1;
  };
  expect(gl1.getTexParameter(texture3d, magFilter)).toBeNull();
  expect(gl1.getError()).toBe(invalidEnum);
  expect(gl1.getTexParameter(texture2dArray, magFilter)).toBeNull();
  expect(gl1.getError()).toBe(invalidEnum);
  expect(texCalls).toBe(0);
  expect(gl1.getTexParameter(texture2d, magFilter)).toBe(1);
  expect(gl1.getError()).toBe(noError);
  expect(gl2.getTexParameter(texture3d, magFilter)).toBe(1);
  expect(gl2.getError()).toBe(noError);
});

it("validates drawBuffers error codes and default framebuffer state", () => {
  const gl1 = webgl1Context();
  const gl2 = context();
  const invalidEnum = constant(gl1, "INVALID_ENUM");
  const invalidOperation = constant(gl1, "INVALID_OPERATION");
  const noError = constant(gl1, "NO_ERROR");
  const none = constant(gl1, "NONE");
  const back = constant(gl1, "BACK");
  const color0 = 0x8ce0;
  const color1 = 0x8ce1;
  const drawBuffer0 = 0x8825;
  const ext = extension<DrawBuffersExtension>(gl1, "WEBGL_draw_buffers");

  ext.drawBuffersWEBGL([]);
  expect(gl1.getError()).toBe(invalidOperation);
  ext.drawBuffersWEBGL([none, none]);
  expect(gl1.getError()).toBe(invalidOperation);
  ext.drawBuffersWEBGL([color0]);
  expect(gl1.getError()).toBe(invalidOperation);
  ext.drawBuffersWEBGL([1]);
  expect(gl1.getError()).toBe(invalidEnum);
  expect(gl1.getParameter(drawBuffer0)).toBe(back);
  ext.drawBuffersWEBGL([none]);
  expect(gl1.getError()).toBe(noError);
  expect(gl1.getParameter(drawBuffer0)).toBe(none);
  ext.drawBuffersWEBGL([back]);
  expect(gl1.getError()).toBe(noError);
  expect(gl1.getParameter(drawBuffer0)).toBe(back);

  const fb = gl1.createFramebuffer();
  if (!fb) throw new Error("framebuffer creation failed");
  gl1.bindFramebuffer(constant(gl1, "FRAMEBUFFER"), fb);
  ext.drawBuffersWEBGL([none, color1]);
  expect(gl1.getError()).toBe(noError);
  ext.drawBuffersWEBGL([color1, color0]);
  expect(gl1.getError()).toBe(invalidOperation);
  ext.drawBuffersWEBGL([back]);
  expect(gl1.getError()).toBe(invalidEnum);
  bridge.execs.length = 0;
  ext.drawBuffersWEBGL([]);
  expect(gl1.getError()).toBe(noError);
  expect(bridge.execs).toHaveLength(1);

  gl2.drawBuffers([]);
  expect(gl2.getError()).toBe(invalidOperation);
  gl2.drawBuffers([none, none]);
  expect(gl2.getError()).toBe(invalidOperation);
  const fb2 = gl2.createFramebuffer();
  if (!fb2) throw new Error("framebuffer creation failed");
  gl2.bindFramebuffer(constant(gl2, "FRAMEBUFFER"), fb2);
  gl2.drawBuffers([none, color1]);
  expect(gl2.getError()).toBe(noError);
  gl2.drawBuffers([back]);
  expect(gl2.getError()).toBe(invalidOperation);
  gl2.drawBuffers([back, 0x9999]);
  expect(gl2.getError()).toBe(invalidEnum);
});

it("reports internal format sample counts with WebGL 2 format and extension rules", () => {
  const gl = context();
  const renderbuffer = constant(gl, "RENDERBUFFER");
  const samples = constant(gl, "SAMPLES");
  const invalidEnum = constant(gl, "INVALID_ENUM");
  const noError = constant(gl, "NO_ERROR");

  expect(gl.getInternalformatParameter(renderbuffer, constant(gl, "RGBA8"), samples)).toEqual(
    new Int32Array([4]),
  );
  expect(gl.getInternalformatParameter(renderbuffer, constant(gl, "R8"), samples)).toEqual(
    new Int32Array([4]),
  );
  expect(gl.getInternalformatParameter(renderbuffer, constant(gl, "RGB565"), samples)).toEqual(
    new Int32Array([4]),
  );
  expect(
    gl.getInternalformatParameter(renderbuffer, constant(gl, "SRGB8_ALPHA8"), samples),
  ).toEqual(new Int32Array([4]));
  expect(
    gl.getInternalformatParameter(renderbuffer, constant(gl, "DEPTH24_STENCIL8"), samples),
  ).toEqual(new Int32Array([4]));
  expect(gl.getError()).toBe(noError);

  const integer = gl.getInternalformatParameter(renderbuffer, constant(gl, "R32I"), samples);
  expect(integer).toBeInstanceOf(Int32Array);
  expect(integer?.length).toBe(0);
  const integerUi = gl.getInternalformatParameter(renderbuffer, constant(gl, "RGB10_A2UI"), samples);
  expect(integerUi).toBeInstanceOf(Int32Array);
  expect(integerUi?.length).toBe(0);
  expect(gl.getError()).toBe(noError);

  for (const name of ["RGB8_SNORM", "RGB16F", "RGB32F", "RGB9_E5", "SRGB8"]) {
    expect(
      gl.getInternalformatParameter(renderbuffer, constant(gl, name), samples),
    ).toBeNull();
    expect(gl.getError()).toBe(invalidEnum);
  }
  for (const name of ["RGB", "RGBA"]) {
    const unsized = gl.getInternalformatParameter(renderbuffer, constant(gl, name), samples);
    expect(unsized).toBeInstanceOf(Int32Array);
    expect(unsized?.length).toBe(0);
    expect(gl.getError()).toBe(noError);
  }

  // Negative controls for target, pname, and extension-gated float formats.
  expect(gl.getInternalformatParameter(constant(gl, "TEXTURE_2D"), constant(gl, "RGBA8"), samples)).toBeNull();
  expect(gl.getError()).toBe(invalidEnum);
  expect(gl.getInternalformatParameter(renderbuffer, constant(gl, "RGBA8"), -1)).toBeNull();
  expect(gl.getError()).toBe(invalidEnum);
  expect(gl.getInternalformatParameter(renderbuffer, constant(gl, "R16F"), samples)).toBeNull();
  expect(gl.getError()).toBe(invalidEnum);
  expect(gl.getInternalformatParameter(renderbuffer, constant(gl, "R32F"), samples)).toBeNull();
  expect(gl.getError()).toBe(invalidEnum);

  gl.getExtension("EXT_color_buffer_half_float");
  expect(gl.getInternalformatParameter(renderbuffer, constant(gl, "R16F"), samples)).toEqual(
    new Int32Array([4]),
  );
  expect(gl.getInternalformatParameter(renderbuffer, constant(gl, "RGBA16F"), samples)).toEqual(
    new Int32Array([4]),
  );
  expect(gl.getInternalformatParameter(renderbuffer, constant(gl, "R32F"), samples)).toBeNull();
  expect(gl.getError()).toBe(invalidEnum);

  gl.getExtension("EXT_color_buffer_float");
  expect(gl.getInternalformatParameter(renderbuffer, constant(gl, "R32F"), samples)).toEqual(
    new Int32Array([4]),
  );
  expect(
    gl.getInternalformatParameter(renderbuffer, constant(gl, "R11F_G11F_B10F"), samples),
  ).toEqual(new Int32Array([4]));
  expect(gl.getError()).toBe(noError);
});

it("tracks generic vertex attribute types and preserves exact integer bits", () => {
  const ctx = context();
  const current = constant(ctx, "CURRENT_VERTEX_ATTRIB");
  const invalidValue = constant(ctx, "INVALID_VALUE");
  const noError = constant(ctx, "NO_ERROR");

  ctx.vertexAttrib1f(1, 5);
  expect(ctx.getVertexAttrib(1, current)).toEqual(new Float32Array([5, 0, 0, 1]));
  ctx.vertexAttrib2fv(2, [1, -2]);
  expect(ctx.getVertexAttrib(2, current)).toEqual(new Float32Array([1, -2, 0, 1]));
  ctx.vertexAttrib3fv(3, new Float32Array([1, -2, 3]));
  expect(ctx.getVertexAttrib(3, current)).toEqual(new Float32Array([1, -2, 3, 1]));
  ctx.vertexAttrib4f(4, 1, 2, 3, 4);
  expect(ctx.getVertexAttrib(4, current)).toEqual(new Float32Array([1, 2, 3, 4]));

  // Rust reports CURRENT_VERTEX_ATTRIB as f32; integer writes must not round through it.
  bridge.getVertexAttrib = (_nodeId, _index, pname) =>
    pname === current ? new Float32Array([2147483648, -1, 1, 2]) : null;
  ctx.vertexAttribI4i(5, 0x7fffffff, -1, 1, 2);
  const signed = ctx.getVertexAttrib(5, current);
  expect(signed).toBeInstanceOf(Int32Array);
  expect(signed).toEqual(new Int32Array([2147483647, -1, 1, 2]));
  ctx.vertexAttribI4ui(6, 0, 1, 0xffffffff, 0x80000000);
  const unsigned = ctx.getVertexAttrib(6, current);
  expect(unsigned).toBeInstanceOf(Uint32Array);
  expect(unsigned).toEqual(new Uint32Array([0, 1, 0xffffffff, 0x80000000]));
  ctx.vertexAttribI4iv(7, new Int32Array([-2147483648, 3, -4, 5]));
  expect(ctx.getVertexAttrib(7, current)).toEqual(new Int32Array([-2147483648, 3, -4, 5]));
  ctx.vertexAttribI4uiv(8, new Uint32Array([1, 0xffffffff, 3, 4]));
  expect(ctx.getVertexAttrib(8, current)).toEqual(new Uint32Array([1, 0xffffffff, 3, 4]));
  bridge.getVertexAttrib = undefined;

  ctx.vertexAttrib2fv(9, [1]);
  expect(ctx.getError()).toBe(invalidValue);
  ctx.vertexAttrib4fv(9, [1, 2, 3]);
  expect(ctx.getError()).toBe(invalidValue);
  ctx.vertexAttribI4iv(9, [1, 2, 3]);
  expect(ctx.getError()).toBe(invalidValue);
  ctx.vertexAttribI4uiv(9, new Uint32Array([1, 2, 3]));
  expect(ctx.getError()).toBe(invalidValue);

  // Negative control: a full vector updates the shadow and leaves no error.
  ctx.vertexAttrib4fv(9, [1, 2, 3, 4]);
  expect(ctx.getError()).toBe(noError);
  expect(ctx.getVertexAttrib(9, current)).toEqual(new Float32Array([1, 2, 3, 4]));
});

it("rejects non-integer vertexAttribIPointer types", () => {
  const gl = context();
  const invalidEnum = constant(gl, "INVALID_ENUM");
  const noError = constant(gl, "NO_ERROR");

  gl.vertexAttribIPointer(0, 1, constant(gl, "FLOAT"), 0, 0);
  expect(gl.getError()).toBe(invalidEnum);
  gl.vertexAttribIPointer(0, 4, constant(gl, "INT_2_10_10_10_REV"), 0, 0);
  expect(gl.getError()).toBe(invalidEnum);
  gl.vertexAttribIPointer(0, 4, constant(gl, "UNSIGNED_INT_2_10_10_10_REV"), 0, 0);
  expect(gl.getError()).toBe(invalidEnum);
  gl.vertexAttribIPointer(0, 1, constant(gl, "UNSIGNED_INT"), 0, 0);
  expect(gl.getError()).toBe(noError);
});

it("validates invalidateSubFramebuffer dimensions before forwarding", () => {
  const gl = context();
  const readFramebuffer = constant(gl, "READ_FRAMEBUFFER");
  const color0 = constant(gl, "COLOR_ATTACHMENT0");
  const invalidValue = constant(gl, "INVALID_VALUE");
  const noError = constant(gl, "NO_ERROR");

  gl.invalidateSubFramebuffer(readFramebuffer, [color0], 0, 0, -1, 1);
  expect(gl.getError()).toBe(invalidValue);
  gl.invalidateSubFramebuffer(readFramebuffer, [color0], 0, 0, 1, -1);
  expect(gl.getError()).toBe(invalidValue);
  gl.invalidateSubFramebuffer(readFramebuffer, [color0], -5, -5, 10, 10);
  expect(gl.getError()).toBe(noError);
});

it("validates uniform block program ownership, argument types, and unsigned indices", () => {
  const gl = context();
  const other = makeWebGLContext({ _id: 7, width: 4, height: 4 }, "webgl2", {});
  if (!(other instanceof WebGL2RenderingContext)) throw new Error("context creation failed");
  const invalidOperation = constant(gl, "INVALID_OPERATION");
  const noError = constant(gl, "NO_ERROR");
  const invalidIndex = constant(gl, "INVALID_INDEX");
  const valid = createLinkedProgram(gl);
  const foreign = createLinkedProgram(other);
  const deleted = createLinkedProgram(gl);
  gl.deleteProgram(deleted);

  expect(() => gl.getUniformBlockIndex(null, "Block")).toThrow(TypeError);
  expect(() => gl.getActiveUniformBlockName(null, 0)).toThrow(TypeError);
  expect(() => gl.uniformBlockBinding(null, 0, 0)).toThrow(TypeError);
  expect(gl.getError()).toBe(noError);

  let indexCalls = 0;
  let nameCalls = 0;
  bridge.getUniformBlockIndex = () => {
    indexCalls += 1;
    return 0;
  };
  bridge.getActiveUniformBlockName = () => {
    nameCalls += 1;
    return "Block";
  };

  expect(gl.getUniformBlockIndex(foreign, "Block")).toBe(invalidIndex);
  expect(gl.getError()).toBe(invalidOperation);
  expect(gl.getActiveUniformBlockName(foreign, 0)).toBeNull();
  expect(gl.getError()).toBe(invalidOperation);
  expect(gl.getUniformBlockIndex(deleted, "Block")).toBe(invalidIndex);
  expect(gl.getError()).toBe(invalidOperation);
  expect(gl.getActiveUniformBlockName(deleted, 0)).toBeNull();
  expect(gl.getError()).toBe(invalidOperation);
  expect(indexCalls).toBe(0);
  expect(nameCalls).toBe(0);

  gl.flush();
  bridge.execs.length = 0;
  gl.uniformBlockBinding(foreign, 0, 0);
  expect(gl.getError()).toBe(invalidOperation);
  gl.uniformBlockBinding(deleted, 0, 0);
  expect(gl.getError()).toBe(invalidOperation);
  gl.flush();
  expect(bridge.execs.length).toBe(0);

  bridge.getUniformBlockIndex = () => {
    indexCalls += 1;
    return -1;
  };
  expect(gl.getUniformBlockIndex(valid, "Block")).toBe(invalidIndex);
  expect(gl.getError()).toBe(noError);
  bridge.getUniformBlockIndex = () => {
    indexCalls += 1;
    return 2;
  };
  expect(gl.getUniformBlockIndex(valid, "Block")).toBe(2);
  expect(gl.getError()).toBe(noError);
  expect(indexCalls).toBe(2);

  bridge.getActiveUniformBlockName = () => {
    nameCalls += 1;
    return "";
  };
  expect(gl.getActiveUniformBlockName(valid, 0)).toBeNull();
  expect(gl.getError()).toBe(noError);
  bridge.getActiveUniformBlockName = () => {
    nameCalls += 1;
    return "Transform";
  };
  expect(gl.getActiveUniformBlockName(valid, 0)).toBe("Transform");
  expect(gl.getError()).toBe(noError);
  expect(nameCalls).toBe(2);

  bridge.execs.length = 0;
  gl.uniformBlockBinding(valid, 1, 2);
  gl.flush();
  expect(gl.getError()).toBe(noError);
  expect(bridge.execs).toHaveLength(1);
  expect(bridge.execs[0][0]).toBe(WEBGL_CMD_OP.UNIFORM_BLOCK_BINDING);
});

it("keeps deleted framebuffer attachments named until detached", () => {
  const ctx = context();
  const framebufferTarget = constant(ctx, "FRAMEBUFFER");
  const color0 = constant(ctx, "COLOR_ATTACHMENT0");
  const texture2d = constant(ctx, "TEXTURE_2D");
  const objectName = constant(ctx, "FRAMEBUFFER_ATTACHMENT_OBJECT_NAME");
  const objectType = constant(ctx, "FRAMEBUFFER_ATTACHMENT_OBJECT_TYPE");
  const textureKind = constant(ctx, "TEXTURE");
  const renderbufferKind = constant(ctx, "RENDERBUFFER");
  const none = constant(ctx, "NONE");

  const texture = ctx.createTexture();
  const framebuffer = ctx.createFramebuffer();
  if (!texture || !framebuffer) throw new Error("object creation failed");
  const textureName = WebGLObject.nameOf(texture);

  // Rust reports the attachment as cleared after deletion; the shim remembers the wrapper.
  bridge.attachment = { name: 0, type: 0 };
  ctx.bindFramebuffer(framebufferTarget, framebuffer);
  ctx.framebufferTexture2D(framebufferTarget, color0, texture2d, texture, 0);
  ctx.bindFramebuffer(framebufferTarget, null);
  ctx.deleteTexture(texture);
  expect(ctx.isTexture(texture)).toBe(false);
  ctx.bindFramebuffer(framebufferTarget, framebuffer);
  expect(ctx.getFramebufferAttachmentParameter(framebufferTarget, color0, objectName)).toBe(
    texture,
  );
  expect(ctx.getFramebufferAttachmentParameter(framebufferTarget, color0, objectType)).toBe(
    textureKind,
  );

  // A backend that keeps the name still needs the removed wrapper mapped back.
  bridge.attachment = { name: textureName, type: textureKind };
  expect(ctx.getFramebufferAttachmentParameter(framebufferTarget, color0, objectName)).toBe(
    texture,
  );

  bridge.attachment = { name: 0, type: 0 };
  ctx.framebufferTexture2D(framebufferTarget, color0, texture2d, null, 0);
  expect(ctx.getFramebufferAttachmentParameter(framebufferTarget, color0, objectName)).toBeNull();
  expect(ctx.getFramebufferAttachmentParameter(framebufferTarget, color0, objectType)).toBe(none);

  // Deleting while the framebuffer is bound detaches it immediately.
  const boundTexture = ctx.createTexture();
  if (!boundTexture) throw new Error("object creation failed");
  ctx.framebufferTexture2D(framebufferTarget, color0, texture2d, boundTexture, 0);
  ctx.deleteTexture(boundTexture);
  expect(ctx.getFramebufferAttachmentParameter(framebufferTarget, color0, objectName)).toBeNull();
  expect(ctx.getFramebufferAttachmentParameter(framebufferTarget, color0, objectType)).toBe(none);

  // Renderbuffer attachments follow the same rule.
  const renderbuffer = ctx.createRenderbuffer();
  if (!renderbuffer) throw new Error("object creation failed");
  ctx.framebufferRenderbuffer(framebufferTarget, color0, renderbufferKind, renderbuffer);
  ctx.bindFramebuffer(framebufferTarget, null);
  ctx.deleteRenderbuffer(renderbuffer);
  expect(ctx.isRenderbuffer(renderbuffer)).toBe(false);
  ctx.bindFramebuffer(framebufferTarget, framebuffer);
  expect(ctx.getFramebufferAttachmentParameter(framebufferTarget, color0, objectName)).toBe(
    renderbuffer,
  );
  expect(ctx.getFramebufferAttachmentParameter(framebufferTarget, color0, objectType)).toBe(
    renderbufferKind,
  );

  // Default framebuffer queries pass straight through to the backend.
  ctx.bindFramebuffer(framebufferTarget, null);
  bridge.attachment = { name: 0, type: constant(ctx, "FRAMEBUFFER_DEFAULT") };
  expect(
    ctx.getFramebufferAttachmentParameter(
      framebufferTarget,
      constant(ctx, "BACK"),
      objectType,
    ),
  ).toBe(constant(ctx, "FRAMEBUFFER_DEFAULT"));
});

it("keeps getBufferSubData bound to the recreated copy-write buffer", () => {
  const gl = context();
  const copyRead = constant(gl, "COPY_READ_BUFFER");
  const copyWrite = constant(gl, "COPY_WRITE_BUFFER");
  const staticDraw = constant(gl, "STATIC_DRAW");
  const streamRead = constant(gl, "STREAM_READ");
  const invalidOperation = constant(gl, "INVALID_OPERATION");
  const noError = constant(gl, "NO_ERROR");
  const source = gl.createBuffer();
  const destination = gl.createBuffer();
  if (!source || !destination) throw new Error("buffer creation failed");
  const out = new Uint8Array(8);

  gl.bindBuffer(copyRead, source);
  gl.bufferData(copyRead, new Uint8Array([1, 2, 3, 4, 5, 6, 7, 8]), staticDraw);
  gl.bindBuffer(copyWrite, destination);
  gl.bufferData(copyWrite, 8, streamRead);
  gl.copyBufferSubData(copyRead, copyWrite, 0, 0, 8);
  bridge.bufferSubData = new Uint8Array([1, 2, 3, 4, 5, 6, 7, 8]);
  gl.getBufferSubData(copyWrite, 0, out);
  expect(gl.getError()).toBe(noError);
  expect([...out]).toEqual([1, 2, 3, 4, 5, 6, 7, 8]);

  gl.deleteBuffer(destination);
  bridge.bufferSubData = new Uint8Array(0);
  gl.getBufferSubData(copyWrite, 0, out);
  expect(gl.getError()).toBe(invalidOperation);

  const recreated = gl.createBuffer();
  if (!recreated) throw new Error("buffer creation failed");
  gl.bindBuffer(copyWrite, recreated);
  gl.bufferData(copyWrite, 8, streamRead);
  bridge.bufferSubData = new Uint8Array(8);
  out.fill(9);
  gl.getBufferSubData(copyWrite, 0, out);
  expect(gl.getError()).toBe(noError);
  expect([...out]).toEqual([0, 0, 0, 0, 0, 0, 0, 0]);
});

it("matches WPT idlharness WebGL prototypes, constants, and operation lengths", () => {
  expect(Object.getPrototypeOf(WebGLRenderingContext)).toBe(Function.prototype);
  expect(Object.getPrototypeOf(WebGL2RenderingContext)).toBe(Function.prototype);
  expect(Reflect.get(WebGLRenderingContext, "RGBA8")).toBe(0x8058);
  expect(Reflect.get(WebGLRenderingContext.prototype, "RGBA8")).toBe(0x8058);
  expect(WebGLRenderingContext.length).toBe(0);
  expect(WebGL2RenderingContext.length).toBe(0);
  expect(WebGLContextEvent.length).toBe(1);
  expect(WebGLBuffer.prototype instanceof WebGLObject).toBe(true);

  const expected: [string, number][] = [
    ["bufferData", 3],
    ["compressedTexImage2D", 7],
    ["compressedTexSubImage2D", 8],
    ["drawingBufferStorage", 3],
    ["texImage2D", 6],
    ["texSubImage2D", 7],
  ];
  for (const [name, length] of expected) {
    expect(Reflect.get(WebGLRenderingContext.prototype, name)).toHaveProperty("length", length);
    expect(Reflect.get(WebGL2RenderingContext.prototype, name)).toHaveProperty("length", length);
  }
  const webgl2Expected: [string, number][] = [
    ["compressedTexImage3D", 8],
    ["compressedTexSubImage3D", 10],
    ["texImage3D", 10],
    ["texSubImage3D", 11],
  ];
  for (const [name, length] of webgl2Expected) {
    expect(Reflect.get(WebGL2RenderingContext.prototype, name)).toHaveProperty("length", length);
  }
});

it("exports WebGLObject from buildDocument", () => {
  // oxlint-disable-next-line kitesurf/no-chained-type-assertions -- partial DomHandle fixture.
  const dom = {
    documentNodeId: () => 0,
    startupScan: () => ({ namedIds: [], shadowTemplates: [] }),
  } as unknown as Parameters<typeof buildDocument>[0];
  const built = buildDocument(dom, {
    pageUrl: "https://example.test/webgl",
    initialCookieString: "",
  });
  expect(built.WebGLObject).toBe(WebGLObject);
});

it("encodes sampleCoverage and reads coverage state from the bridge", () => {
  const encoded = encode((ctx) => ctx.sampleCoverage(0.25, true));
  expect(encoded).toHaveLength(9);
  expect(encoded[0]).toBe(WEBGL_CMD_OP.SAMPLE_COVERAGE);
  const view = new DataView(encoded.buffer, encoded.byteOffset, encoded.byteLength);
  expect(view.getFloat32(1, true)).toBe(0.25);
  expect(view.getUint32(5, true)).toBe(1);

  // Negative control: falsy invert values encode zero.
  expect(encode((ctx) => ctx.sampleCoverage(0, 0))).toEqual(
    Uint8Array.from([WEBGL_CMD_OP.SAMPLE_COVERAGE, 0, 0, 0, 0, 0, 0, 0, 0]),
  );

  const gl = context();
  const valuePname = constant(gl, "SAMPLE_COVERAGE_VALUE");
  const invertPname = constant(gl, "SAMPLE_COVERAGE_INVERT");
  bridge.getParameter = (_nodeId, pname) => (pname === valuePname ? 0.5 : pname === invertPname);
  expect(gl.getParameter(valuePname)).toBe(0.5);
  expect(gl.getParameter(invertPname)).toBe(true);
  bridge.getParameter = (_nodeId, pname) => (pname === valuePname ? 0 : false);
  expect(gl.getParameter(valuePname)).toBe(0);
  expect(gl.getParameter(invertPname)).toBe(false);
});

it("validates active uniform and attribute queries and program state", () => {
  const gl = context();
  const unlinked = gl.createProgram();
  const program = createLinkedProgram(gl);
  const deleted = createLinkedProgram(gl);
  const foreign = createLinkedProgram(webgl1Context());
  if (!unlinked) throw new Error("program creation failed");
  const invalidValue = constant(gl, "INVALID_VALUE");
  const invalidOperation = constant(gl, "INVALID_OPERATION");
  const noError = constant(gl, "NO_ERROR");

  const uniformType = constant(gl, "FLOAT_VEC4");
  const uniformCalls: number[] = [];
  bridge.getActiveUniform = (_nodeId, _program, index) => {
    uniformCalls.push(index);
    return index === 0 ? { name: "u_color", size: 1, type: uniformType } : null;
  };
  const uniform = gl.getActiveUniform(program, 0);
  expect(uniform?.name).toBe("u_color");
  expect(uniform?.size).toBe(1);
  expect(uniform?.type).toBe(uniformType);
  expect(gl.getError()).toBe(noError);
  expect(uniformCalls).toEqual([0]);

  expect(gl.getActiveUniform(program, 1)).toBeNull();
  expect(gl.getError()).toBe(invalidValue);
  expect(gl.getActiveUniform(program, -1)).toBeNull();
  expect(gl.getError()).toBe(invalidValue);
  expect(gl.getActiveUniform(unlinked, 0)).toBeNull();
  expect(gl.getError()).toBe(invalidValue);
  expect(gl.getActiveUniform(foreign, 0)).toBeNull();
  expect(gl.getError()).toBe(invalidOperation);
  gl.deleteProgram(deleted);
  expect(gl.getActiveUniform(deleted, 0)).toBeNull();
  expect(gl.getError()).toBe(invalidValue);
  expect(() => gl.getActiveUniform(null, 0)).toThrow(TypeError);
  expect(gl.getError()).toBe(noError);
  expect(uniformCalls).toEqual([0, 1]);

  const attribType = constant(gl, "FLOAT_VEC2");
  const attribCalls: number[] = [];
  bridge.getActiveAttrib = (_nodeId, _program, index) => {
    attribCalls.push(index);
    return index === 0 ? { name: "a_pos", size: 1, type: attribType } : null;
  };
  const attrib = gl.getActiveAttrib(program, 0);
  expect(attrib?.name).toBe("a_pos");
  expect(attrib?.type).toBe(attribType);
  expect(gl.getError()).toBe(noError);

  expect(gl.getActiveAttrib(program, 1)).toBeNull();
  expect(gl.getError()).toBe(invalidValue);
  expect(gl.getActiveAttrib(program, -1)).toBeNull();
  expect(gl.getError()).toBe(invalidValue);
  expect(gl.getActiveAttrib(unlinked, 0)).toBeNull();
  expect(gl.getError()).toBe(invalidValue);
  expect(gl.getActiveAttrib(foreign, 0)).toBeNull();
  expect(gl.getError()).toBe(invalidOperation);
  expect(gl.getActiveAttrib(deleted, 0)).toBeNull();
  expect(gl.getError()).toBe(invalidValue);
  expect(() => gl.getActiveAttrib(null, 0)).toThrow(TypeError);
  expect(gl.getError()).toBe(noError);
  expect(attribCalls).toEqual([0, 1]);
});

it("tracks element array and vertex array bindings across VAO switches and deletes", () => {
  const gl = context();
  const elementArrayBuffer = constant(gl, "ELEMENT_ARRAY_BUFFER");
  const elementArrayBinding = constant(gl, "ELEMENT_ARRAY_BUFFER_BINDING");
  const vertexArrayBinding = constant(gl, "VERTEX_ARRAY_BINDING");
  const defaultBuffer = gl.createBuffer();
  const vaoA = gl.createVertexArray();
  const bufferA = gl.createBuffer();
  const vaoB = gl.createVertexArray();
  const bufferB = gl.createBuffer();
  if (!defaultBuffer || !vaoA || !bufferA || !vaoB || !bufferB) {
    throw new Error("object creation failed");
  }

  const KIND_BUFFER = 1;
  const KIND_VERTEX_ARRAY = 7;
  let boundVao = 0;
  const elementByVao = new Map<number, number>();

  bridge.getParameter = (_nodeId, pname) => {
    if (pname === vertexArrayBinding) return boundVao;
    if (pname === elementArrayBinding) return elementByVao.get(boundVao) ?? 0;
    return 0;
  };
  bridge.onExec = (bytes) => {
    const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
    for (let at = 0; at < bytes.length; ) {
      const op = bytes[at];
      if (op === WEBGL_CMD_OP.BIND_VERTEX_ARRAY) {
        boundVao = view.getUint32(at + 1, true);
        at += 5;
      } else if (op === WEBGL_CMD_OP.BIND_BUFFER) {
        const target = view.getUint32(at + 1, true);
        const id = view.getUint32(at + 5, true);
        if (target === elementArrayBuffer) elementByVao.set(boundVao, id);
        at += 9;
      } else {
        throw new Error(`unexpected opcode ${op}`);
      }
    }
  };
  bridge.onDelete = (kind, id) => {
    if (kind === KIND_BUFFER && (elementByVao.get(boundVao) ?? 0) === id) {
      elementByVao.set(boundVao, 0);
    }
    if (kind === KIND_VERTEX_ARRAY && boundVao === id) boundVao = 0;
  };

  gl.bindVertexArray(vaoA);
  gl.bindBuffer(elementArrayBuffer, bufferA);
  expect(gl.getParameter(elementArrayBinding)).toBe(bufferA);
  gl.bindVertexArray(vaoB);
  expect(gl.getParameter(elementArrayBinding)).toBeNull();
  gl.bindBuffer(elementArrayBuffer, bufferB);
  expect(gl.getParameter(elementArrayBinding)).toBe(bufferB);
  gl.bindVertexArray(vaoA);
  expect(gl.getParameter(elementArrayBinding)).toBe(bufferA);

  // Deleting clears the binding in the active VAO but not in the inactive one.
  gl.deleteBuffer(bufferA);
  expect(gl.getParameter(elementArrayBinding)).toBeNull();
  gl.deleteBuffer(bufferB);
  expect(gl.getParameter(elementArrayBinding)).toBeNull();
  gl.bindVertexArray(vaoB);
  expect(gl.getParameter(elementArrayBinding)).toBe(bufferB);
  expect(gl.isBuffer(bufferB)).toBe(false);

  // Deleting the bound VAO restores the default VAO and its element buffer binding.
  gl.bindVertexArray(null);
  gl.bindBuffer(elementArrayBuffer, defaultBuffer);
  expect(gl.getParameter(elementArrayBinding)).toBe(defaultBuffer);
  gl.bindVertexArray(vaoA);
  expect(gl.getParameter(vertexArrayBinding)).toBe(vaoA);
  expect(gl.getParameter(elementArrayBinding)).toBeNull();
  gl.deleteVertexArray(vaoA);
  expect(gl.getParameter(vertexArrayBinding)).toBeNull();
  expect(gl.getParameter(elementArrayBinding)).toBe(defaultBuffer);
});

it("brand-checks is* methods before the null argument check", () => {
  const names = [
    "isBuffer",
    "isFramebuffer",
    "isProgram",
    "isRenderbuffer",
    "isShader",
    "isTexture",
  ] as const;
  for (const ctor of [WebGLRenderingContext, WebGL2RenderingContext]) {
    for (const name of names) {
      const method = Reflect.get(ctor.prototype, name) as (...args: unknown[]) => unknown;
      expect(() => Reflect.apply(method, null, [null])).toThrow(TypeError);
      expect(() => Reflect.apply(method, {}, [null])).toThrow(TypeError);
    }
  }
  for (const gl of [webgl1Context(), context()]) {
    for (const name of names) {
      const method = Reflect.get(gl, name) as (...args: unknown[]) => unknown;
      expect(Reflect.apply(method, gl, [null])).toBe(false);
      expect(Reflect.apply(method, gl, [undefined])).toBe(false);
    }
  }
});

it("exposes the EXT_color_buffer_half_float constants on one cached object", () => {
  for (const gl of [webgl1Context(), context()]) {
    const ext = gl.getExtension("EXT_color_buffer_half_float") as Record<string, number> | null;
    if (!ext) throw new Error("missing EXT_color_buffer_half_float");
    expect(ext.RGBA16F_EXT).toBe(0x881a);
    expect(ext.RGB16F_EXT).toBe(0x881b);
    expect(ext.FRAMEBUFFER_ATTACHMENT_COMPONENT_TYPE_EXT).toBe(0x8211);
    expect(ext.UNSIGNED_NORMALIZED_EXT).toBe(0x8c17);
    expect(gl.getExtension("ext_color_buffer_half_float")).toBe(ext);
    expect(gl.getError()).toBe(0);
  }
  expect(context().getExtension("EXT_not_real")).toBeNull();
});

it("keeps deleted attached textures alive until the last framebuffer releases them", () => {
  const gl = context();
  const framebufferTarget = constant(gl, "FRAMEBUFFER");
  const color0 = constant(gl, "COLOR_ATTACHMENT0");
  const texture2d = constant(gl, "TEXTURE_2D");
  const renderbufferTarget = constant(gl, "RENDERBUFFER");
  const texture = gl.createTexture();
  const framebuffer = gl.createFramebuffer();
  if (!texture || !framebuffer) throw new Error("object creation failed");
  const textureName = WebGLObject.nameOf(texture);
  bridge.deleteCalls.length = 0;

  gl.bindFramebuffer(framebufferTarget, framebuffer);
  gl.framebufferTexture2D(framebufferTarget, color0, texture2d, texture, 0);
  gl.bindFramebuffer(framebufferTarget, null);
  gl.deleteTexture(texture);
  expect(gl.isTexture(texture)).toBe(false);
  expect(bridge.deleteCalls).toEqual([]);

  // Negative control: an unattached object still reaches the backend immediately.
  const loose = gl.createTexture();
  if (!loose) throw new Error("texture creation failed");
  const looseName = WebGLObject.nameOf(loose);
  gl.deleteTexture(loose);
  expect(bridge.deleteCalls).toEqual([[1, 4, looseName]]);
  bridge.deleteCalls.length = 0;

  // Detaching the deleted attachment releases its deferred backend delete.
  gl.bindFramebuffer(framebufferTarget, framebuffer);
  gl.framebufferTexture2D(framebufferTarget, color0, texture2d, null, 0);
  expect(bridge.deleteCalls).toEqual([[1, 4, textureName]]);
  gl.bindFramebuffer(framebufferTarget, null);

  // Renderbuffer attachments defer the same way until their framebuffer goes.
  const renderbuffer = gl.createRenderbuffer();
  const framebuffer2 = gl.createFramebuffer();
  if (!renderbuffer || !framebuffer2) throw new Error("object creation failed");
  const renderbufferName = WebGLObject.nameOf(renderbuffer);
  const framebuffer2Name = WebGLObject.nameOf(framebuffer2);
  bridge.deleteCalls.length = 0;
  gl.bindFramebuffer(framebufferTarget, framebuffer2);
  gl.framebufferRenderbuffer(framebufferTarget, color0, renderbufferTarget, renderbuffer);
  gl.bindFramebuffer(framebufferTarget, null);
  gl.deleteRenderbuffer(renderbuffer);
  expect(bridge.deleteCalls).toEqual([]);
  gl.deleteFramebuffer(framebuffer2);
  expect(bridge.deleteCalls).toEqual([
    [1, 5, framebuffer2Name],
    [1, 6, renderbufferName],
  ]);
});

it("rejects invalid uniform names and accepts array and struct paths", () => {
  const gl = webgl1Context();
  const program = createLinkedProgram(gl);
  const invalidValue = constant(gl, "INVALID_VALUE");
  const noError = constant(gl, "NO_ERROR");
  for (const symbol of ['"', "$", "`", "@", "\\", "'"]) {
    expect(gl.getUniformLocation(program, `u_value${symbol}`)).toBeNull();
    expect(gl.getError()).toBe(invalidValue);
    gl.bindAttribLocation(program, 1, `a_value${symbol}`);
    expect(gl.getError()).toBe(invalidValue);
    expect(gl.getAttribLocation(program, `a_value${symbol}`)).toBe(-1);
    expect(gl.getError()).toBe(invalidValue);
  }
  expect(gl.getUniformLocation(program, "u_struct.field")).not.toBeNull();
  expect(gl.getUniformLocation(program, "u_array[3]")).not.toBeNull();
  expect(gl.getError()).toBe(noError);
  expect(gl.getUniformLocation(program, "a".repeat(257))).toBeNull();
  expect(gl.getError()).toBe(invalidValue);
});

it("echoes requested antialias on WebGL 2 while WebGL 1 reports the backend value", () => {
  bridge.contextAttributes = {
    alpha: true,
    antialias: false,
    depth: true,
    desynchronized: false,
    failIfMajorPerformanceCaveat: false,
    powerPreference: "default",
    premultipliedAlpha: true,
    preserveDrawingBuffer: false,
    stencil: false,
    xrCompatible: false,
  };
  const gl2Default = makeWebGLContext({ _id: 11, width: 4, height: 4 }, "webgl2", {});
  const gl2False = makeWebGLContext(
    { _id: 12, width: 4, height: 4 },
    "webgl2",
    { antialias: false },
  );
  const gl1 = makeWebGLContext({ _id: 13, width: 4, height: 4 }, "webgl", { antialias: true });
  if (!gl2Default || !gl2False || !gl1) throw new Error("context creation failed");
  expect(gl2Default.getContextAttributes()?.antialias).toBe(true);
  expect(gl2False.getContextAttributes()?.antialias).toBe(false);
  expect(gl1.getContextAttributes()?.antialias).toBe(false);
  expect(gl1.getContextAttributes()?.depth).toBe(true);
  bridge.contextAttributes = { ...bridge.contextAttributes, antialias: true };
  expect(gl1.getContextAttributes()?.antialias).toBe(true);
});

it("reports RGB8 for an alpha:false drawing buffer and gates storage formats", () => {
  const glAlpha = makeWebGLContext({ _id: 21, width: 4, height: 4 }, "webgl2", { alpha: false });
  const gl2 = context();
  const gl1 = webgl1Context();
  if (!glAlpha) throw new Error("context creation failed");
  const invalidEnum = constant(gl2, "INVALID_ENUM");
  const invalidOperation = constant(gl2, "INVALID_OPERATION");
  const invalidValue = constant(gl2, "INVALID_VALUE");
  const noError = constant(gl2, "NO_ERROR");

  expect(glAlpha.drawingBufferFormat).toBe(constant(glAlpha, "RGB8"));
  expect(gl2.drawingBufferFormat).toBe(constant(gl2, "RGBA8"));
  expect(constant(gl1, "RGB8")).toBe(0x8051);

  gl2.drawingBufferStorage(constant(gl2, "RGBA16F"), 4, 4);
  expect(gl2.getError()).toBe(invalidEnum);
  gl2.getExtension("EXT_color_buffer_float");
  gl2.drawingBufferStorage(constant(gl2, "RGBA16F"), 4, 4);
  expect(gl2.getError()).toBe(noError);
  expect(gl2.drawingBufferFormat).toBe(constant(gl2, "RGBA16F"));

  gl1.drawingBufferStorage(0x8c43, 4, 4);
  expect(gl1.getError()).toBe(invalidEnum);
  const srgb = gl1.getExtension("EXT_sRGB") as Record<string, number> | null;
  if (!srgb) throw new Error("missing EXT_sRGB");
  gl1.drawingBufferStorage(srgb.SRGB8_ALPHA8_EXT, 4, 4);
  expect(gl1.getError()).toBe(noError);
  expect(gl1.drawingBufferFormat).toBe(0x8c43);

  glAlpha.drawingBufferStorage(constant(glAlpha, "RGBA8"), 4, 4);
  expect(glAlpha.getError()).toBe(invalidOperation);
  expect(glAlpha.drawingBufferFormat).toBe(constant(glAlpha, "RGB8"));

  gl2.drawingBufferStorage(constant(gl2, "RGBA8"), 4097, 4);
  expect(gl2.getError()).toBe(invalidValue);
  expect(gl2.drawingBufferFormat).toBe(constant(gl2, "RGBA16F"));
});

it("forwards drawingBufferStorage format and size to the bridge", () => {
  const gl = context();
  gl.getExtension("EXT_color_buffer_float");
  const format = constant(gl, "RGBA16F");
  bridge.storages.length = 0;
  bridge.resizes.length = 0;
  gl.drawingBufferStorage(format, 16, 32);
  expect(bridge.storages).toEqual([[1, format, 16, 32]]);
  expect(bridge.resizes).toEqual([]);
  expect(gl.drawingBufferWidth).toBe(16);
  expect(gl.drawingBufferHeight).toBe(32);
});

it("keeps the bindBuffer cache in step with indexed buffer bindings", () => {
  const gl = context();
  const tfBuffer = constant(gl, "TRANSFORM_FEEDBACK_BUFFER");
  const staticDraw = constant(gl, "STATIC_DRAW");
  const buffer = gl.createBuffer();
  if (!buffer) throw new Error("buffer creation failed");

  gl.bindBuffer(tfBuffer, buffer);
  gl.bufferData(tfBuffer, 48, staticDraw);
  gl.flush();

  gl.bindBufferBase(tfBuffer, 0, buffer);
  gl.flush();
  bridge.execs.length = 0;
  // The generic binding already names the buffer, so binding it again emits nothing.
  gl.bindBuffer(tfBuffer, buffer);
  gl.flush();
  expect(bridge.execs).toHaveLength(0);

  // Negative control: unbinding through bindBufferBase must let a later bindBuffer emit.
  gl.bindBufferBase(tfBuffer, 0, null);
  gl.flush();
  bridge.execs.length = 0;
  gl.bindBuffer(tfBuffer, buffer);
  gl.flush();
  expect(bridge.execs).toHaveLength(1);
  expect(bridge.execs[0][0]).toBe(WEBGL_CMD_OP.BIND_BUFFER);

  gl.bindBufferRange(tfBuffer, 0, buffer, 0, 16);
  gl.flush();
  bridge.execs.length = 0;
  gl.bindBuffer(tfBuffer, buffer);
  gl.flush();
  expect(bridge.execs).toHaveLength(0);
  gl.bindBufferRange(tfBuffer, 0, null, 0, 16);
  gl.flush();
  bridge.execs.length = 0;
  gl.bindBuffer(tfBuffer, buffer);
  gl.flush();
  expect(bridge.execs).toHaveLength(1);
});

it("detaches a deleted bound attachment while a non-bound framebuffer keeps it alive", () => {
  const gl = context();
  const framebufferTarget = constant(gl, "FRAMEBUFFER");
  const color0 = constant(gl, "COLOR_ATTACHMENT0");
  const texture2d = constant(gl, "TEXTURE_2D");
  const renderbufferTarget = constant(gl, "RENDERBUFFER");
  const framebufferA = gl.createFramebuffer();
  const framebufferB = gl.createFramebuffer();
  const texture = gl.createTexture();
  if (!framebufferA || !framebufferB || !texture) throw new Error("object creation failed");
  const textureName = WebGLObject.nameOf(texture);

  gl.bindFramebuffer(framebufferTarget, framebufferA);
  gl.framebufferTexture2D(framebufferTarget, color0, texture2d, texture, 0);
  gl.bindFramebuffer(framebufferTarget, framebufferB);
  gl.framebufferTexture2D(framebufferTarget, color0, texture2d, texture, 0);
  gl.bindFramebuffer(framebufferTarget, framebufferA);
  gl.flush();
  bridge.execs.length = 0;
  bridge.deleteCalls.length = 0;

  gl.deleteTexture(texture);
  expect(bridge.execs).toHaveLength(1);
  const command = bridge.execs[0];
  expect(command[0]).toBe(WEBGL_CMD_OP.FRAMEBUFFER_TEXTURE_2D);
  const view = new DataView(command.buffer, command.byteOffset, command.byteLength);
  expect(view.getUint32(1, true)).toBe(framebufferTarget);
  expect(view.getUint32(5, true)).toBe(color0);
  expect(view.getUint32(13, true)).toBe(0);
  expect(bridge.deleteCalls).toEqual([]);

  gl.bindFramebuffer(framebufferTarget, framebufferB);
  gl.framebufferTexture2D(framebufferTarget, color0, texture2d, null, 0);
  gl.flush();
  // Detaching from the last framebuffer releases the deferred backend delete.
  expect(bridge.deleteCalls).toEqual([[1, 4, textureName]]);

  const renderbuffer = gl.createRenderbuffer();
  const framebufferC = gl.createFramebuffer();
  if (!renderbuffer || !framebufferC) throw new Error("object creation failed");
  const renderbufferName = WebGLObject.nameOf(renderbuffer);
  gl.bindFramebuffer(framebufferTarget, framebufferC);
  gl.framebufferRenderbuffer(framebufferTarget, color0, renderbufferTarget, renderbuffer);
  gl.flush();
  bridge.execs.length = 0;
  bridge.deleteCalls.length = 0;
  gl.deleteRenderbuffer(renderbuffer);
  expect(bridge.execs).toHaveLength(1);
  expect(bridge.execs[0][0]).toBe(WEBGL_CMD_OP.FRAMEBUFFER_RENDERBUFFER);
  expect(bridge.deleteCalls).toEqual([[1, 6, renderbufferName]]);
});

it("reports WebGL 1 INVALID_ENUM for OBJECT_NAME of an unattached framebuffer point", () => {
  const gl1 = webgl1Context();
  const gl2 = context();
  const framebuffer = constant(gl1, "FRAMEBUFFER");
  const color0 = constant(gl1, "COLOR_ATTACHMENT0");
  const objectName = constant(gl1, "FRAMEBUFFER_ATTACHMENT_OBJECT_NAME");
  const invalidEnum = constant(gl1, "INVALID_ENUM");
  const noError = constant(gl1, "NO_ERROR");

  expect(gl1.getFramebufferAttachmentParameter(framebuffer, color0, objectName)).toBeNull();
  expect(gl1.getError()).toBe(invalidEnum);
  expect(gl2.getFramebufferAttachmentParameter(framebuffer, color0, objectName)).toBeNull();
  expect(gl2.getError()).toBe(noError);
});

it("accepts a null offset in WebGL 2 PBO compressed texture overloads", () => {
  const gl = context();
  const invalidEnum = constant(gl, "INVALID_ENUM");
  gl.compressedTexImage2D(0, 0, 0, 4, 4, 0, 0, null);
  expect(gl.getError()).toBe(invalidEnum);
  gl.compressedTexSubImage2D(0, 0, 0, 0, 4, 4, 0, 0, null);
  expect(gl.getError()).toBe(invalidEnum);
  expect(() => gl.compressedTexImage2D(0, 0, 0, 4, 4, 0, null, 0)).toThrow(TypeError);
});

it("rejects non-image elements as TexImageSource and too-few texture upload arguments", () => {
  const gl = context();
  const texture2d = constant(gl, "TEXTURE_2D");
  const rgba = constant(gl, "RGBA");
  const unsignedByte = constant(gl, "UNSIGNED_BYTE");
  const noError = constant(gl, "NO_ERROR");
  const bogus = { _id: 91, localName: "b", width: 1, height: 1 };
  const canvas = { _id: 92, localName: "canvas", width: 1, height: 1 };

  expect(() => gl.texImage2D(texture2d, 0, rgba, rgba, unsignedByte, bogus as never)).toThrow(
    TypeError,
  );
  expect(() =>
    gl.texSubImage2D(texture2d, 0, 0, 0, rgba, unsignedByte, bogus as never),
  ).toThrow(TypeError);
  expect(() =>
    gl.texImage2D(texture2d, 0, rgba, rgba, unsignedByte, canvas as never),
  ).not.toThrow();
  expect(gl.getError()).toBe(noError);

  expect(() => gl.texImage2D(texture2d, 0, rgba, 2, 2, 0, rgba, unsignedByte)).toThrow(TypeError);
  expect(() =>
    gl.texImage2D(texture2d, 0, rgba, 2, 2, 0, rgba, unsignedByte, null, null),
  ).not.toThrow();
  expect(() =>
    gl.texSubImage2D(texture2d, 0, 0, 0, 0, 0, rgba, unsignedByte),
  ).toThrow(TypeError);
  expect(() =>
    gl.texSubImage2D(
      texture2d,
      0,
      0,
      0,
      0,
      0,
      rgba,
      unsignedByte,
      new Uint8Array([0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]),
      null,
    ),
  ).not.toThrow();
  expect(gl.getError()).toBe(noError);
});

it("keeps the read hook publishing without ending the frame and skips end frames when detached", () => {
  vi.useFakeTimers();
  const pending = getInternalState().pendingCanvasPushes;
  try {
    pending.clear();
    const connected = { _id: 61, width: 4, height: 4, isConnected: true };
    const ctx = makeWebGLContext(connected, "webgl2", {});
    if (!ctx) throw new Error("context creation failed");
    ctx.clear(constant(ctx, "COLOR_BUFFER_BIT"));
    ctx.__ksFlushForRead();
    expect(bridge.presents).toBe(1);
    expect(bridge.endFrames).toBe(0);
    vi.advanceTimersByTime(0);
    expect(bridge.presents).toBe(2);
    expect(bridge.endFrames).toBe(1);

    bridge.presents = 0;
    bridge.endFrames = 0;
    pending.clear();
    const detached = { _id: 62, width: 4, height: 4, isConnected: false };
    const offscreen = makeWebGLContext(detached, "webgl2", {});
    if (!offscreen) throw new Error("context creation failed");
    offscreen.clear(constant(offscreen, "COLOR_BUFFER_BIT"));
    vi.advanceTimersByTime(0);
    expect(bridge.presents).toBe(1);
    expect(bridge.endFrames).toBe(0);
  } finally {
    vi.clearAllTimers();
    vi.useRealTimers();
    pending.clear();
  }
});

it("answers WebGL 1 depth-stencil queries from tracked points when depth and stencil conflict", () => {
  const gl = webgl1Context();
  const framebufferTarget = constant(gl, "FRAMEBUFFER");
  const depthAttachment = constant(gl, "DEPTH_ATTACHMENT");
  const stencilAttachment = constant(gl, "STENCIL_ATTACHMENT");
  const depthStencilAttachment = constant(gl, "DEPTH_STENCIL_ATTACHMENT");
  const renderbufferTarget = constant(gl, "RENDERBUFFER");
  const objectName = constant(gl, "FRAMEBUFFER_ATTACHMENT_OBJECT_NAME");
  const objectType = constant(gl, "FRAMEBUFFER_ATTACHMENT_OBJECT_TYPE");
  const invalidEnum = constant(gl, "INVALID_ENUM");
  const framebuffer = gl.createFramebuffer();
  const depth = gl.createRenderbuffer();
  const stencil = gl.createRenderbuffer();
  const combined = gl.createRenderbuffer();
  if (!framebuffer || !depth || !stencil || !combined) throw new Error("object creation failed");
  gl.bindFramebuffer(framebufferTarget, framebuffer);
  gl.framebufferRenderbuffer(framebufferTarget, depthAttachment, renderbufferTarget, depth);
  gl.framebufferRenderbuffer(framebufferTarget, stencilAttachment, renderbufferTarget, stencil);
  gl.framebufferRenderbuffer(
    framebufferTarget,
    depthStencilAttachment,
    renderbufferTarget,
    combined,
  );

  // WebGL 1 keeps DEPTH_STENCIL_ATTACHMENT separate; Rust errors when depth and stencil differ.
  bridge.getFramebufferAttachmentParameter = (_nodeId, _target, attachment, pname) => {
    if (attachment === depthStencilAttachment && pname !== objectName) return null;
    return 0;
  };
  expect(
    gl.getFramebufferAttachmentParameter(framebufferTarget, depthStencilAttachment, objectName),
  ).toBe(combined);
  expect(
    gl.getFramebufferAttachmentParameter(framebufferTarget, depthStencilAttachment, objectType),
  ).toBe(constant(gl, "RENDERBUFFER"));

  // Negative control: a point the backend reports as NONE stays null even with a tracked record.
  gl.getError();
  const emptyFramebuffer = gl.createFramebuffer();
  if (!emptyFramebuffer) throw new Error("object creation failed");
  gl.bindFramebuffer(framebufferTarget, emptyFramebuffer);
  bridge.getFramebufferAttachmentParameter = () => 0;
  expect(
    gl.getFramebufferAttachmentParameter(
      framebufferTarget,
      constant(gl, "COLOR_ATTACHMENT0"),
      objectName,
    ),
  ).toBeNull();
  expect(gl.getError()).toBe(invalidEnum);
});

it("evicts the oldest deferred delete once deaths exceed the deferred storage budget", () => {
  const gl = context();
  const makeAttachedTexture = () => {
    const texture = gl.createTexture();
    const framebuffer = gl.createFramebuffer();
    if (!texture || !framebuffer) throw new Error("object creation failed");
    gl.bindTexture(constant(gl, "TEXTURE_3D"), texture);
    gl.texImage3D(
      constant(gl, "TEXTURE_3D"),
      0,
      constant(gl, "RGBA8"),
      1024,
      1024,
      8,
      0,
      constant(gl, "RGBA"),
      constant(gl, "UNSIGNED_BYTE"),
      null,
    );
    gl.bindFramebuffer(constant(gl, "FRAMEBUFFER"), framebuffer);
    gl.framebufferTextureLayer(
      constant(gl, "FRAMEBUFFER"),
      constant(gl, "COLOR_ATTACHMENT0"),
      texture,
      0,
      0,
    );
    gl.bindFramebuffer(constant(gl, "FRAMEBUFFER"), null);
    return { texture, framebuffer };
  };
  bridge.deleteCalls.length = 0;
  const first = makeAttachedTexture();
  const second = makeAttachedTexture();
  const textureKind = 4;
  gl.deleteTexture(first.texture);
  expect(bridge.deleteCalls).toEqual([]);
  gl.deleteTexture(second.texture);
  expect(bridge.deleteCalls).toEqual([[1, textureKind, WebGLObject.nameOf(first.texture)]]);

  // Detaching the newest pending texture releases its deferred backend delete.
  gl.bindFramebuffer(constant(gl, "FRAMEBUFFER"), second.framebuffer);
  gl.framebufferTextureLayer(
    constant(gl, "FRAMEBUFFER"),
    constant(gl, "COLOR_ATTACHMENT0"),
    null,
    0,
    0,
  );
  expect(bridge.deleteCalls).toContainEqual([1, textureKind, WebGLObject.nameOf(second.texture)]);

  // Negative control: small pending textures stay attached while under the budget.
  const smallGl = context();
  bridge.deleteCalls.length = 0;
  for (let i = 0; i < 2; i++) {
    const texture = smallGl.createTexture();
    const framebuffer = smallGl.createFramebuffer();
    if (!texture || !framebuffer) throw new Error("object creation failed");
    smallGl.bindTexture(constant(smallGl, "TEXTURE_2D"), texture);
    smallGl.texImage2D(
      constant(smallGl, "TEXTURE_2D"),
      0,
      constant(smallGl, "RGBA8"),
      1,
      1,
      0,
      constant(smallGl, "RGBA"),
      constant(smallGl, "UNSIGNED_BYTE"),
      null,
    );
    smallGl.bindFramebuffer(constant(smallGl, "FRAMEBUFFER"), framebuffer);
    smallGl.framebufferTexture2D(
      constant(smallGl, "FRAMEBUFFER"),
      constant(smallGl, "COLOR_ATTACHMENT0"),
      constant(smallGl, "TEXTURE_2D"),
      texture,
      0,
    );
    smallGl.bindFramebuffer(constant(smallGl, "FRAMEBUFFER"), null);
    smallGl.deleteTexture(texture);
  }
  expect(bridge.deleteCalls).toEqual([]);
});

it("converts WebGL arguments before writing any command bytes", () => {
  // forceContextLoss and __ksRelease destroy the context for every later call.
  const destroyers = new Set(["forceContextLoss", "__ksRelease"]);
  const failures: string[] = [];
  for (const gl of [webgl1Context(), context()]) {
    const names = new Set<string>();
    for (
      let proto: object | null = Object.getPrototypeOf(gl);
      proto !== null;
      proto = Object.getPrototypeOf(proto)
    ) {
      for (const name of Object.getOwnPropertyNames(proto)) {
        const desc = Object.getOwnPropertyDescriptor(proto, name);
        if (desc && typeof desc.value === "function") names.add(name);
      }
    }
    let sentDuringValueOf = false;
    const hostile = (): object => ({
      valueOf(): number {
        const before = bridge.execs.length;
        gl.getError();
        if (bridge.execs.length > before) sentDuringValueOf = true;
        return 0;
      },
    });
    for (const name of names) {
      if (destroyers.has(name)) continue;
      const fn = Reflect.get(gl, name);
      if (typeof fn !== "function") continue;
      for (let hostileAt = -1; hostileAt < 10; hostileAt++) {
        gl.getError();
        bridge.execs.length = 0;
        sentDuringValueOf = false;
        const args: unknown[] = [];
        for (let i = 0; i < 10; i++) {
          args.push(hostileAt === -1 || hostileAt === i ? hostile() : 0);
        }
        try {
          Reflect.apply(fn, gl, args);
        } catch {}
        if (sentDuringValueOf && !failures.includes(name)) failures.push(name);
      }
    }
    gl.getError();
  }
  expect(failures).toEqual([]);
});

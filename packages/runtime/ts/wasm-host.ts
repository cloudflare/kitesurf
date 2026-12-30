// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Host-side WebAssembly bridge: workerd's native engine behind the runtime.

import wasmModule from "./runtime.wasm";
import { bytesToBase64 } from "./base64.ts";
import {
  STREAM_PARSE_CHUNK,
  STREAM_PARSE_THRESHOLD,
  textDecoder,
  textEncoder,
} from "./constants.ts";
import { errorMessage } from "./http.ts";
import { appendPolicy, decideDocumentGate, type DocumentGatePolicy } from "./script-gate.ts";
import { parseCspPolicies } from "../../script-gate/src/csp.ts";
import { matchBakedWasmByBytes } from "./wasm-registry.ts";
import type {
  AllocStats,
  CdpResponse,
  FinishRestoreResult,
  JsonRecord,
  LoadPageResult,
  MemoryChunkResult,
  SessionGateRequestFn,
  WasmExports,
  WasmRuntime,
} from "./types.ts";

interface HostMeta {
  length: number;
  name: string;
}

interface EncodedHostVal {
  t: string;
  v?: unknown;
  lo?: number;
  hi?: number;
  id?: number;
  kind?: string;
  meta?: HostMeta | null;
}

interface HostRequest {
  op?: string;
  id?: number;
  name?: string;
  modId?: number;
  imports?: Array<{ module: string; name: string; val: unknown }>;
  args?: unknown[];
  desc?: unknown;
  delta?: unknown;
  hasValue?: boolean;
  value?: unknown;
  index?: unknown;
  tagId?: number;
  payload?: unknown[];
  traceStack?: boolean;
  kind?: string;
  body?: string;
  nonce?: string | null;
  content?: string;
}

interface CbResult {
  ok?: boolean;
  errKind?: string;
  handleId?: number;
  refId?: number;
  message?: string;
  v?: unknown;
}

interface HostExportEntry {
  name: string;
  id: number;
  kind: string;
  meta: HostMeta | null;
}

interface WasmExceptionLike {
  stack?: string;
  is(tag: unknown): boolean;
  getArg(tag: unknown, index: unknown): unknown;
}

interface ExtensibleMemory extends WebAssembly.Memory {
  toFixedLengthBuffer?: () => void;
  toResizableBuffer?: () => void;
}

type ErrorCtor = new (message?: string) => Error;
type WasmModuleCtor = new (bytes: BufferSource) => WebAssembly.Module;
type WasmTagCtor = new (type: unknown) => object;
type WasmExceptionCtor = new (
  tag: unknown,
  payload: unknown[],
  options?: { traceStack?: boolean },
) => WasmExceptionLike;

const getWasmMember = (name: string): unknown => Reflect.get(WebAssembly, name);

const constructWasmModule = (bytes: Uint8Array): WebAssembly.Module => {
  const ctor = getWasmMember("Module") as WasmModuleCtor;
  return new ctor(bytes);
};
const wasmTagCtor = (): WasmTagCtor => getWasmMember("Tag") as WasmTagCtor;
const wasmLinkErrorCtor = (): ErrorCtor => getWasmMember("LinkError") as ErrorCtor;
const wasmExceptionCtor = (): WasmExceptionCtor => getWasmMember("Exception") as WasmExceptionCtor;

const readSymbolProp = (target: object, key: symbol): unknown => Reflect.get(target, key);

const isStringArray = (value: unknown): value is string[] =>
  Array.isArray(value) && value.every((item) => typeof item === "string");

function readDocumentGate(value: unknown): DocumentGatePolicy | null {
  if (!value || typeof value !== "object") return null;
  const gate = value as Record<string, unknown>;
  const policies = gate.policies;
  if (!policies || typeof policies !== "object") return null;
  const lists = policies as Record<string, unknown>;
  if (!isStringArray(lists.enforced) || !isStringArray(lists.reportOnly)) return null;
  if (typeof gate.documentUrl !== "string" || typeof gate.sandboxScripts !== "boolean") return null;
  if (typeof gate.scriptExecutionDisabled !== "boolean") return null;
  if (typeof gate.hideNonceAttribute !== "boolean") return null;
  return {
    documentUrl: gate.documentUrl,
    policies: { enforced: lists.enforced, reportOnly: lists.reportOnly },
    sandboxScripts: gate.sandboxScripts,
    scriptExecutionDisabled: gate.scriptExecutionDisabled,
    hideNonceAttribute: gate.hideNonceAttribute,
  };
}

const wasmEvalGateReply = (
  gate: DocumentGatePolicy | null,
): { allowed: boolean; message?: string } => {
  if (gate === null) {
    return {
      allowed: false,
      message: "Refused to execute script: the document gate is unavailable.",
    };
  }
  if (gate.scriptExecutionDisabled || !gate.sandboxScripts) {
    return {
      allowed: false,
      message: "Refused to execute script: disabled or sandboxed without allow-scripts.",
    };
  }
  const policies = parseCspPolicies(gate.policies.enforced, false);
  for (const policy of policies) {
    const sources = policy.directives.get("script-src") ?? policy.directives.get("default-src");
    if (!sources) continue;
    const lower = sources.map((source) => source.toLowerCase());
    if (!lower.includes("'wasm-unsafe-eval'") && !lower.includes("'unsafe-eval'")) {
      return {
        allowed: false,
        message:
          "Refused to compile WebAssembly module: neither 'wasm-unsafe-eval' nor " +
          "'unsafe-eval' is an allowed source of script.",
      };
    }
  }
  return { allowed: true };
};

const isAllZeroWords = (words: Uint32Array): boolean => {
  for (let i = 0; i < words.length; i++) {
    if (words[i] !== 0) return false;
  }
  return true;
};

export function createWasm(): WasmRuntime {
  // Host-side WebAssembly bridge backed by workerd's native WebAssembly engine.
  let ex!: WasmExports;
  let mem!: WebAssembly.Memory;
  const wasmHandles = new Map<number, unknown>();
  let wasmObjToId = new WeakMap<object, number>();
  let wasmNextId = 1;
  const WIND_REF_SYM = Symbol("ks_wind_ref");
  const WIND_CB_SYM = Symbol("ks_wind_cb");
  type WindRef = { [WIND_REF_SYM]: number };
  type WindCb = { [WIND_CB_SYM]?: number };
  type WindCallback = ((...args: unknown[]) => unknown) & WindCb;
  const wasmRefSentinels = new Map<number, WindRef>();
  const wasmCbWrappers = new Map<number, WindCallback>();
  const hostF64 = new Float64Array(1);
  const hostU32 = new Uint32Array(hostF64.buffer);

  let lastNumFallback: JsonRecord | null = null;
  let documentGate: DocumentGatePolicy | null = null;
  let sessionGate: SessionGateRequestFn | null = null;
  let gateFailed = false;
  let policySeq = 0;
  const sendPolicyToEngine = (content: string): void => {
    const gate = sessionGate;
    if (!gate) {
      gateFailed = true;
      return;
    }
    policySeq += 1;
    let pending: ReturnType<SessionGateRequestFn>;
    try {
      pending = gate({ requestId: `policy-${policySeq}`, kind: "policy", content });
    } catch {
      gateFailed = true;
      return;
    }
    Promise.resolve(pending).then(
      (reply) => {
        if (!reply || reply.allowed !== true) gateFailed = true;
      },
      () => {
        gateFailed = true;
      },
    );
  };

  const hostKindOf = (v: unknown): string => {
    if (typeof v === "function") return "function";
    if (v instanceof WebAssembly.Module) return "module";
    if (v instanceof WebAssembly.Instance) return "instance";
    if (v instanceof WebAssembly.Memory) return "memory";
    if (v instanceof WebAssembly.Table) return "table";
    if (v instanceof WebAssembly.Global) return "global";
    const tagCtor = getWasmMember("Tag");
    if (typeof tagCtor === "function" && v instanceof tagCtor) return "tag";
    const excCtor = getWasmMember("Exception");
    if (typeof excCtor === "function" && v instanceof excCtor) return "exception";
    return "object";
  };

  const registerHostObj = (v: object): number => {
    const existing = wasmObjToId.get(v);
    if (existing) return existing;
    const id = wasmNextId++;
    wasmHandles.set(id, v);
    wasmObjToId.set(v, id);
    return id;
  };

  const hostHandle = <T>(id: number | undefined): T => wasmHandles.get(id!) as T;

  const encodeHostVal = (v: unknown): EncodedHostVal => {
    if (v === undefined) return { t: "u" };
    if (v === null) return { t: "nl" };
    if (typeof v === "boolean") return { t: "b", v };
    if (typeof v === "bigint") return { t: "bi", v: v.toString() };
    if (typeof v === "string") return { t: "s", v };
    if (typeof v === "number") {
      if (Number.isNaN(v) || !Number.isFinite(v) || Object.is(v, -0)) {
        hostF64[0] = v;
        return { t: "nb", lo: hostU32[0], hi: hostU32[1] };
      }
      return { t: "n", v };
    }
    if (Array.isArray(v)) {
      return { t: "arr", v: (v as unknown[]).map(encodeHostVal) };
    }
    if (typeof v === "object") {
      const refId = readSymbolProp(v as object, WIND_REF_SYM);
      if (refId !== undefined) return { t: "ref", id: refId as number };
    }
    if (typeof v === "function") {
      const cbId = readSymbolProp(v, WIND_CB_SYM);
      if (cbId !== undefined) return { t: "cb", id: cbId as number };
    }
    const kind = hostKindOf(v);
    const id = registerHostObj(v as object);
    const meta = typeof v === "function" ? { length: v.length, name: v.name } : null;
    return { t: "h", id, kind, meta };
  };

  const pickErrorCtor = (kind: string | undefined): ErrorCtor => {
    if (kind === "CompileError") return WebAssembly.CompileError;
    if (kind === "LinkError") return wasmLinkErrorCtor();
    if (kind === "RuntimeError") return WebAssembly.RuntimeError;
    if (kind === "TypeError") return TypeError;
    if (kind === "RangeError") return RangeError;
    return Error;
  };

  const isLinkError = (err: unknown): boolean => {
    const ctor = wasmLinkErrorCtor();
    return err instanceof ctor;
  };

  const makeCbWrapper = (cbId: number): WindCallback => {
    let fn = wasmCbWrappers.get(cbId);
    if (fn) return fn;
    fn = function (...args: unknown[]): unknown {
      const argsBytes = textEncoder.encode(JSON.stringify(args.map(encodeHostVal)));
      const aPtr = ex.rt_alloc(argsBytes.length);
      if (argsBytes.length > 0 && aPtr === 0) {
        throw new Error("wasm bridge allocation failed");
      }
      if (argsBytes.length > 0) new Uint8Array(mem.buffer, aPtr, argsBytes.length).set(argsBytes);
      const outPtr = ex.rt_alloc(8);
      if (outPtr === 0) {
        ex.rt_dealloc(aPtr, argsBytes.length);
        throw new Error("wasm bridge allocation failed");
      }
      const ok = ex.rt_wasm_invoke_cb!(cbId, aPtr, argsBytes.length, outPtr);
      ex.rt_dealloc(aPtr, argsBytes.length);
      const view = new Uint32Array(mem.buffer, outPtr, 2);
      const rPtr = view[0];
      const rLen = view[1];
      ex.rt_dealloc(outPtr, 8);
      if (!ok || !rLen) return undefined;
      const text = textDecoder.decode(new Uint8Array(mem.buffer, rPtr, rLen));
      ex.rt_dealloc(rPtr, rLen);
      const res = JSON.parse(text) as CbResult;
      if (!res.ok) {
        if (res.errKind === "Exception" && res.handleId) {
          throw hostHandle(res.handleId);
        }
        if (res.errKind === "cb_ref" && res.refId) {
          throw decodeHostVal({ t: "ref", id: res.refId });
        }
        const Ctor = pickErrorCtor(res.errKind);
        throw new Ctor(res.message || "callback error");
      }
      return decodeHostVal(res.v);
    };
    fn[WIND_CB_SYM] = cbId;
    wasmCbWrappers.set(cbId, fn);
    return fn;
  };

  const decodeHostVal = (d: unknown): unknown => {
    if (!d || typeof d !== "object") return undefined;
    const rec = d as EncodedHostVal;
    switch (rec.t) {
      case "u":
        return undefined;
      case "nl":
        return null;
      case "b":
        return !!rec.v;
      case "n":
        return rec.v;
      case "nb":
        hostU32[0] = rec.lo! >>> 0;
        hostU32[1] = rec.hi! >>> 0;
        return hostF64[0];
      case "bi":
        return BigInt(rec.v as string);
      case "s":
        return rec.v;
      case "h":
        return hostHandle(rec.id);
      case "cb":
        return makeCbWrapper(rec.id!);
      case "ref": {
        let s = wasmRefSentinels.get(rec.id!);
        if (!s) {
          s = { [WIND_REF_SYM]: rec.id! };
          wasmRefSentinels.set(rec.id!, s);
        }
        return s;
      }
      case "arr":
        return (rec.v as unknown[]).map(decodeHostVal);
      default:
        return undefined;
    }
  };

  const decodeDescriptor = (desc: unknown): unknown => {
    const out: Record<string, unknown> = {};
    for (const [k, v] of Object.entries((desc || {}) as Record<string, unknown>)) {
      out[k] = decodeHostVal(v);
    }
    return out;
  };

  const encodeHostError = (err: unknown): JsonRecord => {
    const excCtor = getWasmMember("Exception");
    if (typeof excCtor === "function" && err instanceof excCtor) {
      return { ok: false, errKind: "Exception", handleId: registerHostObj(err as object) };
    }
    if (err && typeof err === "object") {
      const refId = readSymbolProp(err as object, WIND_REF_SYM);
      if (refId !== undefined) {
        return { ok: false, errKind: "cb_ref", refId, message: "" };
      }
    }
    const errKind =
      err instanceof WebAssembly.CompileError
        ? "CompileError"
        : isLinkError(err)
          ? "LinkError"
          : err instanceof WebAssembly.RuntimeError
            ? "RuntimeError"
            : err instanceof TypeError
              ? "TypeError"
              : err instanceof RangeError
                ? "RangeError"
                : "Error";
    return { ok: false, errKind, message: errorMessage(err) };
  };

  const runModuleOp = (
    req: HostRequest,
    binPtr: number,
    binLen: number,
  ): JsonRecord | undefined => {
    switch (req.op) {
      case "validate": {
        const bytes = new Uint8Array(mem.buffer, binPtr, binLen).slice();
        return { ok: true, v: WebAssembly.validate(bytes) };
      }
      case "new_module": {
        // The page can rewrite its own gate request, so the host decides here as well.
        const gate = wasmEvalGateReply(documentGate);
        if (!gate.allowed) throw new WebAssembly.CompileError(gate.message);
        const bytes = new Uint8Array(mem.buffer, binPtr, binLen).slice();
        const mod = matchBakedWasmByBytes(bytes) ?? constructWasmModule(bytes);
        return { ok: true, id: registerHostObj(mod), imports: WebAssembly.Module.imports(mod) };
      }
      case "mod_exports": {
        const mod = hostHandle<WebAssembly.Module>(req.id);
        return { ok: true, exports: WebAssembly.Module.exports(mod) };
      }
      case "mod_imports": {
        const mod = hostHandle<WebAssembly.Module>(req.id);
        return { ok: true, imports: WebAssembly.Module.imports(mod) };
      }
      case "mod_custom_sections": {
        const mod = hostHandle<WebAssembly.Module>(req.id);
        const secs = WebAssembly.Module.customSections(mod, req.name as string);
        return { ok: true, sections: secs.map((ab) => bytesToBase64(new Uint8Array(ab))) };
      }
      default:
        return undefined;
    }
  };

  const runInstanceOp = (req: HostRequest): JsonRecord | undefined => {
    if (req.op !== "new_instance") return undefined;
    const mod = hostHandle<WebAssembly.Module>(req.modId);
    const importObj: WebAssembly.Imports = Object.create(null);
    for (const imp of req.imports || []) {
      if (!importObj[imp.module]) importObj[imp.module] = Object.create(null);
      importObj[imp.module][imp.name] = decodeHostVal(imp.val) as WebAssembly.ImportValue;
    }
    const inst = new WebAssembly.Instance(mod, importObj);
    const id = registerHostObj(inst);
    const exportsList: HostExportEntry[] = [];
    for (const [name, val] of Object.entries(inst.exports)) {
      const kind = hostKindOf(val);
      const eid = registerHostObj(val);
      const meta = typeof val === "function" ? { length: val.length, name: val.name } : null;
      exportsList.push({ name, id: eid, kind, meta });
    }
    return { ok: true, id, exports: exportsList };
  };

  const runCallOp = (req: HostRequest): JsonRecord | undefined => {
    switch (req.op) {
      case "take_last_call": {
        const reply = lastNumFallback ?? { ok: true, v: { t: "u" } };
        lastNumFallback = null;
        return reply;
      }
      case "call_fn": {
        const fn = hostHandle<(...args: unknown[]) => unknown>(req.id);
        const args = (req.args || []).map(decodeHostVal);
        const ret = fn.apply(undefined, args);
        return { ok: true, v: encodeHostVal(ret) };
      }
      default:
        return undefined;
    }
  };

  const runMemoryOp = (
    req: HostRequest,
    binPtr: number,
    binLen: number,
  ): JsonRecord | undefined => {
    switch (req.op) {
      case "new_memory": {
        const desc = decodeDescriptor(req.desc) as WebAssembly.MemoryDescriptor;
        const m = new WebAssembly.Memory(desc);
        return { ok: true, id: registerHostObj(m) };
      }
      case "mem_len": {
        const m = hostHandle<WebAssembly.Memory>(req.id);
        return { ok: true, len: m.buffer.byteLength };
      }
      case "mem_read": {
        const m = hostHandle<WebAssembly.Memory>(req.id);
        const src = new Uint8Array(m.buffer);
        const n = Math.min(binLen, src.byteLength);
        if (n > 0) new Uint8Array(mem.buffer, binPtr, n).set(src.subarray(0, n));
        return { ok: true, len: n };
      }
      case "mem_write": {
        const m = hostHandle<WebAssembly.Memory>(req.id);
        const dst = new Uint8Array(m.buffer);
        const n = Math.min(binLen, dst.byteLength);
        if (n > 0) dst.set(new Uint8Array(mem.buffer, binPtr, n));
        return { ok: true, len: n };
      }
      case "mem_grow": {
        const m = hostHandle<WebAssembly.Memory>(req.id);
        return { ok: true, v: encodeHostVal(m.grow(decodeHostVal(req.delta) as number)) };
      }
      case "mem_to_fixed": {
        const m = hostHandle<ExtensibleMemory>(req.id);
        if (typeof m.toFixedLengthBuffer === "function") m.toFixedLengthBuffer!();
        return { ok: true };
      }
      case "mem_to_resizable": {
        const m = hostHandle<ExtensibleMemory>(req.id);
        if (typeof m.toResizableBuffer === "function") m.toResizableBuffer!();
        return { ok: true };
      }
      case "random_bytes": {
        if (typeof crypto === "undefined" || typeof crypto.getRandomValues !== "function") {
          throw new Error("cryptographic random source unavailable");
        }
        const bytes = new Uint8Array(mem.buffer, binPtr, binLen);
        for (let at = 0; at < bytes.length; at += 65536) {
          crypto.getRandomValues(bytes.subarray(at, Math.min(at + 65536, bytes.length)));
        }
        return { ok: true, len: binLen };
      }
      default:
        return undefined;
    }
  };

  const runTableOp = (req: HostRequest): JsonRecord | undefined => {
    switch (req.op) {
      case "new_table": {
        const desc = decodeDescriptor(req.desc) as WebAssembly.TableDescriptor;
        const t = req.hasValue
          ? new WebAssembly.Table(desc, decodeHostVal(req.value))
          : new WebAssembly.Table(desc);
        return { ok: true, id: registerHostObj(t) };
      }
      case "table_len": {
        const t = hostHandle<WebAssembly.Table>(req.id);
        return { ok: true, v: encodeHostVal(t.length) };
      }
      case "table_get": {
        const t = hostHandle<WebAssembly.Table>(req.id);
        return { ok: true, v: encodeHostVal(t.get(decodeHostVal(req.index) as number)) };
      }
      case "table_set": {
        const t = hostHandle<WebAssembly.Table>(req.id);
        const idx = decodeHostVal(req.index) as number;
        if (req.hasValue) t.set(idx, decodeHostVal(req.value));
        else t.set(idx);
        return { ok: true };
      }
      case "table_grow": {
        const t = hostHandle<WebAssembly.Table>(req.id);
        const delta = decodeHostVal(req.delta) as number;
        const prev = req.hasValue ? t.grow(delta, decodeHostVal(req.value)) : t.grow(delta);
        return { ok: true, v: encodeHostVal(prev) };
      }
      default:
        return undefined;
    }
  };

  const runGlobalOp = (req: HostRequest): JsonRecord | undefined => {
    switch (req.op) {
      case "new_global": {
        const desc = decodeDescriptor(req.desc) as WebAssembly.GlobalDescriptor;
        const g = req.hasValue
          ? new WebAssembly.Global(desc, decodeHostVal(req.value))
          : new WebAssembly.Global(desc);
        return { ok: true, id: registerHostObj(g) };
      }
      case "global_get": {
        const g = hostHandle<WebAssembly.Global>(req.id);
        return { ok: true, v: encodeHostVal(g.value) };
      }
      case "global_set": {
        const g = hostHandle<WebAssembly.Global>(req.id);
        g.value = decodeHostVal(req.value);
        return { ok: true };
      }
      default:
        return undefined;
    }
  };

  const runExceptionOp = (req: HostRequest): JsonRecord | undefined => {
    switch (req.op) {
      case "new_tag": {
        const tag = new (wasmTagCtor())(decodeDescriptor(req.desc));
        return { ok: true, id: registerHostObj(tag) };
      }
      case "new_exception": {
        const tag = hostHandle(req.tagId);
        const payload = (req.payload || []).map(decodeHostVal);
        const exc = req.traceStack
          ? new (wasmExceptionCtor())(tag, payload, { traceStack: true })
          : new (wasmExceptionCtor())(tag, payload);
        return { ok: true, id: registerHostObj(exc) };
      }
      case "exc_is": {
        const exc = hostHandle<WasmExceptionLike>(req.id);
        const tag = hostHandle(req.tagId);
        return { ok: true, v: exc.is(tag) };
      }
      case "exc_get_arg": {
        const exc = hostHandle<WasmExceptionLike>(req.id);
        const tag = hostHandle(req.tagId);
        return { ok: true, v: encodeHostVal(exc.getArg(tag, req.index)) };
      }
      case "exc_stack": {
        const exc = hostHandle<WasmExceptionLike>(req.id);
        return { ok: true, v: typeof exc.stack === "string" ? exc.stack : null };
      }
      default:
        return undefined;
    }
  };

  const runScriptGateOp = (req: HostRequest): JsonRecord | undefined => {
    if (req.op === "nonce_hidden") {
      return { ok: true, hidden: documentGate?.hideNonceAttribute === true };
    }
    if (req.op === "policy") {
      const content = typeof req.content === "string" ? req.content : "";
      sendPolicyToEngine(content);
      appendPolicy(documentGate, content);
      return { ok: true, allowed: true };
    }
    if (req.op !== "script_gate") return undefined;
    if (gateFailed) {
      return {
        ok: true,
        allowed: false,
        message: "Refused to execute script: the document gate is unavailable.",
      };
    }
    const kind = typeof req.kind === "string" ? req.kind : "";
    if (kind === "wasm-unsafe-eval") {
      const reply = wasmEvalGateReply(documentGate);
      if (reply.allowed) return { ok: true, allowed: true };
      return { ok: true, allowed: false, message: reply.message ?? "Refused to execute script." };
    }
    const reply = decideDocumentGate(
      documentGate,
      kind,
      typeof req.body === "string" ? req.body : "",
      typeof req.nonce === "string" ? req.nonce : null,
    );
    if (reply.allowed) return { ok: true, allowed: true };
    return { ok: true, allowed: false, message: reply.message ?? "Refused to execute script." };
  };

  const dispatchHostOp = (req: HostRequest, binPtr: number, binLen: number): JsonRecord => {
    const reply =
      runModuleOp(req, binPtr, binLen) ??
      runInstanceOp(req) ??
      runCallOp(req) ??
      runMemoryOp(req, binPtr, binLen) ??
      runTableOp(req) ??
      runGlobalOp(req) ??
      runExceptionOp(req) ??
      runScriptGateOp(req);
    if (reply !== undefined) return reply;
    return { ok: false, errKind: "TypeError", message: "unknown wasm op: " + String(req.op) };
  };

  const rt_wasm_host_call = (
    reqPtr: number,
    reqLen: number,
    binPtr: number,
    binLen: number,
    outPairPtr: number,
  ): number => {
    let reply: JsonRecord;
    try {
      const reqText = textDecoder.decode(new Uint8Array(mem.buffer, reqPtr, reqLen));
      const req = JSON.parse(reqText) as HostRequest;
      reply = dispatchHostOp(req, binPtr, binLen);
    } catch (err) {
      reply = encodeHostError(err);
    }
    const outBytes = textEncoder.encode(JSON.stringify(reply));
    const resPtr = ex.rt_alloc(outBytes.length);
    if (outBytes.length > 0 && resPtr === 0) return 0;
    if (outBytes.length > 0) new Uint8Array(mem.buffer, resPtr, outBytes.length).set(outBytes);
    const pair = new Uint32Array(mem.buffer, outPairPtr, 2);
    pair[0] = resPtr;
    pair[1] = outBytes.length;
    return 1;
  };

  const rt_wasm_call_num = (
    fnId: number,
    argc: number,
    a0: number,
    a1: number,
    a2: number,
    a3: number,
    outF64Ptr: number,
  ): number => {
    const fn = hostHandle<(...args: number[]) => unknown>(fnId);
    try {
      const ret =
        argc === 0
          ? fn()
          : argc === 1
            ? fn(a0)
            : argc === 2
              ? fn(a0, a1)
              : argc === 3
                ? fn(a0, a1, a2)
                : fn(a0, a1, a2, a3);
      if (typeof ret === "number") {
        new Float64Array(mem.buffer, outF64Ptr, 1)[0] = ret;
        return 1;
      }
      if (ret === undefined) return 2;
      lastNumFallback = { ok: true, v: encodeHostVal(ret) };
      return 0;
    } catch (err) {
      lastNumFallback = encodeHostError(err);
      return 0;
    }
  };

  const instance = new WebAssembly.Instance(wasmModule, {
    env: { rt_wasm_host_call, rt_wasm_call_num },
  });
  const wasmExports: unknown = instance.exports;
  ex = wasmExports as WasmExports;
  mem = ex.memory;
  const writeBytes = (bytes: Uint8Array): number => {
    const ptr = ex.rt_alloc(bytes.length);
    if (bytes.length > 0 && ptr === 0) throw new Error("wasm bridge allocation failed");
    if (bytes.length > 0) new Uint8Array(mem.buffer, ptr, bytes.length).set(bytes);
    return ptr;
  };
  const readResult = (len: number): Uint8Array => {
    if (!len) return new Uint8Array(0);
    return new Uint8Array(mem.buffer, ex.rt_result_ptr(), len).slice();
  };
  const readJsonResult = (len: number, fallback: unknown): unknown => {
    if (!len) return fallback;
    try {
      return JSON.parse(textDecoder.decode(readResult(len)));
    } catch {
      return fallback;
    }
  };
  const cdp = (method: string, params: JsonRecord = {}): CdpResponse => {
    const m = textEncoder.encode(method);
    const p = textEncoder.encode(JSON.stringify(params ?? {}));
    const mp = writeBytes(m);
    const pp = writeBytes(p);
    const len = ex.rt_cdp(mp, m.length, pp, p.length);
    ex.rt_dealloc(mp, m.length);
    ex.rt_dealloc(pp, p.length);
    const text = textDecoder.decode(readResult(len));
    try {
      return JSON.parse(text) as CdpResponse;
    } catch {
      return { error: { code: -32000, message: "drop-v8: bad CDP JSON: " + text.slice(0, 200) } };
    }
  };
  const decodeLoadResult = (len: number): LoadPageResult => {
    const text = textDecoder.decode(readResult(len));
    if (!text) {
      return {
        title: "",
        domNodes: 0,
        scripts: 0,
        errors: 1,
        errorList: ["rt_load_page failed"],
      };
    }
    return JSON.parse(text) as LoadPageResult;
  };
  const findChunkEnd = (html: string, start: number, total: number): number => {
    let end = Math.min(start + STREAM_PARSE_CHUNK, total);
    if (end < total && end - start > 1) {
      const code = html.charCodeAt(end - 1);
      if (code >= 0xd800 && code <= 0xdbff) end -= 1;
    }
    return end;
  };
  const encodeChunkSlice = (scratchPtr: number, piece: string, offset: number): number | null => {
    const slice = offset === 0 ? piece : piece.slice(offset);
    const view = new Uint8Array(mem.buffer, scratchPtr, STREAM_PARSE_CHUNK);
    const encoded = textEncoder.encodeInto(slice, view);
    if (encoded.written > 0 && ex.rt_parse_chunk!(scratchPtr, encoded.written) !== 0) {
      return null;
    }
    return encoded.read;
  };
  const encodePiece = (scratchPtr: number, piece: string): boolean => {
    let offset = 0;
    while (offset < piece.length) {
      const read = encodeChunkSlice(scratchPtr, piece, offset);
      if (read === null) return false;
      if (read <= 0) break;
      offset += read;
    }
    return true;
  };
  const streamChunks = (html: string, scratchPtr: number): boolean => {
    const total = html.length;
    let start = 0;
    while (start < total) {
      const end = findChunkEnd(html, start, total);
      if (!encodePiece(scratchPtr, html.slice(start, end))) return false;
      start = end;
    }
    return true;
  };
  const streamLoadPage = (
    urlPtr: number,
    urlLen: number,
    html: string,
    runFlag: number,
    paintFlag: number,
  ): number => {
    if (ex.rt_parse_begin!(urlPtr, urlLen) !== 0) return 0;
    const scratchLen = STREAM_PARSE_CHUNK;
    const scratchPtr = ex.rt_alloc(scratchLen);
    if (scratchPtr === 0) return 0;
    try {
      if (!streamChunks(html, scratchPtr)) return 0;
      return ex.rt_parse_finish!(runFlag, paintFlag);
    } finally {
      ex.rt_dealloc(scratchPtr, scratchLen);
    }
  };
  return {
    setDocumentGate(gate: unknown): void {
      documentGate = readDocumentGate(gate);
    },
    setSessionGate(gate: SessionGateRequestFn | null): void {
      sessionGate = gate;
      gateFailed = false;
    },
    init(width: number, height: number): boolean {
      return ex.rt_init(width, height) === 0;
    },
    preload(url: string, status: number, contentType: string, body: Uint8Array | string): void {
      const u = textEncoder.encode(url);
      const c = textEncoder.encode(contentType || "text/plain");
      const b = body instanceof Uint8Array ? body : textEncoder.encode(String(body ?? ""));
      const up = writeBytes(u);
      const cp = writeBytes(c);
      const bp = writeBytes(b);
      ex.rt_preload(up, u.length, cp, c.length, bp, b.length, status);
      ex.rt_dealloc(up, u.length);
      ex.rt_dealloc(cp, c.length);
      ex.rt_dealloc(bp, b.length);
    },
    loadPage(url: string, html: string, runScripts: boolean, paint: boolean): LoadPageResult {
      const u = textEncoder.encode(url);
      const up = writeBytes(u);
      const runFlag = runScripts ? 1 : 0;
      const paintFlag = paint ? 1 : 0;
      let len = 0;
      if (
        typeof html === "string" &&
        html.length > STREAM_PARSE_THRESHOLD &&
        typeof ex.rt_parse_begin === "function"
      ) {
        len = streamLoadPage(up, u.length, html, runFlag, paintFlag);
      }
      if (!len) {
        const h = textEncoder.encode(html);
        const hp = writeBytes(h);
        len = ex.rt_load_page(up, u.length, hp, h.length, runFlag, paintFlag);
        ex.rt_dealloc(hp, h.length);
      }
      ex.rt_dealloc(up, u.length);
      return decodeLoadResult(len);
    },
    renderKsc0(): Uint8Array {
      return readResult(ex.rt_render_ksc0());
    },
    takeLastScene(): Uint8Array {
      return readResult(ex.rt_take_last_scene());
    },
    cdp,
    memoryBytes(): number {
      return mem.buffer.byteLength;
    },
    allocStats(): AllocStats {
      const liveBytes =
        typeof ex.rt_alloc_live_bytes === "function" ? ex.rt_alloc_live_bytes!() : 0;
      const peakBytes =
        typeof ex.rt_alloc_peak_bytes === "function" ? ex.rt_alloc_peak_bytes!() : 0;
      return { liveBytes, peakBytes };
    },
    growMemoryTo(bytes: number): number {
      const targetBytes = Math.max(0, Math.floor(Number(bytes) || 0));
      const currentBytes = ex.memory.buffer.byteLength;
      if (targetBytes > currentBytes) {
        ex.memory.grow(Math.ceil((targetBytes - currentBytes) / 65536));
      }
      return ex.memory.buffer.byteLength;
    },
    readMemoryChunk(offset: number, length: number): MemoryChunkResult {
      const buffer = ex.memory.buffer;
      const start = Math.max(0, Math.floor(Number(offset) || 0));
      if (start >= buffer.byteLength) return { zero: true, length: 0 };
      const size = Math.max(
        0,
        Math.min(Math.floor(Number(length) || 0), buffer.byteLength - start),
      );
      if (size === 0) return { zero: true, length: 0 };
      if ((start & 3) === 0 && (size & 3) === 0) {
        const words = new Uint32Array(buffer, start, size >>> 2);
        if (isAllZeroWords(words)) return { zero: true, length: size };
      }
      return { bytes: new Uint8Array(buffer, start, size).slice(), length: size };
    },
    writeMemoryChunk(
      offset: number,
      bytes: Uint8Array | ArrayBufferView | ArrayBuffer | number[],
    ): boolean {
      const data =
        bytes instanceof Uint8Array
          ? bytes
          : ArrayBuffer.isView(bytes)
            ? new Uint8Array(bytes.buffer, bytes.byteOffset, bytes.byteLength)
            : bytes instanceof ArrayBuffer
              ? new Uint8Array(bytes)
              : Array.isArray(bytes)
                ? Uint8Array.from(bytes)
                : new Uint8Array(0);
      const start = Math.floor(Number(offset) || 0);
      const buffer = ex.memory.buffer;
      if (!Number.isFinite(start) || start < 0 || start + data.byteLength > buffer.byteLength) {
        return false;
      }
      new Uint8Array(buffer, start, data.byteLength).set(data);
      return true;
    },
    finishMemoryRestore(): FinishRestoreResult {
      return { ok: true, reattached: 0 };
    },
    wasmHandleCount(): number {
      return wasmHandles.size;
    },
  };
}

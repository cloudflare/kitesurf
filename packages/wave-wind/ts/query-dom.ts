// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// DOM, runtime and input helpers shared by the wave-wind loaded-worker session.

import { base64ToBytes, bytesToBase64 } from "./base64.ts";
import {
  CONTEXT_DESTROYED_MESSAGE,
  NAVIGATION_DESTROYED_MESSAGE,
  textEncoder,
} from "./constants.ts";
import { emptyKeyReply, errorMessage } from "./http.ts";
import { buttonName, modifiersFromInit } from "./crypto-codec.ts";
import type { CdpResponse, JsonRecord, KeyReply, SessionHost } from "./types.ts";

const NOT_HANDLED: unique symbol = Symbol("queryDom.notHandled");

const MOUSE_EVENT_TYPES: Record<string, string> = {
  mousedown: "mousePressed",
  mouseup: "mouseReleased",
  mousemove: "mouseMoved",
  click: "click",
  dblclick: "dblclick",
  auxclick: "auxclick",
  contextmenu: "contextmenu",
  wheel: "mouseWheel",
  mouseWheel: "mouseWheel",
};

const KEY_EVENT_TYPES: Record<string, string> = {
  keydown: "keyDown",
  keyup: "keyUp",
  keypress: "char",
};

interface SettleReplyResult {
  gone: JsonRecord | null;
}

interface SettleAttachResult {
  gone: JsonRecord | null;
  resp?: CdpResponse;
}

interface SettleTickResult {
  gone: JsonRecord | null;
  state?: unknown;
}

interface SettleDrainResult {
  gone: JsonRecord | null;
  nextTimerMs: number | null;
}

interface SettlePollResult {
  reply: JsonRecord | null;
  state: unknown;
}

interface SettleStepResult {
  reply: JsonRecord | null;
  done: boolean;
}

function asRecord(value: unknown): JsonRecord {
  if (value === null || typeof value !== "object") return {};
  return value as JsonRecord;
}

function toU8(value: unknown): Uint8Array {
  if (value instanceof Uint8Array) return value;
  if (Array.isArray(value)) return new Uint8Array(value as number[]);
  return new Uint8Array(0);
}

interface ScriptStore {
  get(key: string): unknown;
  set(key: string, value: unknown): unknown;
}

function scriptStore(session: SessionHost): ScriptStore {
  return session.scripts;
}

export function adaptEval(session: SessionHost, response: CdpResponse): JsonRecord {
  if (!response || response.error) {
    const message = response?.error?.message || "drop-v8: CDP call failed";
    return {
      ...session.drainReply(),
      ok: false,
      exception: { text: "Uncaught", message, stack: null, className: "Error" },
    };
  }
  const payload = asRecord(response.result);
  if (payload.exceptionDetails) {
    const details = asRecord(payload.exceptionDetails);
    const ex = asRecord(details.exception);
    const description = ex.description;
    const text = details.text;
    return {
      ...session.drainReply(),
      ok: false,
      exception: {
        text: "Uncaught",
        message: description || text || "Uncaught",
        stack: description || null,
        className: ex.className || "Error",
      },
    };
  }
  const remote = asRecord(payload.result || { type: "undefined" });
  return {
    ...session.drainReply(),
    ...remoteToPacked(session, remote),
  };
}

export function remoteToPacked(
  session: SessionHost,
  remote: JsonRecord | null | undefined,
): JsonRecord {
  const source = asRecord(remote || {});
  const type = source.type || "undefined";
  const out: JsonRecord = { ok: true, type, serializationError: null };
  if (source.subtype) out.subtype = source.subtype;
  if (source.className) out.className = source.className;
  if (typeof source.description === "string") out.description = source.description;
  if (Object.prototype.hasOwnProperty.call(source, "value")) {
    try {
      const json = JSON.stringify(source.value);
      if (json !== undefined) out.valueJson = json;
    } catch {}
  }
  if (source.objectId) out.objectId = session.toWireObjectId(source.objectId as string);
  if (typeof source.unserializableValue === "string") {
    out.unserializableValue = source.unserializableValue;
  }
  if (source.unserializableValue && !out.description) {
    out.description = source.unserializableValue;
  }
  return out;
}

export async function evaluate(
  session: SessionHost,
  expression: string,
  opts?: JsonRecord,
): Promise<JsonRecord> {
  const o = opts || {};
  const params: JsonRecord = { expression: String(expression ?? "") };
  if (typeof o.frameId === "string" && o.frameId) params.frameId = o.frameId;
  return runRuntimeCall(session, "Runtime.evaluate", params, opts);
}

export async function callFunctionOn(
  session: SessionHost,
  functionDeclaration: string,
  argSpecs?: JsonRecord[],
  opts?: JsonRecord,
): Promise<JsonRecord> {
  const o = opts || {};
  const specs = Array.isArray(argSpecs) ? argSpecs : [];
  const args: JsonRecord[] = specs.map((spec): JsonRecord => {
    if (spec && typeof spec.objectId === "string") {
      return { objectId: session.fromWireObjectId(spec.objectId) };
    }
    if (spec && typeof spec.json === "string") {
      try {
        return { value: JSON.parse(spec.json) as unknown };
      } catch {
        return { value: null };
      }
    }
    return {};
  });
  const params: JsonRecord = {
    functionDeclaration: String(functionDeclaration ?? ""),
    arguments: args,
  };
  if (o.thisObjectId) params.objectId = session.fromWireObjectId(o.thisObjectId as string);
  if (typeof o.frameId === "string" && o.frameId) params.frameId = o.frameId;
  return runRuntimeCall(session, "Runtime.callFunctionOn", params, o);
}

export async function runRuntimeCall(
  session: SessionHost,
  method: string,
  baseParams: JsonRecord,
  opts?: JsonRecord,
): Promise<JsonRecord> {
  const o = opts || {};
  const wantValue = o.returnByValue === true;
  const reloadMark = session.reloadSerial;
  const frameId = typeof o.frameId === "string" && o.frameId ? o.frameId : "";
  if (o.awaitPromise !== true) {
    const response = session.wasm.cdp(method, {
      ...baseParams,
      returnByValue: wantValue,
      awaitPromise: false,
    });
    await session.flushHostEvents({ pumpAsync: false });
    return adaptEval(session, response);
  }
  const response = session.wasm.cdp(method, {
    ...baseParams,
    returnByValue: false,
    awaitPromise: false,
  });
  await session.flushHostEvents({ pumpAsync: false });
  if (!response || response.error || asRecord(response.result).exceptionDetails) {
    return adaptEval(session, response);
  }
  const remote = asRecord(asRecord(response.result).result);
  if (remote.subtype === "promise" && typeof remote.objectId === "string") {
    const objectId = remote.objectId as string;
    return {
      __ksDeferred: () => settlePromise(session, objectId, wantValue, reloadMark, frameId),
    };
  }
  if (!wantValue || !remote.objectId) return adaptEval(session, response);
  const converted = session.wasm.cdp("Runtime.callFunctionOn", {
    functionDeclaration: "function () { return this; }",
    objectId: remote.objectId as string,
    returnByValue: true,
    awaitPromise: false,
  });
  await session.flushHostEvents({ pumpAsync: false });
  return adaptEval(session, converted);
}

function settleGone(
  session: SessionHost,
  reloadMark: number,
  frameId?: string,
): JsonRecord | null {
  if (session.closed) return session.destroyedReply(CONTEXT_DESTROYED_MESSAGE);
  if (session.reloadSerial !== reloadMark) {
    return session.destroyedReply(NAVIGATION_DESTROYED_MESSAGE);
  }
  if (frameId && session.detachedFrames.has(frameId)) {
    return session.destroyedReply(CONTEXT_DESTROYED_MESSAGE);
  }
  return null;
}

function settleAttachScript(tokenJson: string): string {
  return `function () {
      var state = { state: "pending" };
      globalThis[${tokenJson}] = state;
      this.then(
        function (value) { state.state = "fulfilled"; state.value = value; },
        function (reason) { state.state = "rejected"; state.reason = reason; }
      );
    }`;
}

function settleCleanup(tokenJson: string): string {
  return `delete globalThis[${tokenJson}];`;
}

function settleAttach(
  session: SessionHost,
  rawObjectId: string,
  attach: string,
  reloadMark: number,
  frameId?: string,
): Promise<SettleAttachResult> {
  return session.withLock(() => {
    const gone = settleGone(session, reloadMark, frameId);
    if (gone) return { gone };
    if (!session.frameAlive(frameId)) {
      return { gone: session.destroyedReply(CONTEXT_DESTROYED_MESSAGE) };
    }
    const resp = session.wasm.cdp("Runtime.callFunctionOn", {
      functionDeclaration: attach,
      objectId: rawObjectId,
      returnByValue: true,
      awaitPromise: false,
    });
    return { gone: null, resp };
  });
}

function settleTick(
  session: SessionHost,
  readState: string,
  reloadMark: number,
  frameId?: string,
): Promise<SettleTickResult> {
  return session.withLock(async () => {
    const gone = settleGone(session, reloadMark, frameId);
    if (gone) return { gone };
    if (!session.frameAlive(frameId)) {
      return { gone: session.destroyedReply(CONTEXT_DESTROYED_MESSAGE) };
    }
    await session.loadPendingImages();
    const resp = session.wasm.cdp("Runtime.evaluate", {
      expression: readState,
      returnByValue: true,
      awaitPromise: false,
    });
    if (resp?.error) {
      return { gone: session.destroyedReply(resp.error.message || CONTEXT_DESTROYED_MESSAGE) };
    }
    const value = asRecord(asRecord(resp?.result).result).value;
    return { gone: null, state: value };
  });
}

function settleDrain(
  session: SessionHost,
  reloadMark: number,
  frameId?: string,
): Promise<SettleDrainResult> {
  return session.withLock(async () => {
    const gone = settleGone(session, reloadMark, frameId);
    if (gone) return { gone, nextTimerMs: null };
    const flushed = asRecord(await session.flushHostEvents({ pumpAsync: false }));
    const rawNext = flushed.nextTimerMs;
    const nextTimerMs = typeof rawNext === "number" ? rawNext : null;
    return { gone: null, nextTimerMs };
  });
}

function settlePump(
  session: SessionHost,
  elapsed: number,
  reloadMark: number,
  frameId?: string,
): Promise<SettleReplyResult> {
  return session.withLock(() => {
    const gone = settleGone(session, reloadMark, frameId);
    if (gone) return { gone };
    session.ksCall("__ks.pumpTimers", { advanceMs: elapsed });
    return { gone: null };
  });
}

async function settlePollStep(
  session: SessionHost,
  reloadMark: number,
  frameId: string | undefined,
  deadline: number,
): Promise<SettleStepResult> {
  const drained = await settleDrain(session, reloadMark, frameId);
  if (drained.gone) return { reply: drained.gone, done: false };
  if (frameId && session.detachedFrames.has(frameId)) {
    return { reply: session.destroyedReply(CONTEXT_DESTROYED_MESSAGE), done: false };
  }
  const sleepMs =
    drained.nextTimerMs === null ? 16 : Math.min(Math.max(drained.nextTimerMs, 4), 50);
  const remaining = deadline - Date.now();
  if (remaining <= 0) return { reply: null, done: true };
  await new Promise<void>((resolve) => setTimeout(() => resolve(), Math.min(sleepMs, remaining)));
  const tickNow = Date.now();
  const elapsed = tickNow - session.timerClockAt;
  if (elapsed > 0) {
    session.timerClockAt = tickNow;
    const pumped = await settlePump(session, elapsed, reloadMark, frameId);
    if (pumped.gone) return { reply: pumped.gone, done: false };
  }
  return { reply: null, done: false };
}

async function settlePoll(
  session: SessionHost,
  tokenJson: string,
  reloadMark: number,
  frameId: string | undefined,
  deadline: number,
): Promise<SettlePollResult> {
  const readState =
    `(function () { var s = globalThis[${tokenJson}]; return s ? s.state : 'pending'; })()`;
  let state: unknown = "pending";
  for (;;) {
    const tick = await settleTick(session, readState, reloadMark, frameId);
    if (tick.gone) return { reply: tick.gone, state };
    state = tick.state;
    if (state === "fulfilled" || state === "rejected") return { reply: null, state };
    if (Date.now() >= deadline) return { reply: null, state };
    const step = await settlePollStep(session, reloadMark, frameId, deadline);
    if (step.reply) return { reply: step.reply, state };
    if (step.done) return { reply: null, state };
  }
}

async function settleFulfilled(
  session: SessionHost,
  tokenJson: string,
  wantValue: boolean,
): Promise<JsonRecord> {
  const cleanup = settleCleanup(tokenJson);
  const expression =
    `(function () { var s = globalThis[${tokenJson}]; ${cleanup} ` +
    `return s ? s.value : undefined; })()`;
  const response = await session.withLock(() =>
    session.wasm.cdp("Runtime.evaluate", {
      expression,
      returnByValue: wantValue,
      awaitPromise: false,
    }),
  );
  await session.withLock(() => session.flushHostEvents({ pumpAsync: false }));
  return adaptEval(session, response);
}

async function settleRejected(session: SessionHost, tokenJson: string): Promise<JsonRecord> {
  const cleanup = settleCleanup(tokenJson);
  const expression =
    `(function () { var s = globalThis[${tokenJson}]; ${cleanup} ` +
    `throw s ? s.reason : new Error('rejected'); })()`;
  const response = await session.withLock(() =>
    session.wasm.cdp("Runtime.evaluate", {
      expression,
      returnByValue: false,
      awaitPromise: false,
    }),
  );
  await session.withLock(() => session.flushHostEvents({ pumpAsync: false }));
  return adaptEval(session, response);
}

async function settleTimeout(session: SessionHost, tokenJson: string): Promise<JsonRecord> {
  const cleanup = settleCleanup(tokenJson);
  await session.withLock(() => {
    session.wasm.cdp("Runtime.evaluate", {
      expression: cleanup,
      returnByValue: true,
      awaitPromise: false,
    });
  });
  await session.withLock(() => session.flushHostEvents({ pumpAsync: false }));
  return session.destroyedReply("drop-v8: awaitPromise did not settle");
}

async function settleRun(
  session: SessionHost,
  rawObjectId: string,
  tokenJson: string,
  wantValue: boolean,
  reloadMark: number,
  frameId: string | undefined,
): Promise<JsonRecord> {
  const attach = settleAttachScript(tokenJson);
  const attached = await settleAttach(session, rawObjectId, attach, reloadMark, frameId);
  if (attached.gone) return attached.gone;
  if (attached.resp?.error) {
    return session.destroyedReply(attached.resp.error.message || CONTEXT_DESTROYED_MESSAGE);
  }
  const deadline = Date.now() + 25_000;
  const poll = await settlePoll(session, tokenJson, reloadMark, frameId, deadline);
  if (poll.reply) return poll.reply;
  if (poll.state === "fulfilled") return settleFulfilled(session, tokenJson, wantValue);
  if (poll.state === "rejected") return settleRejected(session, tokenJson);
  return settleTimeout(session, tokenJson);
}

export async function settlePromise(
  session: SessionHost,
  rawObjectId: string,
  wantValue: boolean,
  reloadMark: number,
  frameId?: string,
): Promise<JsonRecord> {
  const token = "__ksAwaitSettled_" + (session.awaitSeq += 1);
  const tokenJson = JSON.stringify(token);
  const initial = settleGone(session, reloadMark, frameId);
  if (initial) return initial;
  session.beginSettleWait();
  try {
    return await settleRun(session, rawObjectId, tokenJson, wantValue, reloadMark, frameId);
  } finally {
    session.endSettleWait();
  }
}

export function getProperties(
  session: SessionHost,
  objectId: string,
  opts?: JsonRecord,
): JsonRecord {
  const o = opts || {};
  const response = session.wasm.cdp("Runtime.getProperties", {
    objectId: session.fromWireObjectId(objectId),
    ownProperties: o.ownProperties !== false,
  });
  if (!response || response.error) return { result: [] };
  const payload = asRecord(response.result);
  const list: unknown[] = Array.isArray(payload.result) ? payload.result : [];
  const result = list.map((item): JsonRecord => {
    const d = asRecord(item);
    const out: JsonRecord = {
      name: String(d.name ?? ""),
      configurable: Boolean(d.configurable),
      enumerable: Boolean(d.enumerable),
      isOwn: Boolean(d.isOwn),
    };
    if (typeof d.writable === "boolean") out.writable = d.writable;
    if (d.value) out.value = remoteToPacked(session, d.value as JsonRecord);
    if (d.get) out.get = remoteToPacked(session, d.get as JsonRecord);
    if (d.set) out.set = remoteToPacked(session, d.set as JsonRecord);
    return out;
  });
  return { result };
}

export function releaseObject(session: SessionHost, objectId: string): JsonRecord {
  session.wasm.cdp("Runtime.releaseObject", {
    objectId: session.fromWireObjectId(objectId),
  });
  return { ok: true };
}

export function compileScript(
  session: SessionHost,
  expression: string,
  sourceURL?: string,
  persistScript?: boolean,
): JsonRecord {
  if (persistScript === false) return { ok: true, scriptId: null };
  const seq = ++session.scriptSeq;
  const scriptId = "cs:" + session.stamp + ":" + seq;
  const source = String(expression ?? "");
  const scripts = scriptStore(session);
  scripts.set(scriptId, source);
  scripts.set(String(seq), source);
  return { ok: true, scriptId };
}

export async function runScript(
  session: SessionHost,
  scriptId: string,
  opts?: JsonRecord,
): Promise<JsonRecord> {
  const scripts = scriptStore(session);
  let expression: unknown = scripts.get(scriptId);
  if (expression === undefined && typeof scriptId === "string") {
    const m = /^cs:[^:]*:(\d+)$/.exec(scriptId);
    if (m) expression = scripts.get(m[1]);
  }
  if (expression === undefined) {
    return {
      ...session.drainReply(),
      ok: false,
      exception: {
        text: "Uncaught",
        message: "drop-v8: unknown scriptId",
        stack: null,
        className: "Error",
      },
    };
  }
  return evaluate(session, String(expression ?? ""), opts);
}

export async function dispatchMouseEvent(
  session: SessionHost,
  type: string,
  init?: JsonRecord,
): Promise<JsonRecord> {
  const i = init || {};
  const cdpType = MOUSE_EVENT_TYPES[type];
  let nav: JsonRecord = {};
  if (cdpType) {
    const params: JsonRecord = {
      type: cdpType,
      x: Number(i.clientX) || 0,
      y: Number(i.clientY) || 0,
      button: buttonName(i.button),
      clickCount: Number(i.detail) || 1,
      modifiers: modifiersFromInit(i),
    };
    if (cdpType === "mouseReleased") params.suppressClick = true;
    if (typeof i.buttons === "number") params.buttons = i.buttons;
    if (cdpType === "mouseWheel") {
      params.deltaX = Number(i.deltaX) || 0;
      params.deltaY = Number(i.deltaY) || 0;
      params.deltaZ = Number(i.deltaZ) || 0;
      params.deltaMode = Number(i.deltaMode) || 0;
    }
    nav = session.ksCall("Input.dispatchMouseEvent", params) || {};
    session.markPaintDirty();
  }
  await session.flushHostEvents({ pumpAsync: false });
  const reply: JsonRecord = {};
  Object.assign(reply, emptyKeyReply(), session.drainReply());
  reply.hashNavigateTo = null;
  if (nav && typeof nav === "object") Object.assign(reply, nav);
  return reply;
}

export async function dispatchKeyEvent(
  session: SessionHost,
  type: string,
  init?: JsonRecord,
): Promise<KeyReply> {
  const i = init || {};
  const cdpType = KEY_EVENT_TYPES[type];
  let nav: JsonRecord = {};
  if (cdpType) {
    const params: JsonRecord = {
      type: cdpType,
      key: i.key ?? "",
      code: i.code ?? "",
      text: i.text ?? "",
      modifiers: modifiersFromInit(i),
    };
    if (typeof i.keyCode === "number") params.windowsVirtualKeyCode = i.keyCode;
    nav = session.ksCall("Input.dispatchKeyEvent", params) || {};
    session.markPaintDirty();
  }
  await session.flushHostEvents({ pumpAsync: false });
  const reply: KeyReply = emptyKeyReply();
  Object.assign(reply, session.drainReply());
  if (nav && typeof nav === "object") Object.assign(reply, nav);
  return reply;
}

export async function insertText(session: SessionHost, text: string): Promise<JsonRecord> {
  session.wasm.cdp("Input.insertText", { text: String(text ?? "") });
  session.markPaintDirty();
  await session.flushHostEvents({ pumpAsync: false });
  const reply: JsonRecord = {};
  Object.assign(reply, emptyKeyReply(), session.drainReply());
  return reply;
}

export function updateScrollFromLayout(session: SessionHost): void {
  try {
    const metrics = session.cdpResult("Page.getLayoutMetrics", {});
    const lv = asRecord(metrics.layoutViewport);
    if (typeof lv.pageX === "number") session.scrollX = lv.pageX;
    if (typeof lv.pageY === "number") session.scrollY = lv.pageY;
  } catch {}
}

export function layoutMetrics(session: SessionHost): JsonRecord {
  let result: JsonRecord | null = null;
  try {
    result = session.cdpResult("Page.getLayoutMetrics", {});
  } catch {}
  const lv = asRecord(result?.layoutViewport);
  const cs = asRecord(result?.contentSize);
  const scrollX = typeof lv.pageX === "number" ? lv.pageX : session.scrollX;
  const scrollY = typeof lv.pageY === "number" ? lv.pageY : session.scrollY;
  const viewportWidth =
    typeof lv.clientWidth === "number" ? lv.clientWidth : session.viewportWidth;
  const viewportHeight =
    typeof lv.clientHeight === "number" ? lv.clientHeight : session.viewportHeight;
  session.scrollX = scrollX;
  session.scrollY = scrollY;
  return {
    viewportWidth,
    viewportHeight,
    scrollX,
    scrollY,
    contentWidth: typeof cs.width === "number" ? cs.width : viewportWidth,
    contentHeight: typeof cs.height === "number" ? cs.height : viewportHeight,
  };
}

export function recordScene(session: SessionHost, args?: JsonRecord): JsonRecord {
  const a = args || {};
  if (
    typeof a.sinceSeq === "number" &&
    a.sinceSeq === session.seq &&
    a.clip === undefined &&
    !a.omitBackground
  ) {
    return {
      scene: null,
      seq: session.seq,
      scrollX: session.scrollX,
      scrollY: session.scrollY,
      unchanged: true,
      idle: session.pendingPreloads.length === 0,
      clip: null,
      partial: false,
    };
  }
  const params: JsonRecord = { binary: true };
  if (a.clip !== undefined) params.clip = a.clip;
  if (typeof a.omitBackground === "boolean") params.omitBackground = a.omitBackground;
  if (typeof a.documentCrop === "boolean") params.documentCrop = a.documentCrop;
  let out: JsonRecord | null = null;
  try {
    out = session.ksCall("__ks.recordScene", params);
  } catch {}
  let scene: Uint8Array = new Uint8Array(0);
  const sceneLen = out?.sceneLen;
  if (typeof sceneLen === "number" && sceneLen > 0) {
    try {
      scene = session.wasm.takeLastScene();
    } catch {}
  } else if (out && typeof out.sceneBase64 === "string") {
    scene = base64ToBytes(out.sceneBase64);
  }
  if (scene.length === 0) scene = session.wasm.renderKsc0();
  if (scene.length === 0) {
    return {
      scene: null,
      error: "drop-v8: empty KSC0",
      seq: session.seq,
      scrollX: session.scrollX,
      scrollY: session.scrollY,
    };
  }
  const outScrollX = out?.scrollX;
  const outScrollY = out?.scrollY;
  if (typeof outScrollX === "number") session.scrollX = outScrollX;
  if (typeof outScrollY === "number") session.scrollY = outScrollY;
  if (!out || typeof outScrollX !== "number" || typeof outScrollY !== "number") {
    updateScrollFromLayout(session);
  }
  return {
    scene,
    seq: session.seq,
    scrollX: session.scrollX,
    scrollY: session.scrollY,
    unchanged: false,
    idle: session.pendingPreloads.length === 0,
    clip: a.clip ?? null,
    partial: false,
  };
}

export function dispatchWindowResize(session: SessionHost): void {
  try {
    session.wasm.cdp("Runtime.evaluate", {
      expression: "window.dispatchEvent(new Event('resize'))",
      returnByValue: true,
      awaitPromise: false,
    });
  } catch {}
}

export function setViewport(session: SessionHost, args?: JsonRecord): JsonRecord {
  const prevWidth = session.viewportWidth;
  const prevHeight = session.viewportHeight;
  const argWidth = args?.width;
  const argHeight = args?.height;
  const width = typeof argWidth === "number" ? argWidth : prevWidth;
  const height = typeof argHeight === "number" ? argHeight : prevHeight;
  session.viewportWidth = width;
  session.viewportHeight = height;
  try {
    session.cdpResult("Emulation.setDeviceMetricsOverride", {
      width,
      height,
      deviceScaleFactor: 1,
      mobile: args?.mobile === true,
    });
  } catch (err) {
    return {
      ok: false,
      width,
      height,
      scrollX: session.scrollX,
      scrollY: session.scrollY,
      error: errorMessage(err),
    };
  }
  if (session.pageLoaded && (width !== prevWidth || height !== prevHeight)) {
    dispatchWindowResize(session);
  }
  session.markPaintDirty();
  return { ok: true, width, height, scrollX: session.scrollX, scrollY: session.scrollY };
}

export function setMediaType(session: SessionHost, args?: JsonRecord): JsonRecord {
  const media = args?.media === "print" ? "print" : "screen";
  const params: JsonRecord = { media };
  const dark = args?.darkColorScheme;
  if (typeof dark === "boolean") {
    params.features = [{ name: "prefers-color-scheme", value: dark ? "dark" : "light" }];
  }
  try {
    session.cdpResult("Emulation.setEmulatedMedia", params);
  } catch (err) {
    return { ok: false, media, changed: false, error: errorMessage(err) };
  }
  return { ok: true, media, changed: true };
}

export function getRectFor(session: SessionHost, args?: JsonRecord): JsonRecord {
  const result = session.cdpResult("DOM.getBoxModel", session.targetParams(args));
  const model = asRecord(result.model);
  const content: unknown[] = Array.isArray(model.content) ? model.content : [];
  const rect = {
    x: Number(content[0]) || 0,
    y: Number(content[1]) || 0,
    width: Number(model.width) || 0,
    height: Number(model.height) || 0,
  };
  return { rect, rects: [rect] };
}

export function getOuterHTMLStream(session: SessionHost, args?: JsonRecord): JsonRecord {
  const html = session.outerHtmlFor(args?.nodeId as number);
  const bytes = textEncoder.encode(html);
  const stream = new ReadableStream<Uint8Array>({
    start(controller) {
      if (bytes.byteLength > 0) controller.enqueue(bytes);
      controller.close();
    },
  });
  return { byteLength: bytes.byteLength, outerHTMLUtf8: stream };
}

export function readLocationHref(session: SessionHost): string {
  const resp = session.wasm.cdp("Runtime.evaluate", {
    expression: "location.href",
    returnByValue: true,
    awaitPromise: false,
  });
  const value = asRecord(asRecord(resp?.result).result).value;
  return (typeof value === "string" && value ? value : null) as string;
}

export function accessibilityTree(session: SessionHost, args?: JsonRecord): JsonRecord {
  const result: JsonRecord = session.cdpResult("__ks.accessibilityTree", args || {}) || {};
  if (result && typeof result === "object" && "budgetError" in result) return result;
  let bytes: Uint8Array;
  if (typeof result.json === "string") bytes = textEncoder.encode(result.json);
  else if (typeof result.jsonBase64 === "string") bytes = base64ToBytes(result.jsonBase64);
  else if (result.json instanceof Uint8Array) bytes = result.json;
  else bytes = textEncoder.encode(JSON.stringify(result) ?? "");
  const stream = new ReadableStream<Uint8Array>({
    start(controller) {
      if (bytes.byteLength > 0) controller.enqueue(bytes);
      controller.close();
    },
  });
  const out: JsonRecord = { byteLength: bytes.byteLength, json: stream };
  if (result.readStamp) out.readStamp = result.readStamp;
  return out;
}

async function pumpTasksReply(session: SessionHost, a: JsonRecord): Promise<JsonRecord> {
  const hostNow = typeof a.nowMs === "number" && Number.isFinite(a.nowMs) ? a.nowMs : Date.now();
  const elapsed = Math.round(Math.max(16, Math.min(250, session.smoothFrameMs)));
  let fired = 0;
  const advanced = asRecord(session.ksCall("__ks.pumpTimers", { advanceMs: elapsed }) || {});
  const advancedFired = advanced.fired;
  if (typeof advancedFired === "number") fired += advancedFired;
  const flushed = asRecord(await session.flushHostEvents({ pumpAsync: false }));
  const flushedFired = flushed.fired;
  if (typeof flushedFired === "number") fired += flushedFired;
  if (fired > 0) {
    session.seq += 1;
    // Fast EMA (alpha 0.35) of the real fired-frame period: no slew cap, so Edge's
    // 50-100 ms frames converge in a few frames while single-frame jitter stays smooth.
    const gap = session.lastFiredHostMs > 0 ? hostNow - session.lastFiredHostMs : 0;
    const rawElapsed =
      session.lastFiredHostMs > 0
        ? Math.max(16, Math.min(250, hostNow - session.lastFiredHostMs))
        : 33;
    if (session.lastFiredHostMs <= 0 || gap <= 1000) {
      session.smoothFrameMs = Math.max(
        16,
        Math.min(250, session.smoothFrameMs * 0.65 + rawElapsed * 0.35),
      );
    }
    session.lastFiredHostMs = hostNow;
    session.timerClockAt = hostNow;
    session.ticksSinceClockMove = 0;
  } else if (hostNow - session.timerClockAt > 4000) {
    session.timerClockAt = hostNow;
    session.ticksSinceClockMove = 0;
  }
  const rawNextTimer = advanced.nextTimerMs;
  const nextTimerMs = typeof rawNextTimer === "number" ? rawNextTimer : undefined;
  const out: JsonRecord = {
    seq: session.seq,
    animating: fired > 0,
    pumped: fired,
    idle: fired === 0,
  };
  if (fired > 0) out.nextRafDelayMs = 1;
  else if (nextTimerMs !== undefined && nextTimerMs <= 50) {
    out.nextRafDelayMs = Math.max(1, Math.round(nextTimerMs));
  }
  return out;
}

function paintResourcesReply(session: SessionHost, a: JsonRecord): JsonRecord {
  const params: JsonRecord = {};
  if (a.imageHashes !== undefined) {
    const bytes = toU8(a.imageHashes);
    params.imageHashes = Array.from(bytes);
    params.imageHashesBase64 = bytesToBase64(bytes);
  }
  if (a.fontDataHashes !== undefined) {
    const bytes = toU8(a.fontDataHashes);
    params.fontDataHashes = Array.from(bytes);
    params.fontDataHashesBase64 = bytesToBase64(bytes);
  }
  try {
    const out = session.cdpResult("__ks.getPaintResources", params);
    const batch =
      out && typeof out.batchBase64 === "string"
        ? base64ToBytes(out.batchBase64)
        : new Uint8Array(0);
    return { batch };
  } catch (err) {
    return { batch: new Uint8Array(0), error: errorMessage(err) };
  }
}

async function fontUrlDataReply(session: SessionHost, a: JsonRecord): Promise<JsonRecord> {
  const req: JsonRecord = {};
  if (typeof a.url === "string" && a.url) req.url = a.url;
  if (typeof a.key === "string" && a.key) req.key = a.key;
  let out: JsonRecord | null = null;
  try {
    out = session.cdpResult("__ks.getFontUrlData", req);
  } catch {}
  if (out && typeof out.bytesBase64 === "string" && out.bytesBase64) {
    return { bytes: base64ToBytes(out.bytesBase64) };
  }
  const reqUrl = typeof req.url === "string" ? req.url : "";
  if (reqUrl && /^https?:/i.test(reqUrl)) {
    const bytes = await session.fetchFontBytes(reqUrl);
    if (bytes) return { bytes };
  }
  const outError = out?.error;
  const error =
    typeof outError === "string" && outError ? outError : "drop-v8: font data not found";
  return { bytes: null, error };
}

function enqueuePdfPages(
  controller: ReadableStreamDefaultController<Uint8Array>,
  pagesBase64: unknown[],
): boolean {
  for (const b64 of pagesBase64) {
    if (typeof b64 !== "string" || !b64) continue;
    let page: Uint8Array;
    try {
      page = base64ToBytes(b64);
    } catch (err) {
      controller.error(err);
      return false;
    }
    if (page.byteLength === 0) {
      controller.error(new Error("empty PDF scene page"));
      return false;
    }
    const len = new Uint8Array(4);
    new DataView(len.buffer).setUint32(0, page.byteLength, true);
    controller.enqueue(len);
    controller.enqueue(page);
  }
  return true;
}

function pdfScenePageStream(pagesBase64: unknown[]): ReadableStream<Uint8Array> {
  return new ReadableStream<Uint8Array>({
    start(controller) {
      if (enqueuePdfPages(controller, pagesBase64)) controller.close();
    },
  });
}

function recordPdfScenesReply(session: SessionHost, a: JsonRecord): JsonRecord {
  const params: JsonRecord = {
    width: a.width,
    height: a.height,
    marginTop: a.marginTop,
    marginRight: a.marginRight,
    marginBottom: a.marginBottom,
    marginLeft: a.marginLeft,
  };
  if (Array.isArray(a.laterPages)) params.laterPages = a.laterPages;
  const out = session.ksCall("__ks.recordPdfScenes", params);
  if (!out || out.error) {
    const outError = out?.error;
    return { pageCount: 0, error: outError || "recordPdfScenes failed" };
  }
  const pagesBase64: unknown[] = Array.isArray(out.pagesBase64) ? out.pagesBase64 : [];
  const pageCount = Number(out.pageCount) || pagesBase64.length;
  if (!pageCount || pageCount > 200) {
    return { pageCount: 0, error: "invalid pdf page count" };
  }
  const pages = pdfScenePageStream(pagesBase64);
  return { pages, pageCount };
}

function memoryStatsReply(session: SessionHost): JsonRecord {
  const out: JsonRecord = { bytes: session.wasm.memoryBytes(), initialBytes: 0, deltaBytes: 0 };
  if (typeof session.wasm.allocStats === "function") {
    const stats = session.wasm.allocStats();
    out.liveBytes = stats.liveBytes;
    out.peakBytes = stats.peakBytes;
  }
  return out;
}

function pageBoxJsonReply(session: SessionHost, a: JsonRecord): JsonRecord {
  try {
    const out = session.cdpResult("__ks.pageBoxJson", a || {});
    if (!out || out.ok === false) {
      return { ok: false, error: String(out?.error || "pageBoxJson failed") };
    }
    return { ok: true, json: typeof out.json === "string" ? out.json : "" };
  } catch (err) {
    return { ok: false, error: errorMessage(err) };
  }
}

async function traverseHistoryReply(session: SessionHost, a: JsonRecord): Promise<JsonRecord> {
  const delta = Number(a.delta) || 0;
  const url = typeof a.url === "string" ? a.url : "";
  const expression =
    `(function () { return typeof __ksTraverseHistory === "function"` +
    ` ? __ksTraverseHistory(${delta}, ${JSON.stringify(url)}) === true : false; })()`;
  const resp = session.wasm.cdp("Runtime.evaluate", {
    expression,
    returnByValue: true,
    awaitPromise: false,
  });
  const moved = asRecord(asRecord(resp?.result).result).value === true;
  const href = readLocationHref(session);
  if (href) session.url = href;
  await session.flushHostEvents({ pumpAsync: false });
  return { moved };
}

function beginMemoryRestoreReply(session: SessionHost, a: JsonRecord): JsonRecord {
  const memBytes =
    typeof a.memBytes === "number" && Number.isFinite(a.memBytes)
      ? Math.max(0, Math.floor(a.memBytes))
      : 0;
  const grown = session.wasm.growMemoryTo(memBytes);
  if (typeof a.url === "string") session.url = a.url;
  if (typeof a.seq === "number" && Number.isFinite(a.seq)) session.seq = a.seq;
  if (typeof a.timerClockAt === "number" && Number.isFinite(a.timerClockAt)) {
    session.timerClockAt = a.timerClockAt;
  }
  if (typeof a.smoothFrameMs === "number" && Number.isFinite(a.smoothFrameMs)) {
    session.smoothFrameMs = a.smoothFrameMs;
  }
  if (typeof a.ticksSinceClockMove === "number" && Number.isFinite(a.ticksSinceClockMove)) {
    session.ticksSinceClockMove = a.ticksSinceClockMove;
  }
  if (typeof a.width === "number" && Number.isFinite(a.width)) {
    session.viewportWidth = a.width;
  }
  if (typeof a.height === "number" && Number.isFinite(a.height)) {
    session.viewportHeight = a.height;
  }
  return { ok: true, memBytes: grown };
}

function finishMemoryRestoreReply(session: SessionHost): JsonRecord {
  const restored = asRecord(session.wasm.finishMemoryRestore() || {});
  const ok = restored.ok !== false;
  const reattached = typeof restored.reattached === "number" ? restored.reattached : 0;
  if (ok) {
    session.inited = true;
    session.pageLoaded = true;
    session.uaFontsLoaded = true;
  }
  return { ok, reattached, stats: session.wasm.galeStats() };
}

function snapshotMemoryMetaReply(session: SessionHost): JsonRecord {
  return {
    memBytes: session.wasm.memoryBytes(),
    url: session.url,
    seq: session.seq,
    timerClockAt: session.timerClockAt,
    smoothFrameMs: session.smoothFrameMs,
    ticksSinceClockMove: session.ticksSinceClockMove,
    width: session.viewportWidth,
    height: session.viewportHeight,
    inFlightLoads:
      session.activeAsyncDeliveries + session.preloadTasks.size + session.pendingPreloads.length,
    openSockets: session.wsSockets.size,
    wasmHandles: session.wasm.wasmHandleCount(),
    cryptoKeys: session.cryptoKeys.size,
    pageLoaded: session.pageLoaded === true,
  };
}

function takeGaleEmittedReply(session: SessionHost): JsonRecord {
  return {
    emitted: session.wasm.takeGaleEmitted(),
    stats: session.wasm.galeStats(),
    inFlightLoads:
      session.activeAsyncDeliveries + session.preloadTasks.size + session.pendingPreloads.length,
    openSockets: session.wsSockets.size,
    wasmHandles: session.wasm.wasmHandleCount(),
    cryptoKeys: session.cryptoKeys.size,
    pageLoaded: session.pageLoaded === true,
  };
}

function queryDomTreeMethods(session: SessionHost, method: string, a: JsonRecord): unknown {
  switch (method) {
    case "getDocument": {
      const result = session.cdpResult("DOM.getDocument", {
        depth: a.depth ?? 1,
        pierce: a.pierce === true,
      });
      return { root: result.root };
    }
    case "nodeSubtree": {
      const result = session.cdpResult("DOM.describeNode", {
        nodeId: a.nodeId,
        depth: a.depth ?? -1,
      });
      return { node: result.node ?? null };
    }
    case "nodeAncestors":
      return session.cdpResult("__ks.nodeAncestors", a);
    case "childNodeLists":
      return session.cdpResult("__ks.childNodeLists", a);
    case "getAncestorElementIds":
      return session.cdpResult("__ks.getAncestorElementIds", a);
    case "notRenderedNodeIds":
      return session.cdpResult("__ks.notRenderedNodeIds", a);
    case "formStateSnapshot":
      return session.cdpResult("__ks.formStateSnapshot", a);
    case "setControlValueAsUser":
      return session.cdpResult("__ks.setControlValueAsUser", a);
    case "accessibilityTree":
      return accessibilityTree(session, a);
    case "querySelector": {
      try {
        const result = session.cdpResult("DOM.querySelector", { selector: a.selector });
        return { nodeId: result.nodeId ?? 0 };
      } catch (err) {
        return { nodeId: 0, error: errorMessage(err) };
      }
    }
    case "querySelectorAll": {
      try {
        const result = session.cdpResult("DOM.querySelectorAll", { selector: a.selector });
        return { nodeIds: result.nodeIds ?? [] };
      } catch (err) {
        return { nodeIds: [], error: errorMessage(err) };
      }
    }
    case "getOuterHTML":
      return getOuterHTMLStream(session, a);
    case "getOuterHTMLAndSeq":
      return {
        outerHTML: session.outerHtmlFor(0),
        seq: session.seq,
        scrollX: session.scrollX,
        scrollY: session.scrollY,
      };
    case "describeNode": {
      const params = session.targetParams(a);
      params.depth = a.depth ?? 0;
      const result = session.cdpResult("DOM.describeNode", params);
      return { node: result.node ?? null };
    }
    case "resolveNode": {
      const result = session.cdpResult("DOM.resolveNode", { nodeId: a.nodeId });
      if (!result.object) return {};
      const object = { ...asRecord(result.object) };
      if (object.objectId) object.objectId = session.toWireObjectId(object.objectId as string);
      return { object };
    }
    case "getAttributes": {
      const result = session.cdpResult("DOM.getAttributes", { nodeId: a.nodeId });
      return { attributes: result.attributes ?? [] };
    }
    case "setAttributeValue": {
      session.cdpResult("DOM.setAttributeValue", {
        nodeId: a.nodeId,
        name: a.name,
        value: a.value ?? "",
      });
      return {};
    }
    case "removeAttribute": {
      session.cdpResult("DOM.removeAttribute", { nodeId: a.nodeId, name: a.name });
      return {};
    }
    case "removeNode": {
      session.cdpResult("DOM.removeNode", { nodeId: a.nodeId });
      return {};
    }
    case "focus": {
      session.cdpResult("DOM.focus", session.targetParams(a));
      return {};
    }
    case "scrollIntoViewIfNeeded": {
      const params = session.targetParams(a);
      if (a.rect) params.rect = a.rect;
      try {
        const result = session.cdpResult("DOM.scrollIntoViewIfNeeded", params);
        return { found: true, scrolled: Boolean(result?.scrolled) };
      } catch {
        return { found: false };
      }
    }
    case "getRect":
      return getRectFor(session, a);
    case "getBoxModel": {
      const result = session.cdpResult("DOM.getBoxModel", session.targetParams(a));
      return { model: result.model ?? null };
    }
    case "getContentQuads": {
      const result = session.cdpResult("DOM.getContentQuads", session.targetParams(a));
      return { quads: result.quads ?? [] };
    }
    case "elementFromPoint": {
      const result = session.cdpResult("DOM.getNodeForLocation", {
        x: Number(a.x) || 0,
        y: Number(a.y) || 0,
      });
      return { nodeId: result.nodeId ?? 0 };
    }
    case "getComputedStyle": {
      const result = session.cdpResult("CSS.getComputedStyleForNode", { nodeId: a.nodeId });
      return { computedStyle: result.computedStyle ?? [] };
    }
    case "getInlineStylesForNode": {
      const result = session.cdpResult("CSS.getInlineStylesForNode", session.targetParams(a));
      return { inlineStyle: result.inlineStyle ?? null };
    }
    default:
      return NOT_HANDLED;
  }
}

function queryDomLayoutMethods(session: SessionHost, method: string, a: JsonRecord): unknown {
  switch (method) {
    case "layoutMetrics":
      return layoutMetrics(session);
    case "setViewport":
      return setViewport(session, a);
    case "setMediaType":
      return setMediaType(session, a);
    case "setScriptExecutionDisabled":
      session.scriptExecutionDisabled = a.disabled === true;
      return { ok: true, disabled: session.scriptExecutionDisabled };
    case "setLayoutMode":
      session.layoutMode = String(a.mode || "full");
      return { ok: true, mode: session.layoutMode };
    case "getLayoutMode":
      return { mode: session.layoutMode };
    case "setCdpDomActive": {
      session.cdpDomActive = a.active === true;
      session.ksCall("__ks.setCdpDomActive", { active: a.active === true });
      return { ok: true };
    }
    case "setSuppressBackgrounds": {
      const out = session.ksCall("__ks.setSuppressBackgrounds", {
        suppress: a.enabled === true,
      });
      return { ok: out?.ok !== false, changed: out?.changed === true };
    }
    case "awaitPendingResources":
      return { ok: true, waited: false, timedOut: false };
    case "hasPendingCriticalResources":
      return { pending: false };
    case "recordScene":
      return recordScene(session, a);
    case "markPaintDamage":
      return { ok: true };
    case "paintDamageSince":
      return { ids: [] };
    default:
      return NOT_HANDLED;
  }
}

function queryDomRuntimeMethods(session: SessionHost, method: string, a: JsonRecord): unknown {
  switch (method) {
    case "pumpTasks":
      return pumpTasksReply(session, a);
    case "getPaintResources":
      return paintResourcesReply(session, a);
    case "getFontUrlData":
      return fontUrlDataReply(session, a);
    case "refetchImage":
      return { key: null };
    case "recordPdfScenes":
      return recordPdfScenesReply(session, a);
    case "enumerateStyleSheets":
      return session.cdpResult("__ks.enumerateStyleSheets", a);
    case "parseStyleSheet":
      return session.cdpResult("__ks.parseStyleSheet", a);
    case "matchSelectorList":
      return session.cdpResult("__ks.matchSelectorList", a);
    case "getPageState":
      return {
        seq: session.seq,
        scrollX: session.scrollX,
        scrollY: session.scrollY,
        href: session.url,
        title: session.title,
      };
    case "getSceneStats":
      return {
        seq: session.seq,
        scrollX: session.scrollX,
        scrollY: session.scrollY,
        statsJson: "{}",
      };
    case "getMemoryStats":
      return memoryStatsReply(session);
    case "pageBoxJson":
      return pageBoxJsonReply(session, a);
    case "traverseHistory":
      return traverseHistoryReply(session, a);
    case "setHistoryLength": {
      const length = Math.max(0, Number(a.length) || 0);
      session.wasm.cdp("Runtime.evaluate", {
        expression:
          `if (typeof __ksSetHistoryLength === "function") __ksSetHistoryLength(${length});`,
        returnByValue: true,
        awaitPromise: false,
      });
      return { ok: true };
    }
    case "snapshotMemoryMeta":
      return snapshotMemoryMetaReply(session);
    case "readMemoryChunk":
      return session.wasm.readMemoryChunk(a.offset as number, a.length as number);
    case "beginMemoryRestore":
      return beginMemoryRestoreReply(session, a);
    case "writeMemoryChunk": {
      const ok = session.wasm.writeMemoryChunk(a.offset as number, a.bytes as Uint8Array);
      return ok
        ? { ok: true }
        : { ok: false, error: "drop-v8: writeMemoryChunk out of bounds" };
    }
    case "finishMemoryRestore":
      return finishMemoryRestoreReply(session);
    case "takeGaleEmitted":
      return takeGaleEmittedReply(session);
    default:
      return NOT_HANDLED;
  }
}

export async function queryDom(
  session: SessionHost,
  method: string,
  args?: JsonRecord,
): Promise<unknown> {
  const a = args || {};
  const tree = queryDomTreeMethods(session, method, a);
  if (tree !== NOT_HANDLED) return tree;
  const layout = queryDomLayoutMethods(session, method, a);
  if (layout !== NOT_HANDLED) return layout;
  const runtime = queryDomRuntimeMethods(session, method, a);
  if (runtime !== NOT_HANDLED) return runtime;
  return {};
}

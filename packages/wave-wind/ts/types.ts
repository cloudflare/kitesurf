// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Shared strict TypeScript types across the wave-wind loaded-worker runtime.

import type { RpcTarget } from "cloudflare:workers";

export type HeaderPair = [string, string];

export type JsonRecord = Record<string, unknown>;

export interface CdpResponse {
  result?: JsonRecord;
  error?: { code?: number; message?: string };
}

export interface LoadPageResult {
  title?: string;
  domNodes?: number;
  scripts?: number;
  errors?: number;
  errorList?: string[];
}

export interface AllocStats {
  liveBytes: number;
  peakBytes: number;
}

export interface GaleEmittedShader {
  digest: string;
  inputs: number;
  uniforms: number;
  wasmBase64: string;
}

export interface MemoryChunkResult {
  zero?: boolean;
  bytes?: Uint8Array;
  length: number;
}

export interface FinishRestoreResult {
  ok: boolean;
  reattached: number;
}

export interface WasmExports {
  memory: WebAssembly.Memory;
  __indirect_function_table?: WebAssembly.Table;
  ww_alloc(len: number): number;
  ww_dealloc(ptr: number, len: number): void;
  ww_result_ptr(): number;
  ww_init(width: number, height: number): number;
  ww_preload(
    up: number,
    ul: number,
    cp: number,
    cl: number,
    bp: number,
    bl: number,
    status: number,
  ): number;
  ww_load_page(
    up: number,
    ul: number,
    hp: number,
    hl: number,
    runFlag: number,
    paintFlag: number,
  ): number;
  ww_parse_begin?(up: number, ul: number): number;
  ww_parse_chunk?(ptr: number, len: number): number;
  ww_parse_finish?(runFlag: number, paintFlag: number): number;
  ww_render_ksc0(): number;
  ww_take_last_scene(): number;
  ww_cdp(mp: number, ml: number, pp: number, pl: number): number;
  ww_alloc_live_bytes?(): number;
  ww_alloc_peak_bytes?(): number;
  ww_gale_register_slot?(
    dp: number,
    dl: number,
    slot: number,
    inputs: number,
    uniforms: number,
  ): void;
  ww_gale_take_emitted?(): number;
  ww_gale_stats?(): number;
  ww_gale_reattach_all?(): number;
  ww_wasm_invoke_cb?(cbId: number, argsPtr: number, argsLen: number, outPtr: number): number;
  webgl_gale_sample_2d_16?: WebAssembly.ExportValue;
  webgl_gale_sample_cube_16?: WebAssembly.ExportValue;
  webgl_gale_pow_16?: WebAssembly.ExportValue;
}

export interface WasmRuntime {
  resetWasmHostBridge(): void;
  init(width: number, height: number): boolean;
  preload(url: string, status: number, contentType: string, body: Uint8Array | string): void;
  loadPage(url: string, html: string, runScripts: boolean, paint: boolean): LoadPageResult;
  renderKsc0(): Uint8Array;
  takeLastScene(): Uint8Array;
  cdp(method: string, params?: JsonRecord): CdpResponse;
  memoryBytes(): number;
  allocStats(): AllocStats;
  takeGaleEmitted(): GaleEmittedShader[];
  galeStats(): JsonRecord;
  growMemoryTo(bytes: number): number;
  readMemoryChunk(offset: number, length: number): MemoryChunkResult;
  writeMemoryChunk(
    offset: number,
    bytes: Uint8Array | ArrayBufferView | ArrayBuffer | number[],
  ): boolean;
  finishMemoryRestore(): FinishRestoreResult;
  wasmHandleCount(): number;
}

export interface OutboundRequest {
  url: string;
  method: string;
  headers: HeaderPair[];
  body: ArrayBuffer | null;
}

export type OutboundFetch = (req: OutboundRequest) => Promise<Response>;

export interface UpstreamStub {
  (msg: { event: string; params: unknown }): Promise<unknown> | void;
  dup?(): UpstreamStub;
  [Symbol.dispose]?(): void;
}

export interface OutboundStub extends OutboundFetch {
  dup?(): OutboundStub;
  [Symbol.dispose]?(): void;
}

export interface OutboundSession {
  outbound: OutboundFetch | null;
}

export interface FollowRedirectsResult {
  response: Response;
  url: string;
  finalUrl: string;
  redirected: boolean;
}

export interface DrainFields {
  console: JsonRecord[];
  cookieWrites: unknown[];
  cdpMutations: JsonRecord[];
  documentReopened?: boolean;
}

export interface KeyReply extends DrainFields {
  defaultPrevented: boolean;
  navigateTo: string | null;
  navigatePost: JsonRecord | null;
}

export interface CryptoKeySession {
  cryptoKeys: Map<number, CryptoKey>;
  cryptoKeySeq: number;
}

export interface FontMeta {
  family?: string;
  weight: string;
  weightMin?: number;
  weightMax?: number;
  style: string;
}

export interface SubresourceSpec {
  kind: "Script" | "Stylesheet" | "Font" | "Image" | string;
  url: string;
  cors?: string;
  charset?: string;
  fontMeta?: FontMeta | null;
}

export interface HtmlDecodeResult {
  text: string;
  charset: string;
}

export interface DataUrlResult {
  contentType: string;
  bytes: Uint8Array;
}

export interface ModuleEntry {
  url: string;
  source: string | null;
  isExternal: boolean;
}

export interface ModuleDef {
  url: string;
  code: string;
}

export interface FlushHostOptions {
  pumpAsync?: boolean;
  maxTimerWaitMs?: number;
  deadlineMs?: number;
}

export interface FlushHostResult {
  asyncStarted: boolean;
}

export interface SessionInit {
  upstream?: UpstreamStub | null;
  outbound?: OutboundStub | null;
}

export interface SessionBoot {
  initScripts?: string[];
  userAgent?: string;
  referrer?: string;
}

export interface SessionHost extends OutboundSession, CryptoKeySession {
  upstream: UpstreamStub | null;
  stamp: string;
  initScripts: string[];
  userAgent: string;
  referrer: string;
  pendingConsole: JsonRecord[];
  pendingCookieWrites: unknown[];
  pendingExceptions: JsonRecord[];
  pendingMutations: JsonRecord[];
  pendingUpstream: Array<{ event: string; params: unknown }>;
  wsSockets: Map<number, WebSocket>;
  wsCloseRequests: Map<number, { code?: number; reason?: string }>;
  pageEpoch: number;
  hostFlushScheduled: boolean;
  pendingDocumentReopened: boolean;
  loadGatePending: boolean;
  loadGateSerial: number;
  reopenedNeedsLoad: boolean;
  reopenedProcessing: boolean;
  reopenedDepth: number;
  reopenedScripts: Set<unknown>;
  scriptLoadUrls: Set<string>;
  pendingPreloads: Promise<unknown>[];
  backgroundScriptLoadIds: Map<unknown, unknown>;
  initialNavigateFlush: boolean;
  imageStates: Map<number, string>;
  awaitSeq: number;
  settleWaiters: number;
  timerClockAt: number;
  smoothFrameMs: number;
  lastFiredHostMs: number;
  ticksSinceClockMove: number;
  cdpDomActive: boolean;
  bufferedSameDocNavs: JsonRecord[];
  bufferingNavs: boolean;
  wasm: WasmRuntime;
  inited: boolean;
  pageLoaded: boolean;
  viewportWidth: number;
  viewportHeight: number;
  url: string;
  title: string;
  seq: number;
  scrollX: number;
  scrollY: number;
  scriptExecutionDisabled: boolean;
  layoutMode: string;
  preloaded: Set<string>;
  preloadTasks: Map<string, Promise<unknown>>;
  activeAsyncDeliveries: number;
  uaFontsLoaded: boolean;
  detachedFrames: Set<string>;
  scripts: Map<string, { source: string; sourceURL: string }>;
  scriptSeq: number;
  cookies: string;
  reloadSerial: number;
  closed: boolean;
  closedPromise: Promise<void>;

  withLock<T>(fn: () => Promise<T> | T, priority?: boolean): Promise<T>;
  call(method: string, params?: JsonRecord): Promise<unknown>;
  ksCall(method: string, params?: JsonRecord): JsonRecord | null;
  cdpResult(method: string, params?: JsonRecord): JsonRecord;
  drainReply(): DrainFields;
  hydrateCdpMutation(mutation: JsonRecord): JsonRecord | null;
  emitUpstream(event: string, params: unknown): void;
  markPaintDirty(): void;
  sendUpstreamQueue(): Promise<void>;
  toWireObjectId(raw: string): string;
  fromWireObjectId(id: string): string;
  initWasm(vw: number, vh: number): void;
  seedRuntime(dateBaseMs?: number): void;
  installDateClock(): void;
  resetDateClock(): void;
  installReloadHook(): void;
  installPerformanceClock(): void;
  resetPerformanceClock(): void;
  scheduleHostFlush(): void;
  absorbHostEvents(events: JsonRecord | null | undefined): boolean;
  flushHostEvents(opts?: FlushHostOptions): Promise<FlushHostResult>;
  closePageSockets(): void;
  raceClosed<T>(promise: Promise<T>, fallback?: T): Promise<T | null>;
  readResponseBytes(response: Response): Promise<Uint8Array | null>;
  readResponseText(response: Response): Promise<string | null>;
  fetchOutboundResource(
    url: string,
    headers?: HeaderPair[],
    redirectMode?: string,
  ): Promise<FollowRedirectsResult | null>;
  preloadSubresource(sub: SubresourceSpec): Promise<unknown>;
  fetchFontBytes(url: string): Promise<{ bytes: Uint8Array; contentType: string } | null>;
  prepareModuleScripts(html: string, docUrl: string): Promise<string>;
  loadPendingImages(opts?: { skipLazy?: boolean }): Promise<boolean>;
  ensureUaFonts(): Promise<void>;
  dispatchLoadEventForNode(nodeId: number, eventType?: string): void;
  flushDeferredDynamicScripts(): void;
  installIframeContent(params: JsonRecord): Promise<JsonRecord>;
  iframeInstallsSettled(): Promise<JsonRecord>;
  releaseDeferredLoadInner(): Promise<boolean>;
  fetchFrameDocument(url: string): Promise<{ html: string; finalUrl: string; status: number } | null>;
  installAttachedFrame(frame: JsonRecord): Promise<void>;
  trackBackgroundPreload(promise: Promise<unknown>): void;
  trackBackgroundScriptLoad(item: JsonRecord): boolean;
  isCrossOriginRequestUrl(url: string): boolean;
  beginSettleWait(): void;
  endSettleWait(): void;
  frameAlive(frameId: string | undefined): boolean;
  destroyedReply(message: string): JsonRecord;
  rootNodeId(): number;
  outerHtmlFor(nodeId: number): string;
  targetParams(args: JsonRecord | undefined): JsonRecord;
  updateScrollFromLayout(): void;
  layoutMetrics(): JsonRecord;
  recordScene(args?: JsonRecord): JsonRecord;
  dispatchWindowResize(): void;
  setViewport(args?: JsonRecord): JsonRecord;
  setMediaType(args?: JsonRecord): JsonRecord;
  getRectFor(args?: JsonRecord): JsonRecord;
  getOuterHTMLStream(args?: JsonRecord): JsonRecord;
  readLocationHref(): string;
  accessibilityTree(args?: JsonRecord): JsonRecord;
  makeRenderPort(): RpcTarget;
  close(): void;
}

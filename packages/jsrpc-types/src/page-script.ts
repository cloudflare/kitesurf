// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Defines PageScript session methods, wire shapes, and upstream events.

import type {
  ConsoleEntry,
  DocumentHistory,
  ExceptionEntry,
  HistoryEntryRecord,
  JsWindowDrain,
  PackedException,
  PackedResult,
} from "./shared.ts";
import type { QueryDomArgs, QueryDomMethod, QueryDomResult } from "./query-dom.ts";
import type { RenderPort } from "./page-renderer.ts";
import type {
  WorkerEventParams,
  WorkerImportedScript,
  WorkerNavigatorInfo,
} from "./dedicated-worker.ts";
import type { SandboxRestrictions } from "./sandbox.ts";
import type { CommittedOrigin } from "./frame-origin.ts";

export interface ModulePreloadPin {
  url: string;
  integrity: string | null;
}

export type { SandboxRestrictions } from "./sandbox.ts";
export type { CommittedOrigin } from "./frame-origin.ts";

/** Non-Latin face groups whose outlines are actually needed by static `<svg><text>` blocks. */
export interface SourceOutlineGroups {
  symbols: boolean;
  symbols2: boolean;
  math: boolean;
  cjk: boolean;
  cjkRegions: string[];
  scripts: string[];
}

/** The font faces a document's source wants before its first layout. */
export interface SourceFontScan {
  /** A real `<canvas>`, or an inline `<svg>` with `<text>`, which paints glyph outlines. */
  outline: boolean;
  /** Whether outlines must cover non-Latin, symbol, math, CJK, and emoji glyphs. */
  outlineNonLatin: boolean;
  /** When set, only these non-Latin groups need full outlines; others may stay shaping-only. */
  outlineGroups?: SourceOutlineGroups;
  symbols: boolean;
  symbols2: boolean;
  /** Math-only symbol text, which neither symbol face nor a UA face covers. */
  math: boolean;
  emoji: boolean;
  cjk: boolean;
  /** Regional Han faces (`JP`, `TC`) the page's `lang` or kana asks for. */
  cjkRegions: string[];
  mono: boolean;
  serif: boolean;
  /** Script face tags, in registration order. */
  scripts: string[];
  /** A named character reference the scans cannot decode, so the parsed text needs a probe. */
  namedRefs: boolean;
}

/** A document sent to `navigate` as UTF-8 with the whole-source scans PageScript needs, so the
 * page isolate can free the source after the parse. A string would live until a major GC. */
export interface NavigateSource {
  utf8: Uint8Array;
  fonts: SourceFontScan;
  /** Whether the source has an `on…=` attribute. */
  eventHandlerAttributes: boolean;
  /** The leading doctype, normalised, the UTF-8 offset just past it, and its original-case
   * identifiers. */
  doctype: {
    markup: string;
    utf8End: number;
    name: string;
    publicId: string;
    systemId: string;
  } | null;
}

export interface NavigateOptions {
  cookies?: string;
  connectionId?: string;
  mainFrameId?: string;
  cookieKey?: string;
  // The browser context's localStorage area for the document's origin (engine
  // state/local-storage.ts). Absent for an opaque origin or a child frame, whose localStorage
  // stays in the isolate for this document only.
  localStorage?: Array<[string, string]>;
  // The tab's sessionStorage area for the document's origin (engine target.ts), absent whenever
  // localStorage is: its storage then stays in the isolate too.
  sessionStorage?: Array<[string, string]>;
  // What this document may know of the tab's session history. A child frame gets the counts and
  // only its own entry.
  history?: DocumentHistory;
  navigationType?: "reload" | "back_forward"; // absent for any other navigation
  // The effective iframe sandbox restrictions for this document, already intersected with its
  // ancestors. Absent means no restrictions.
  sandbox?: SandboxRestrictions;
  // Set via Emulation.setScriptExecutionDisabled; blocks page scripts without disabling CDP eval.
  scriptExecutionDisabled?: boolean;
  // The committed origins of this document's ancestors, nearest first. The engine supplies this
  // trusted snapshot for a child navigation; page script never derives it from the page.
  ancestorOrigins?: CommittedOrigin[];
  modulePreloadPins?: ModulePreloadPin[];
  // The engine's immutable per-document policy record, installed before page script runs.
  documentGate?: DocumentGate;
  scriptPolicy?: {
    cspHeaders: string[];
    cspReportOnlyHeaders: string[];
    metaCsp: string[];
  };
  bindingNames?: string[];
  charset?: string;
  contentType?: string;
  defaultStyle?: string;
  viewportWidth?: number;
  viewportHeight?: number;
  viewportMobile?: boolean;
  layoutMode?: "full" | "off";
  traced?: boolean;
  expectIframeInstalls?: boolean;
  // Resource Timing entries for external scripts the engine prefetched before the page parsed
  // them, which the page reports through `performance.getEntriesByType("resource")`.
  resourceTimings?: Array<{
    name: string;
    initiatorType: string;
    startTime: number;
    duration: number;
  }>;
  // Whether the document's COOP/COEP headers made it cross-origin isolated.
  crossOriginIsolated?: boolean;
  darkColorScheme?: boolean;
  ttyUaCss?: number;
  ttyCss?: string;
  ttyCellW?: number;
  ttyCellH?: number;
  // Set while a scene stream follows the target: the page records one scene once it has parsed
  // and its stylesheets are in, before its scripts run, and sends it as `kitesurf.earlyScene`.
  earlyScene?: { producer?: "client" };
}

export interface GateDecisionRecord {
  allowed: boolean;
  reason?: string;
  message?: string;
  reportOnly?: string;
}
export type GateModuleType = "javascript" | "json" | "text";
export interface ParserScriptDecision extends GateDecisionRecord {
  body?: string;
  url?: string;
  kind?: "classic" | "module";
  moduleType?: GateModuleType;
}
export interface ParserStyleDecision extends GateDecisionRecord {
  body?: string;
  url?: string;
  readable?: boolean;
}
export interface ImportMapDecision {
  scriptDomIndex: number;
  baseUrl: string;
  source: string;
}
export interface ResourceDecision extends ParserStyleDecision {
  moduleType?: GateModuleType;
}
/** The engine's record for one document: a snapshot no page mutation can change. */
export interface DocumentGate {
  gateId: string;
  frameId: string;
  documentUrl: string;
  baseUrl: string;
  // The committed origin: "" when opaque (sandbox without allow-same-origin, data:), the
  // embedder's origin for about:blank/srcdoc, and the inner origin for blob:.
  documentOrigin: string;
  policies: { enforced: string[]; reportOnly: string[] };
  upgradeInsecureRequests: boolean;
  sandboxScripts: boolean;
  scriptExecutionDisabled: boolean;
  evalAllowed: boolean;
  parserScripts: ParserScriptDecision[];
  parserStyles: ParserStyleDecision[];
  importMaps: ImportMapDecision[];
  resources: Map<string, ResourceDecision>;
}
export type GateRequest =
  | {
      requestId: string;
      kind: "script";
      url: string | null;
      integrity: string | null;
      nonce: string | null;
      body: string | null;
      module: boolean;
      expectedModuleType?: GateModuleType;
      corsMode: "cors" | "no-cors";
      runtimeInserted: boolean;
      parserOrdinal?: number;
    }
  | {
      requestId: string;
      kind: "style-link";
      url: string;
      corsMode: "cors" | "no-cors";
      nonce?: string | null;
      integrity?: string | null;
    }
  | { requestId: string; kind: "style-import"; url: string }
  | {
      requestId: string;
      kind: "style-element" | "style-attribute";
      body: string;
      nonce?: string | null;
    }
  | { requestId: string; kind: "handler"; body: string; name?: string }
  | { requestId: string; kind: "javascript-url"; body: string }
  | { requestId: string; kind: "worker"; url: string; module: boolean };
export type GateReply =
  | {
      requestId: string;
      allowed: true;
      body?: string;
      readable?: boolean;
      moduleType?: GateModuleType;
      reportOnly?: string;
    }
  | { requestId: string; allowed: false; reason: string; message: string; reportOnly?: string };
export interface ModuleLoadError {
  readonly src: string;
  readonly domIndex?: number;
  readonly message: string;
}

export type HistoryHandling = "replace" | "reload";

export interface SameDocumentNavigationEvent {
  url: string;
  navigationType: "fragment" | "historyApi" | "other";
  kind: string;
  previousUrl: string;
  historyDelta?: number; // how many entries a move ("traverse" or "frameStep") went
  // What a cross-document navigation (kind "navigate") does to the current entry. It adds an
  // entry when absent.
  historyHandling?: HistoryHandling;
}

export interface NavigateSummary extends Partial<JsWindowDrain> {
  readyState?: "interactive";
  title: string;
  nodeCount: number;
  documentNodeId: number;
  url: string;
  scriptCount?: number;
  exceptions?: ExceptionEntry[];
  phases?: Record<string, number>;
  bundleExec?: string[];
  fontDegradedReads?: number;
  sameDocumentNavigations?: SameDocumentNavigationEvent[];
}

export interface LoadCompletion extends JsWindowDrain {
  phases: Record<string, number>;
  exceptions?: ExceptionEntry[];
  readyAt?: number;
  sentAt?: number;
}

export interface OkReply {
  ok: true;
}

export interface UnloadReply extends OkReply {
  console?: ConsoleEntry[];
  cookieWrites?: string[];
  // The document's own history entries, read after its pagehide listeners. The engine keeps them
  // for the next document that has them.
  history?: HistoryEntryRecord[];
}

export interface DrainConsoleReply extends JsWindowDrain {
  exceptions?: ExceptionEntry[];
  documentReopened?: boolean;
}

export interface EvalOptions {
  returnByValue?: boolean;
  awaitPromise?: boolean;
  // Targets a parent-hosted same-origin child frame's contentWindow realm in this isolate.
  frameId?: string;
}

export interface CallFunctionOnOptions extends EvalOptions {
  thisObjectId?: string;
}

export interface ArgSpec {
  json?: string;
  objectId?: string;
}

export type EvalResult = (PackedResult | PackedException) &
  JsWindowDrain & { documentReopened: boolean };

export interface PropertyDescriptor {
  name: string;
  configurable: boolean;
  enumerable: boolean;
  isOwn: boolean;
  writable?: boolean;
  value?: PackedResult;
  get?: PackedResult;
  set?: PackedResult;
}

export type RunScriptReply =
  | EvalResult
  | (PackedException & Partial<JsWindowDrain> & { documentReopened?: boolean });

export type CompileScriptReply = { ok: true; scriptId: string | null } | PackedException;

export interface IframeContentParams {
  frameId: string;
  ownerBackendNodeId: number;
  html: string;
  url: string;
  // The document base URL, which differs from `url` for a srcdoc child.
  baseUrl?: string;
  failed: boolean;
  mimeType?: string;
  crossOrigin?: boolean;
  // The child document's active restrictions. A facade without allow-scripts keeps no inline
  // handlers, because it is parsed in the embedder's realm.
  sandbox: SandboxRestrictions;
  // The doctype of the child's own parse input. The HTML snapshot in `html` drops it, so the
  // identifiers a document type needs arrive here; null when the document declares none.
  doctype?: IframeDoctype | null;
  // Set when the frame's own script went to the document: the engine's key for it, which the
  // page's history keeps instead of the URL. `adds` when the navigation adds a step.
  ownNavigation?: { key: string; adds: boolean };
}

/** A leading doctype's identifiers, as a DocumentType reports them: absent ids are "". */
export interface IframeDoctype {
  name: string;
  publicId: string;
  systemId: string;
}

export interface FrameBitmapParams {
  ownerBackendNodeId: number;
  width: number;
  height: number;
  rgba: Uint8Array;
}

export interface ClearFrameBitmapParams {
  ownerBackendNodeId: number;
}

export interface FrameBitmapReply {
  ok: boolean;
  rc: number;
  error?: string;
}

export interface DeliverMessageParams {
  dataJson: string;
  origin: string;
  sourceFrameOwnerId?: number;
  fromParent?: boolean;
  // A child that never gets an isolate has its facade in the parent's realm, so the parent's page
  // script dispatches the message on that frame window instead of the top window.
  targetFrameId?: string;
}

export interface ModifierKeys {
  altKey?: boolean;
  ctrlKey?: boolean;
  metaKey?: boolean;
  shiftKey?: boolean;
}

export interface MouseEventInit extends ModifierKeys {
  bubbles: boolean;
  cancelable: boolean;
  clientX: number;
  clientY: number;
  button: number;
  buttons: number;
  detail: number;
  deltaX: number;
  deltaY: number;
  deltaZ: number;
  deltaMode: number;
  // Private: true when this wheel event continues the transaction its predecessor started.
  // The page reuses the document point its first event hit-tested, so scrolling under the
  // pointer cannot retarget the gesture. Never sent to a page's event listeners.
  _kitesurfWheelTransaction?: boolean;
}

export interface KeyEventInit extends ModifierKeys {
  bubbles: boolean;
  cancelable: boolean;
  key: string;
  code: string;
  text: string;
  keyCode?: number;
  location?: number;
  repeat?: boolean;
  ttyKeyboard?: boolean;
  /** Editing commands such as "moveWordLeft" that the client sent along with the key. */
  commands?: string[];
}

export interface NavigatePost {
  url: string;
  postData?: string;
  postContentType?: string;
}

export interface KeyDispatchReply extends JsWindowDrain {
  defaultPrevented?: boolean;
  navigateTo?: string | null;
  navigatePost?: NavigatePost | null;
}

export interface MouseDispatchReply extends KeyDispatchReply {
  hashNavigateTo?: string | null;
  // What the clicked link asks of its navigation's Referer: "no-referrer" for rel=noreferrer,
  // else its referrerpolicy attribute. Absent when the link asks for nothing.
  navigateReferrerPolicy?: string;
}

export interface PageScriptSession {
  /** Resolves at DOMContentLoaded while the session continues the resource drain. */
  navigate(
    html: string | NavigateSource,
    url: string,
    opts?: NavigateOptions,
  ): Promise<NavigateSummary>;
  /** Waits for the bounded resource drain, `load`, and post-load tasks during navigation.
   * Resource draining has a 25-second budget; teardown can return partial results.
   * A pipelined call waits for `navigate` to publish the drain.
   */
  awaitLoad(): Promise<LoadCompletion>;
  unload(): Promise<UnloadReply>;
  drainConsole(): Promise<DrainConsoleReply>;
  syncCookies(cookies: string): Promise<OkReply>;
  webStorage(params: WebStorageParams): Promise<WebStorageReply>;
  installBindings(names: string[]): Promise<OkReply>;
  // Not ok when the iframe is no longer in the document.
  // The frame is then gone, and the engine drops it.
  installIframeContent(params: IframeContentParams): Promise<{ ok: boolean }>;
  iframeInstallsSettled(): Promise<OkReply>;
  setFrameBitmap(params: FrameBitmapParams): Promise<FrameBitmapReply>;
  /** Clears a previously displayed child bitmap, e.g. when its next document is refused. */
  clearFrameBitmap(params: ClearFrameBitmapParams): Promise<OkReply>;
  deliverMessage(params: DeliverMessageParams): Promise<{ ok: boolean; error?: string }>;
  deliverWorkerEvent(params: WorkerEventParams): Promise<OkReply>;
  gate(request: GateRequest): Promise<GateReply>;
  evaluate(expression: string, opts: EvalOptions): Promise<EvalResult>;
  callFunctionOn(
    functionDeclaration: string,
    argSpecs: ArgSpec[],
    opts: CallFunctionOnOptions,
  ): Promise<EvalResult>;
  releaseObject(objectId: string): Promise<OkReply>;
  getProperties(
    objectId: string,
    opts: { ownProperties?: boolean },
  ): Promise<{ result: PropertyDescriptor[] }>;
  compileScript(
    expression: string,
    sourceURL: string,
    persistScript: boolean,
  ): Promise<CompileScriptReply>;
  runScript(scriptId: string, opts: EvalOptions): Promise<RunScriptReply>;
  /** Runs one typed DOM operation in this generation; await dependent operations in order. */
  queryDom<M extends QueryDomMethod>(method: M, args: QueryDomArgs<M>): Promise<QueryDomResult<M>>;
  dispatchMouseEvent(type: string, init: MouseEventInit): Promise<MouseDispatchReply>;
  dispatchKeyEvent(type: string, init: KeyEventInit): Promise<KeyDispatchReply>;
  insertText(text: string): Promise<KeyDispatchReply>;
}

export type PageScriptMethod = keyof PageScriptSession;

export type PageScriptReply<M extends PageScriptMethod> = Awaited<ReturnType<PageScriptSession[M]>>;

type NoParams = Record<string, never>;

export interface PageScriptWireParams {
  navigate: { html: string | NavigateSource; url: string; opts?: NavigateOptions };
  awaitLoad: NoParams;
  unload: NoParams;
  drainConsole: NoParams;
  syncCookies: { cookies: string };
  webStorage: WebStorageParams;
  installBindings: { names: string[] };
  installIframeContent: IframeContentParams;
  iframeInstallsSettled: NoParams;
  setFrameBitmap: FrameBitmapParams;
  clearFrameBitmap: ClearFrameBitmapParams;
  deliverMessage: DeliverMessageParams;
  deliverWorkerEvent: WorkerEventParams;
  gate: GateRequest;
  evaluate: { expression: string; opts?: EvalOptions };
  callFunctionOn: {
    functionDeclaration: string;
    argSpecs?: ArgSpec[];
    opts?: CallFunctionOnOptions;
  };
  releaseObject: { objectId: string };
  getProperties: { objectId: string; opts?: { ownProperties?: boolean } };
  compileScript: { expression: string; sourceURL: string; persistScript: boolean };
  runScript: { scriptId: string; opts?: EvalOptions };
  queryDom: { method: QueryDomMethod; args?: QueryDomArgs<QueryDomMethod> };
  dispatchMouseEvent: { type: string; init: MouseEventInit };
  dispatchKeyEvent: { type: string; init: KeyEventInit };
  insertText: { text: string };
}

export type PageScriptArgBuilders = {
  [M in PageScriptMethod]: (params: PageScriptWireParams[M]) => Parameters<PageScriptSession[M]>;
};

export interface WireMeta {
  t: number;
  tp?: string;
}

export interface RetainedPageScriptSession {
  // Replies must remain cloneable data; a returned function becomes a live RPC capability.
  call<M extends PageScriptMethod>(
    method: M,
    params: PageScriptWireParams[M],
    meta: WireMeta,
  ): Promise<PageScriptReply<M>>;
  /** Mints a renderer pull port attached to this retained PageScript generation. */
  makeRenderPort(): RenderPort & Rpc.RpcTargetBranded;
  close(): Promise<void>;
}

export type RetainedPageScriptSessionTarget = RetainedPageScriptSession & Rpc.RpcTargetBranded;
export type RetainedPageScriptSessionStub = Rpc.Stub<RetainedPageScriptSessionTarget>;

export interface ReceivedSessionInit {
  upstream?: Rpc.Stub<OpenSessionInit["upstream"]>;
  outbound?: Rpc.Stub<NonNullable<OpenSessionInit["outbound"]>>;
  gate?: Rpc.Stub<NonNullable<OpenSessionInit["gate"]>>;
}

export type PageScriptEntrypoint = PageScriptSession & {
  // Use the retained-session form for live DOM; entrypoint calls can hit a cold sibling isolate.
  makeRenderPort(): RenderPort & Rpc.RpcTargetBranded;
  openSession(init: OpenSessionInit): RetainedPageScriptSessionTarget;
  killIsolate(reason?: string): void;
} & Rpc.WorkerEntrypointBranded;

export type PageScriptEntrypointStub = Fetcher<PageScriptEntrypoint>;

export interface UpstreamEvents {
  "kitesurf.bindingCalled": { name: string; payload: string };
  "kitesurf.diag": { ev: "start" | "end"; op: string; t: number };
  // The page buffered an exception that no command's reply may carry for a while: the engine
  // drains the document to report it.
  "kitesurf.exceptionsPending": Record<never, never>;
  // A navigation the page starts carries the cookies its document stored before it, which the
  // engine stores before it builds the request (page-script withNavigationCookies).
  "kitesurf.formSubmitNavigate": NavigatePost & { cookieWrites?: string[] };
  "kitesurf.frameAttached": {
    frameId: string;
    ownerBackendNodeId: number;
    url: string;
    name?: string;
    id?: string;
    loading?: string;
    // The iframe's sandbox attribute at the navigation start; absent means no attribute.
    sandbox?: string | null;
  };
  "kitesurf.frameDetached": { frameId: string };
  "kitesurf.frameLifecycle": { frameId: string; name: "DOMContentLoaded" | "load" };
  "kitesurf.frameNavigated": { frameId: string; url: string; sandbox?: string | null };
  // The page's history moves a frame back to a document its own script went to.
  // `key` is the ownNavigation.key that the engine gave for it.
  "kitesurf.frameRestored": { frameId: string; key: string };
  "kitesurf.frameStoppedLoading": { frameId: string };
  "kitesurf.insertedScriptRan": { url: string; bytes: number; run: "baked" | "stale" | "boa" };
  // localStorage changes on a page with a seeded area, batched per microtask. The engine applies
  // them to the browser context's area for the origin. `seq` counts this document's batches.
  "kitesurf.localStorage": { ops: LocalStorageOp[]; seq: number };
  // The same for sessionStorage, which the engine keeps per tab rather than per browser
  // context; `seq` counts this document's sessionStorage batches.
  "kitesurf.sessionStorage": { ops: LocalStorageOp[]; seq: number };
  "kitesurf.modelContextToolsAdded": { tools: WebMcpTool[] };
  "kitesurf.modelContextToolsRemoved": { names: string[] };
  "kitesurf.navigatedWithinDocument": SameDocumentNavigationEvent & {
    cookieWrites?: string[]; // set for a cross-document navigation (kind "navigate")
  };
  // A script's history.go to an entry of another document, which only the engine can load.
  // `cookieWrites` as for a navigation.
  "kitesurf.traverseHistory": { delta: number; cookieWrites?: string[] };
  "kitesurf.paintDirty": Record<never, never>;
  // The scene NavigateOptions.earlyScene asks for. The engine streams it as the document's first
  // frame, since the navigation does not return until the document's scripts have run.
  "kitesurf.earlyScene": { reply: QueryDomResult<"recordScene"> };
  // The wasm module trapped and is poisoned; `message` is the trap's.
  "kitesurf.wasmTerminated": { message: string };
  "kitesurf.postMessage": {
    toFrameOwnerId?: number;
    toParent?: true;
    dataJson: string;
    targetOrigin: string;
    // Set by the engine when it queues the message for a child frame, from the sender's
    // committed URL; page script never supplies it.
    sourceOrigin?: string;
  };
  "kitesurf.workerCreate": {
    workerId: number;
    url: string;
    name: string;
    source: string;
    importBase: string;
    imports: WorkerImportedScript[];
    navigator: WorkerNavigatorInfo;
  };
  "kitesurf.workerPostMessage": { workerId: number; data: unknown };
  "kitesurf.workerTerminate": { workerId: number };
}

export type UpstreamEventName = keyof UpstreamEvents;

/** A change to a shared localStorage area, as the engine applies it. */
export type LocalStorageOp =
  | { op: "set"; key: string; value: string }
  | { op: "remove"; key: string }
  | { op: "clear" };

// The engine's calls on a page's Web Storage. `flush` sends the unsent localStorage changes now.
// `apply` makes changes from another source (another page, a CDP client) and fires `storage`
// events with `url` (none when null); `seq` is the page's last batch the area held before them.
// `entries` reads sessionStorage, whose unsent changes only the page holds.
export type WebStorageParams =
  | { op: "flush" }
  // Part of the next document's seed for an area, sent ahead of navigate, which carries the
  // rest; the page joins them when it builds the area.
  | { op: "seed"; area: "local" | "session"; entries: Array<[string, string]> }
  | {
      op: "apply";
      area: "local" | "session";
      ops: LocalStorageOp[];
      url: string | null;
      seq: number;
    }
  | { op: "entries"; area: "session" };

export interface WebStorageReply {
  // The last localStorage batch this document sent, after a flush.
  seq: number;
  entries?: Array<[string, string]>;
}

export interface WebMcpTool {
  name: string;
  description: string;
  inputSchema?: unknown;
  annotations?: {
    readOnly?: boolean;
    untrustedContent?: boolean;
    consequential?: boolean;
    debugging?: boolean;
    autosubmit?: boolean;
  };
  backendNodeId?: number;
}

export type UpstreamMessage<E extends UpstreamEventName = UpstreamEventName> = {
  [K in E]: { event: K; params: UpstreamEvents[K] };
}[E];

export type ReceivedUpstreamParams = {
  readonly [
    K in {
      [E in UpstreamEventName]: keyof UpstreamEvents[E];
    }[UpstreamEventName]
  ]?: unknown;
};

export interface SessionOutboundRequest {
  url: string;
  method: string;
  headers: Array<[string, string]>;
  body: ArrayBuffer | ReadableStream<Uint8Array> | null;
}

export type SessionOutbound = (request: SessionOutboundRequest) => Promise<Response>;

export interface OpenSessionInit {
  upstream: (message: UpstreamMessage) => void;
  outbound?: SessionOutbound;
  gate?: { request(request: GateRequest): Promise<GateReply> };
}

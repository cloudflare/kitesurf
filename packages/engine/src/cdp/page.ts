// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Implements CDP Page commands and coordinates navigation, frames, and screencasts.

import type Protocol from "devtools-protocol";
import { decodeHtmlBytes } from "@kitesurf/dom-shim/html-encoding";
import {
  SANDBOX_ALLOW_ALL,
  committedOriginOfUrl,
  embeddingPolicyVerdict,
  intersectSandbox,
  parseSandboxAttribute,
  sameCommittedOrigin,
  type SandboxRestrictions,
} from "@kitesurf/script-gate";
import type { CommittedOrigin } from "@kitesurf/jsrpc-types/frame-origin";
import type {
  CdpParamsOf,
  CdpEvent,
  CdpRequest,
  CdpRequestOf,
  ChildFrameBudget,
  FrameState,
  NavigationHistoryEntry,
  ScreencastState,
  TargetState,
} from "./types.ts";
import type { DispatchCtx } from "./dispatch.ts";
import { defineDomain, stub } from "./domain.ts";
import { CDP_COMMAND_UNHANDLED } from "./types.ts";
import {
  resolvePreNavScriptTarget,
  resolveTarget,
  sessionOf,
  stubQueryDom,
  type QueryDomArgs,
  type QueryDomResult,
} from "./page-session.ts";
import { emitOopifExecutionContext, emitOopifExecutionContextDestroyed } from "./runtime.ts";
import {
  applyTtyNavParams,
  DEFAULT_TTY_CELL_HEIGHT_PX,
  DEFAULT_TTY_CELL_WIDTH_PX,
} from "../tty/nav-params.ts";
import { navigateSourceFromScan, navigateSourceOf } from "@kitesurf/page-script/source-scan";
import { ttyFocusStylesheet, ttyUaStylesheet } from "../tty/stylesheet.ts";
import { deliverEarlyScene, earlySceneRequest, wakeSceneStream } from "./scene-stream.ts";
import {
  cancelAndRemoveTargetWheelQueues,
  findWheelQueues,
  getWheelQueue,
  moveWheelQueue,
  removeWheelQueue,
  setWheelHandoffDrain,
  stopAndRemoveWheelQueue,
} from "./wheel-queue.ts";
import {
  createDom,
  extractScriptDescriptorsFromDom,
  scanDocument,
  type DomHandle,
} from "../wasm.ts";
import { EarlyDocumentScan } from "../eval/early-document-scan.ts";
import { prefetchExternalScripts } from "../eval/prefetch-scripts.ts";
import {
  applyImportMapGate,
  applyPreFetchScriptGate,
  documentBaseUrl,
  documentGateContext,
  learnedScriptGate,
  resolveScriptUrl,
} from "../eval/script-gate.ts";
import {
  clampViewport,
  DEFAULT_VIEWPORT_HEIGHT,
  DEFAULT_VIEWPORT_WIDTH,
  MAX_SIDE,
} from "./viewport.ts";
import {
  astroIslandModuleUrls,
  modulePreloadSeeds,
  walkModuleGraph,
} from "../eval/walk-module-graph.ts";
import { traceSpan, redactUrl } from "../tracing.ts";
import { makeWallClock } from "../eval/host-clock.ts";
import { htmlTagSpans, removeHtmlTagSpans } from "../eval/html-tag-spans.ts";
import { DiagSpanTracker } from "./diag-spans.ts";
import { registerTailTrace } from "../eval/tail-trace-registry.ts";
import {
  analyzeClassicSource,
  buildScriptBundle,
  insertedSourceDigests,
  type ClassicAnalysisCache,
} from "../eval/script-bundle.ts";
import {
  forgetLearnedScript,
  learnedScriptsFor,
  recordInsertedScript,
} from "../eval/learned-scripts.ts";
import { nextRouteChunkUrls } from "../eval/next-route-chunks.ts";
import { maySpeculate, prefetchBestEffort } from "../eval/speculative-prefetch.ts";
import { scriptGateIsNoop } from "@kitesurf/script-gate";
import {
  LinkPrefetchCollector,
  LinkTagScanner,
  createEarlyStylesheetPrefetch,
  cspMayRestrictStyles,
  scanLinkPrefetches,
  startStylesheetPrefetch,
  type EarlyStylesheetPrefetch,
  type PrefetchedStylesheets,
} from "../eval/prefetch-stylesheets.ts";
import { getTracker } from "./network-events-registry.ts";
import {
  scanForWasmUrls,
  scanForInlineWasm,
  scanForWasmStringLiterals,
  bakeInlineWasm,
  bakeWasmStringLiterals,
  prefetchWasmModules,
  type WasmBake,
} from "../eval/prefetch-wasm.ts";
import { makeTargetId } from "./types.ts";
import type { StyleCache } from "./style-cache.ts";
import {
  buildFrameResourceTree,
  buildFrameTree,
  frameAncestorOrigins,
  makeChildFrameState,
  makeFrameInfo,
  makeMainFrameState,
  MAX_IFRAME_DEPTH,
  isSrcdocUrl,
  mintFrameId,
  mintLoaderId,
  originOf,
  resolvesToEmbedderOrigin,
} from "./frames.ts";
import { emitChildFrameAttachAndStart } from "./iframe-events.ts";
import {
  consoleEntryToCdpEvent,
  createWaveWindHotSwapStub,
  exceptionEntryToCdpEvent,
  getOrCreatePageScript,
  hasCachedGaleShaders,
  pageIsolateCaps,
  pageScriptCacheKey,
  recordGaleShaders,
  originOf as pageScriptOriginOf,
  type PageScriptInitTimings,
  type PageScriptStub,
  valueJsonWithinLimit,
} from "../eval/page-script.ts";
import {
  registerIsolateLimitListener,
  unregisterIsolateLimitListenersForTarget,
  type IsolateLimitNotice,
} from "../eval/limit-registry.ts";
import {
  disposeStub,
  publishStub,
  retireStub,
  type GenerationDeps,
} from "./page-script-generation.ts";
import { emitSessionStart } from "../observability.ts";
import type { CallerOutboundProps, SandboxOutboundOverride } from "../eval/outbound.ts";
import { getOutboundInflight } from "../eval/outbound.ts";
import { walkRedirects } from "../eval/redirect-walk.ts";
import { navigationFetchMetadata } from "../fetch-metadata.ts";
import { schemefulSite } from "../public-suffix.ts";
import { determineReferrer, parseReferrerPolicy } from "@kitesurf/script-gate/referrer-policy";
import { PageRendererManager, withTimeout } from "../eval/page-renderer.ts";
import { headersToRecord, type NetworkEventTracker } from "./network-events.ts";
import { effectiveExtraHeaders } from "./network.ts";
import { isWorkerUpstreamEvent } from "./dedicated-workers.ts";
import { isRecord } from "../guards.ts";
import { classifyRequest } from "../request-blocker.ts";
import { emitMutations, viewportNavigateOptions } from "./dom.ts";
import { frontendNodes, sessionKeyOf } from "./dom-frontend.ts";
import { cookieKeyFor } from "./cookie-jar-registry.ts";
import {
  localStorageOrigin,
  readLocalStorageOps,
  type LocalStorage,
} from "../state/local-storage.ts";
import { changeLocalStorage, liveCopies, StorageCopy } from "./storage-copies.ts";
import { dropTargetImages } from "../eval/resource-store.ts";
import {
  documentKind,
  escapeHtml,
  imageDocumentHtml,
  jsonViewerHtml,
  svgDocumentHtml,
} from "./document-kind.ts";
import {
  MAX_DOCUMENT_BYTES,
  MAX_STYLESHEET_BYTES,
  cappedErrorText,
  readCappedBytes,
  readCappedText,
  type CappedBody,
} from "../read-capped.ts";
import {
  clearToolsForNavigate,
  emitToolsAdded,
  emitToolsRemoved,
  reconcileTools,
} from "./webmcp.ts";
import {
  emitFrameTarget,
  jarForTarget,
  localStorageForTarget,
  sessionStorageForTarget,
  announceOopifTarget,
  destroyOopifTarget,
  pickTarget,
  recycleRenderer,
} from "./target.ts";
import {
  ensureTargetDom,
  freeDetachedDom,
  releaseFallbackHtml,
  releaseFrameDom,
  releaseTargetDom,
  releasedFallbackError,
} from "./dom-release.ts";
import { clearStyleSheetsForNavigate, syncStyleSheetsFromEnumeration } from "./css.ts";
import { emitScriptParsed, hasDebuggerListeners, makeCompiledScriptMeta } from "./debugger.ts";
import {
  currentDocument,
  documentHistory,
  joinDocument,
  keepFrameDocument,
  keepHistoryEntries,
  keptFrameDocument,
  liveHistory,
  shareEntry,
  sharesDocument,
  sharesEntry,
  startDocument,
} from "./session-history.ts";
import type { ScriptBundle } from "../eval/script-bundle.ts";
import type { ParentScriptDescriptor, DocScan } from "../wasm.ts";
import type {
  IframeDoctype,
  LoadCompletion,
  NavigateOptions,
  ReceivedUpstreamParams,
  SameDocumentNavigationEvent,
  UpstreamEventName,
} from "@kitesurf/jsrpc-types/page-script";
import type { CdpMutation, ConsoleEntry, ExceptionEntry } from "@kitesurf/jsrpc-types/shared";
import type { RenderFrameArgs, PrespawnedFrame } from "../eval/oopif-render.ts";

const RENDER_DRAIN_TIMEOUT_MS = 10_000;
const RENDER_DRAIN_GRACE_MS = 2_500;
// Capture attempts a screenshot makes while navigations keep replacing the document under it.
const SCREENSHOT_NAVIGATION_ATTEMPTS = 3;

const MAX_CONSECUTIVE_AUTO_RELOADS = 3;
const AUTO_RELOAD_SETTLED_MS = 2_000;

const MILLISECONDS_PER_SECOND = 1_000;
const MAX_IMAGE_QUALITY = 100;
const DEFAULT_IMAGE_QUALITY = 80;
// Encoded bytes E plus base64 and JSON strings cost about 3.7E in the engine.
// At 16 MiB that leaves room for a 40-60 MB baseline in a 128 MB isolate.
const MAX_SCREENSHOT_ENCODED_BYTES = 16 * 1024 * 1024;
const MAX_SCREENSHOT_DIMENSION = 65_535;
// The band rasterizer walks the whole scene once per 128-row band, so a large area is minutes of
// work even when both sides are legal. 64M px admits a 1280x40000 full-page capture.
const MAX_SCREENSHOT_PIXELS = 64 * 1024 * 1024;
const MAX_WEBP_SCREENSHOT_PIXELS = 2_560 * 2_560;
const MAX_WEBP_SCREENSHOT_DIMENSION = 4_096;
const MIN_SCREENCAST_DIMENSION = 32;
const MIN_SCREENCAST_FRAME_INTERVAL_MS = 16;
const MAX_SCREENCAST_FRAME_INTERVAL_MS = 1_000;
const MAX_SCREENCAST_EVERY_NTH_FRAME = 60;
const MAX_SCREENCAST_FRAMES_IN_FLIGHT = 8;
const MIN_ACK_POLL_INTERVAL_MS = 2;
const MAX_ACK_POLL_INTERVAL_MS = 8;
const DEFAULT_PDF_PAPER_WIDTH_INCHES = 8.5;
const DEFAULT_PDF_PAPER_HEIGHT_INCHES = 11;
const DEFAULT_PDF_MARGIN_INCHES = 1 / 2.54;
const MAX_PDF_MARGIN_INCHES = 50;
const MAX_NAVIGATION_ERROR_SAMPLES = 3;
const MAX_NAVIGATION_ERROR_PREVIEW_CHARS = 120;
const MAX_CDP_DEBUG_ERROR_PREVIEW_CHARS = 80;
const MAX_FIRST_ERROR_CHARS = 300;
const MAX_PENDING_CHILD_POST_MESSAGES = 32;
// The page's own list has the same limit (dom-shim constants.ts). It is always the tail of this
// one up to the current entry, so earlier documents' entries go first, then both drop the same.
const MAX_SESSION_HISTORY_ENTRIES = 50;
const VALID_NAVIGATION_TRANSITIONS = [
  "link",
  "typed",
  "address_bar",
  "auto_bookmark",
  "auto_subframe",
  "manual_subframe",
  "generated",
  "auto_toplevel",
  "form_submit",
  "reload",
  "keyword",
  "keyword_generated",
  "other",
] as const satisfies readonly NavigationHistoryEntry["transitionType"][];
const VALID_NAVIGATION_TRANSITION_SET: ReadonlySet<string> = new Set(VALID_NAVIGATION_TRANSITIONS);

interface PdfPageLayout {
  width: number;
  height: number;
  cssPageSize: boolean;
  marginTopPx: number;
  marginRightPx: number;
  marginBottomPx: number;
  marginLeftPx: number;
}

function isNavigationTransitionType(
  value: string,
): value is NavigationHistoryEntry["transitionType"] {
  return VALID_NAVIGATION_TRANSITION_SET.has(value);
}

function partialKeyFor(ctx: DispatchCtx, target: TargetState): string | undefined {
  if (ctx.browser.skipPartialRaster) return undefined;
  // Scope retained pixels to this target and its current document generation.
  return `${target.targetId}:${target.navigateGeneration}`;
}

/** The URL's tuple origin, or null when it has none (opaque or unparsable). */
export function initiatorOriginOf(url: string | undefined): string | null {
  if (!url) return null;
  try {
    const origin = new URL(url).origin;
    return origin === "null" ? null : origin;
  } catch {
    return null;
  }
}

const CREDENTIAL_HEADERS = new Set(["authorization", "cookie", "proxy-authorization"]);

/** Caller extra headers for a document fetch. Credentials the caller set for the page it
 *  drives stay with that origin: a page-started navigation elsewhere does not carry them. */
export function navigationExtraHeaders(
  extra: Record<string, string>,
  initiatorOrigin: string | null,
  url: string,
): Record<string, string> {
  if (initiatorOrigin === null || initiatorOrigin === initiatorOriginOf(url)) return extra;
  const kept: Record<string, string> = {};
  for (const [k, v] of Object.entries(extra)) {
    if (!CREDENTIAL_HEADERS.has(k.toLowerCase())) kept[k] = v;
  }
  return kept;
}

// A navigation a page starts names that page, cut down by the link's policy or the page's, and
// one the client starts names nobody. Left unset, the outbound filled in the target's own origin.
export function navigationReferrer(
  leaving: { url: string; referrerPolicy: string },
  initiatorOrigin: string | null,
  url: string,
): string {
  const from = navigationReferrerSource(leaving, initiatorOrigin);
  return from ? determineReferrer(from.source, url, from.policy) : "";
}

// The page a page-started navigation names and the policy that cuts it down, or null for one
// the client started; the redirect walk computes each hop's Referer from them again.
function navigationReferrerSource(
  leaving: { url: string; referrerPolicy: string },
  initiatorOrigin: string | null,
): { source: string; policy: string } | null {
  if (initiatorOrigin === null) return null;
  const source =
    initiatorOriginOf(leaving.url) === initiatorOrigin ? leaving.url : `${initiatorOrigin}/`;
  return { source, policy: leaving.referrerPolicy };
}

function getRendererManager(ctx: DispatchCtx, target?: TargetState): PageRendererManager {
  if (!ctx.browser.rendererManager) {
    ctx.browser.rendererManager = new PageRendererManager(
      ctx.env,
      ctx.ctx,
      ctx.connectionId,
      ctx.browser.attributionHeaders,
      ctx.browser.workerBudget,
      {
        width: target?.viewportWidth ?? DEFAULT_VIEWPORT_WIDTH,
        height: target?.viewportHeight ?? DEFAULT_VIEWPORT_HEIGHT,
      },
    );
  }
  return ctx.browser.rendererManager;
}

async function renderViaPageRenderer(
  ctx: DispatchCtx,
  target: TargetState,
  opts: {
    format: string;
    quality: number;
    omitBackground: boolean;
    sinceSeq?: number;
    clip?: { x: number; y: number; width: number; height: number };
    documentCrop?: boolean;
    partialKey?: string;
    encodedLimit?: number;
    images?: "raw" | "encoded";
  },
): Promise<
  | {
      bytes?: Uint8Array;
      unchanged?: boolean;
      seq: number;
      scrollX: number;
      scrollY: number;
    }
  | { failed: string; stage: "record" | "rasterize" }
> {
  const manager = getRendererManager(ctx, target);
  const ps = target.pageScript;
  if (!ps) {
    return { failed: "no PageScript loaded", stage: "record" };
  }
  const tracer = ctx.env.HOST_TRACER;
  const traced = !!tracer && tracer.getSpanContext() !== null;
  const res = await traceSpan(tracer, "render.frame", () =>
    manager.renderFrame(ps, { ...opts, traced }),
  );
  if (res.ok && res.unchanged === true) {
    return {
      unchanged: true,
      seq: res.seq,
      scrollX: res.scrollX,
      scrollY: res.scrollY,
    };
  }
  if (!res.ok || !res.bytes || res.bytes.length === 0) {
    const reason = res.error ?? "unknown render failure";
    console.warn("kitesurf: pageRenderer renderFrame failed:", reason);
    return {
      failed: reason,
      stage: res.stage === "record" ? "record" : "rasterize",
    };
  }
  return {
    bytes: res.bytes,
    seq: res.seq,
    scrollX: res.scrollX,
    scrollY: res.scrollY,
  };
}

type ScreenshotFormat = "png" | "jpeg" | "webp";

interface ScreenshotCapture {
  clip: { x: number; y: number; width: number; height: number } | null;
  fullDocument: boolean;
  width: number;
  height: number;
}

function readScreenshotClipRect(
  clip: Protocol.Page.Viewport | undefined,
): { x: number; y: number; width: number; height: number } | null {
  if (!clip) return null;
  const { x, y, width, height } = clip;
  return typeof x === "number" &&
    typeof y === "number" &&
    typeof width === "number" &&
    typeof height === "number"
    ? { x, y, width, height }
    : null;
}

// Rendering is in CSS pixels, so a clip scale only works when it cancels the emulated device
// pixel ratio. Playwright's `scale: "css"` sends exactly that (1 / deviceScaleFactor).
function assertSupportedClipScale(
  clip: Protocol.Page.Viewport | undefined,
  deviceScaleFactor: number,
): void {
  if (!clip || clip.scale === undefined || clip.scale === 1) return;
  if (clip.scale * (deviceScaleFactor || 1) === 1) return;
  throw new Error("Page.captureScreenshot failed: clip.scale other than 1 is not supported");
}

// A clip wins; otherwise a beyond-viewport capture spans the document, and the viewport is the
// fallback for both.
async function resolveScreenshotCapture(
  ctx: DispatchCtx,
  target: TargetState,
  params: Protocol.Page.CaptureScreenshotRequest | undefined,
): Promise<ScreenshotCapture> {
  const requestedClip = readScreenshotClipRect(params?.clip);
  const fullDocument = !requestedClip && params?.captureBeyondViewport === true;
  const metrics = fullDocument ? await sessionOf(ctx, target).callIfLive.layoutMetrics({}) : null;
  const clip =
    requestedClip ??
    (metrics ? { x: 0, y: 0, width: metrics.contentWidth, height: metrics.contentHeight } : null);
  return {
    clip,
    fullDocument,
    width: Math.ceil(clip?.width ?? target.viewportWidth ?? DEFAULT_VIEWPORT_WIDTH),
    height: Math.ceil(clip?.height ?? target.viewportHeight ?? DEFAULT_VIEWPORT_HEIGHT),
  };
}

// The drain can land resources that grow the document, so a full-document capture measures again.
async function remeasureAfterDrain(
  ctx: DispatchCtx,
  target: TargetState,
  params: Protocol.Page.CaptureScreenshotRequest | undefined,
  capture: ScreenshotCapture,
  format: ScreenshotFormat,
): Promise<ScreenshotCapture> {
  if (!capture.fullDocument) return capture;
  const remeasured = await resolveScreenshotCapture(ctx, target, params);
  if (!remeasured.clip) return capture;
  assertScreenshotRasterLimits(remeasured.width, remeasured.height, format);
  return remeasured;
}

function assertScreenshotRasterLimits(
  width: number,
  height: number,
  format: ScreenshotFormat,
): void {
  if (width > MAX_SCREENSHOT_DIMENSION || height > MAX_SCREENSHOT_DIMENSION) {
    throw new Error(
      `Page.captureScreenshot failed: requested ${width}x${height} px exceeds the 65535 px per-side raster limit; capture a smaller clip`,
    );
  }
  // Bounded for every format, not only WebP: the band walk is the cost, not the encoder.
  if (width * height > MAX_SCREENSHOT_PIXELS) {
    throw new Error(
      `Page.captureScreenshot failed: requested ${width}x${height} px exceeds the ${MAX_SCREENSHOT_PIXELS} px total raster limit; capture a smaller clip`,
    );
  }
  if (format !== "webp") return;
  if (
    width > MAX_WEBP_SCREENSHOT_DIMENSION ||
    height > MAX_WEBP_SCREENSHOT_DIMENSION ||
    width * height > MAX_WEBP_SCREENSHOT_PIXELS
  ) {
    throw new Error(
      `Page.captureScreenshot failed: requested ${width}x${height} px exceeds WebP limits of ${MAX_WEBP_SCREENSHOT_DIMENSION} px per side and ${MAX_WEBP_SCREENSHOT_PIXELS} px total; use png or jpeg`,
    );
  }
}

// For a reload as for a history navigation, and only when the entry's history.scrollRestoration is
// "auto". https://html.spec.whatwg.org/#restore-persisted-state
async function restoreHistoryScroll(target: TargetState): Promise<void> {
  const entry = target.navigationHistory[target.navigationHistoryIndex];
  if (!entry || !target.pageScript) return;
  const saved = target.navigationHistoryScroll.get(entry.id);
  if (!saved) return;
  // A document starts at the top, so a position there needs no call. One whose URL has a fragment
  // starts at that element instead.
  if (saved.x <= 0 && saved.y <= 0 && !entry.url.includes("#")) return;
  try {
    // A restored document can be just as busy as the one left behind; the restore is a
    // best-effort nicety and is bounded like the save.
    await withTimeout(
      target.pageScript.evaluate(
        `if (typeof history === "undefined" || history.scrollRestoration !== "manual") { window.scrollTo(${saved.x}, ${saved.y}); }`,
        {},
      ),
      NAVIGATE_DRAIN_TIMEOUT_MS,
      "restore history scroll",
    );
  } catch {}
}

// The page realm reports the distance, so it only selects an entry that already has the URL the
// caller checked, never one that another document left in the list.
function traverseNavigationHistory(target: TargetState, url: string, delta: unknown): void {
  if (typeof delta !== "number") return;
  const index = target.navigationHistoryIndex + delta;
  const dest = target.navigationHistory[index];
  const outgoing = target.navigationHistory[target.navigationHistoryIndex];
  if (dest?.url !== url || !outgoing || !sharesDocument(dest, outgoing)) return;
  outgoing.title = target.title;
  target.navigationHistoryIndex = index;
}

// The page answers false when it no longer has the entry where the engine expects it. A document
// that a navigation is replacing is not asked: its report of the move would be dropped.
async function traverseInDocument(
  ctx: DispatchCtx,
  target: TargetState,
  index: number,
): Promise<boolean> {
  const dest = target.navigationHistory[index];
  const current = target.navigationHistory[target.navigationHistoryIndex];
  if (!dest || !current || !sharesDocument(dest, current)) return false;
  if (target.pageScriptLoaderId !== target.loaderId) return false;
  const delta = index - target.navigationHistoryIndex;
  try {
    const reply = await withTimeout(
      sessionOf(ctx, target).callIfLive.traverseHistory({ delta, url: dest.url }),
      NAVIGATE_DRAIN_TIMEOUT_MS,
      "traverse history",
    );
    return reply?.moved === true;
  } catch {
    // The page reports the move before its listeners run, and those can outlast the bound:
    // loading the entry then would throw away the page they are rendering.
    return target.navigationHistory[target.navigationHistoryIndex] === dest;
  }
}

// A new document commits. Only now does the history move, so a navigation that fails or is
// replaced leaves it on the document that is still there.
export function recordNavigationHistory(
  target: TargetState,
  url: string,
  transitionType: string,
): void {
  target.leavingHistory ??= liveHistory(target);
  const pending = target.pendingHistoryEntry;
  target.pendingHistoryEntry = undefined;
  target.historyNavigation = undefined;
  const index =
    typeof pending === "number"
      ? target.navigationHistory.findIndex((entry) => entry.id === pending)
      : target.navigationHistoryIndex;
  const live = target.navigationHistory[index];
  if (live && (transitionType === "reload" || transitionType === "back_forward")) {
    target.navigationHistoryIndex = index;
    target.historyNavigation = transitionType;
    if (live.url === url) return;
    startDocument(target, live);
    live.url = url;
    live.userTypedURL = url;
    return;
  }
  if (live && pending === "replace") {
    startDocument(target, live);
    target.navigationHistory[index] = newHistoryEntry(target, url, transitionType);
    return;
  }
  addHistoryEntry(target, url, transitionType);
}

// For a frame of the page that went to another document. The page stays where it is, and so does
// its URL in the list.
function recordFrameStep(target: TargetState): void {
  const from = target.navigationHistory[target.navigationHistoryIndex];
  if (!from) return;
  addHistoryEntry(target, from.url, "manual_subframe");
  const added = target.navigationHistory[target.navigationHistoryIndex];
  if (added) shareEntry(added, from);
}

// What a frame may know of the tab's history: how many entries are around the current one. The
// step that its own navigation adds is recorded only once it has loaded, and its scripts see it.
function tabHistoryFor(target: TargetState, f: FrameState): { before: number; after: number } {
  const { navigationHistory, navigationHistoryIndex: index } = target;
  if (f.startedBy?.adds) {
    return { before: Math.min(index + 1, MAX_SESSION_HISTORY_ENTRIES - 1), after: 0 };
  }
  return { before: index, after: navigationHistory.length - 1 - index };
}

// A frame cannot ask when a script reads history.length, because nothing in an isolate can wait
// for another one. So each frame that has an isolate is told, and only when the number changes.
function tellFramesHistoryLength(target: TargetState): void {
  for (const f of target.frames.values()) {
    const { before, after } = tabHistoryFor(target, f);
    const length = before + 1 + after;
    if (!f.pageScript || f.historyLength === length) continue;
    f.historyLength = length;
    void stubQueryDom(f.pageScript, "setHistoryLength", { length }).catch(() => {});
  }
}

// For a pushState or a new fragment. Loading the entry later gives it back to its document, which
// only an entry marked as the document's own can do.
export function recordDocumentEntry(target: TargetState, url: string): void {
  const from = target.navigationHistory[target.navigationHistoryIndex];
  addHistoryEntry(target, url, "link");
  const added = target.navigationHistory[target.navigationHistoryIndex];
  if (from && added) joinDocument(added, from);
}

function newHistoryEntry(
  target: TargetState,
  url: string,
  transitionType: string,
): NavigationHistoryEntry {
  return {
    id: target.nextNavigationHistoryId++,
    url,
    userTypedURL: url,
    title: "",
    transitionType: isNavigationTransitionType(transitionType) ? transitionType : "other",
  };
}

function addHistoryEntry(target: TargetState, url: string, transitionType: string): void {
  const outgoing = target.navigationHistory[target.navigationHistoryIndex];
  if (outgoing) outgoing.title = target.title;

  if (target.navigationHistoryIndex < target.navigationHistory.length - 1) {
    for (let i = target.navigationHistoryIndex + 1; i < target.navigationHistory.length; i++) {
      target.navigationHistoryScroll.delete(target.navigationHistory[i]!.id);
    }
    target.navigationHistory.length = target.navigationHistoryIndex + 1;
  }
  target.navigationHistory.push(newHistoryEntry(target, url, transitionType));
  if (target.navigationHistory.length > MAX_SESSION_HISTORY_ENTRIES) {
    const oldest = target.navigationHistory.shift();
    if (oldest) target.navigationHistoryScroll.delete(oldest.id);
  }
  target.navigationHistoryIndex = target.navigationHistory.length - 1;
}

function clearPendingNavAbort(target: TargetState, navAbort: AbortController): void {
  if (target.pendingNavAbort === navAbort) target.pendingNavAbort = null;
}

function clearTimerIfSet(timer: ReturnType<typeof setTimeout> | null): void {
  if (timer !== null) clearTimeout(timer);
}

function returnScreenshotDomLease(
  target: TargetState,
  leased: DomHandle,
  epochAtLease: number,
): void {
  if (target.domEpoch === epochAtLease && target.dom === null) {
    target.dom = leased;
    return;
  }
  freeDetachedDom(leased, "[kitesurf-target]", {
    event: "screenshot_dom_free_failed",
    targetId: target.targetId,
    url: target.url,
  });
}

function finitePdfNumber(value: unknown): number | undefined {
  return typeof value === "number" && Number.isFinite(value) ? value : undefined;
}

// PageScript JSON crosses an isolate boundary; narrow it before applying PDF settings.
// Returns the layouts of the even and of the odd pages after the first one, if they differ.
function applyPdfPageBoxJson(
  json: string,
  preferCSSPageSize: boolean,
  layout: PdfPageLayout,
): PdfPageLayout[] {
  let parsed: unknown;
  try {
    parsed = JSON.parse(json);
  } catch {
    return [];
  }
  if (!isRecord(parsed)) return [];
  const boxes: unknown[] = Array.isArray(parsed.laterPages) ? parsed.laterPages : [];
  const later = boxes.map((box) => {
    const laterLayout = { ...layout };
    applyPdfPageBox(box, preferCSSPageSize, laterLayout);
    return laterLayout;
  });
  applyPdfPageBox(parsed, preferCSSPageSize, layout);
  return later;
}

function applyPdfPageBox(parsed: unknown, preferCSSPageSize: boolean, layout: PdfPageLayout): void {
  if (!isRecord(parsed) || Array.isArray(parsed)) return;

  const widthPt = finitePdfNumber(parsed.widthPt);
  const heightPt = finitePdfNumber(parsed.heightPt);
  const ptToCssPx = 96 / 72;
  if (
    preferCSSPageSize &&
    parsed.hasSize === true &&
    widthPt !== undefined &&
    widthPt !== 0 &&
    heightPt !== undefined &&
    heightPt !== 0
  ) {
    layout.width = Math.round(widthPt * ptToCssPx);
    layout.height = Math.round(heightPt * ptToCssPx);
    layout.cssPageSize = true;
  }
  if (parsed.hasMargin === true) {
    // A side that no page rule sets is null and keeps the margin of the request.
    const marginPx = (point: unknown, requested: number): number => {
      const value = finitePdfNumber(point);
      return value === undefined ? requested : Math.max(0, Math.round(value * ptToCssPx));
    };
    layout.marginTopPx = marginPx(parsed.marginTopPt, layout.marginTopPx);
    layout.marginRightPx = marginPx(parsed.marginRightPt, layout.marginRightPx);
    layout.marginBottomPx = marginPx(parsed.marginBottomPt, layout.marginBottomPx);
    layout.marginLeftPx = marginPx(parsed.marginLeftPt, layout.marginLeftPx);
  }
}

async function restorePdfState(
  target: TargetState,
  previousMedia: TargetState["emulatedMedia"],
  backgroundSuppressed: boolean,
): Promise<void> {
  if (backgroundSuppressed && target.pageScript) {
    try {
      await stubQueryDom(target.pageScript, "setSuppressBackgrounds", { enabled: false });
    } catch {}
  }
  if (previousMedia !== "print" && target.pageScript) {
    try {
      await stubQueryDom(target.pageScript, "setMediaType", {
        media: previousMedia,
        quiet: true,
      });
      target.emulatedMedia = previousMedia;
    } catch {}
  }
}

function consoleArgumentText(value: unknown): string {
  if (typeof value !== "object" || value === null) return String(value);
  const description = "description" in value ? value.description : undefined;
  if (typeof description === "string" && description) return description;
  const valueJson = "valueJson" in value ? value.valueJson : undefined;
  if (typeof valueJson === "string" && valueJson) {
    if (!valueJsonWithinLimit(valueJson)) return "[value exceeds size limit]";
    try {
      const parsed: unknown = JSON.parse(valueJson);
      return typeof parsed === "string" ? parsed : (JSON.stringify(parsed) ?? "");
    } catch {
      return valueJson;
    }
  }
  return JSON.stringify(value) ?? "";
}

function firstConsoleWarningOrError(entries: ConsoleEntry[] | undefined): string | null {
  for (const entry of entries ?? []) {
    if (entry.level !== "error" && entry.level !== "warning") continue;
    const args: unknown[] = Array.isArray(entry.args) ? entry.args : [];
    return args.map(consoleArgumentText).join(" ").slice(0, MAX_FIRST_ERROR_CHARS);
  }
  return null;
}

// Kitesurf has no pinch zoom and ignores deviceScaleFactor, so scale and zoom
// are 1 and the deprecated device-pixel fields equal the CSS ones.
function layoutMetricsResponse(
  m: QueryDomResult<"layoutMetrics">,
): Protocol.Page.GetLayoutMetricsResponse {
  const layoutViewport: Protocol.Page.LayoutViewport = {
    pageX: m.scrollX,
    pageY: m.scrollY,
    clientWidth: m.viewportWidth,
    clientHeight: m.viewportHeight,
  };
  const visualViewport: Protocol.Page.VisualViewport = {
    offsetX: 0,
    offsetY: 0,
    pageX: m.scrollX,
    pageY: m.scrollY,
    clientWidth: m.viewportWidth,
    clientHeight: m.viewportHeight,
    scale: 1,
    zoom: 1,
  };
  const contentSize: Protocol.DOM.Rect = {
    x: 0,
    y: 0,
    width: m.contentWidth,
    height: m.contentHeight,
  };
  return {
    layoutViewport,
    visualViewport,
    contentSize,
    cssLayoutViewport: { ...layoutViewport },
    cssVisualViewport: { ...visualViewport },
    cssContentSize: { ...contentSize },
  };
}

type InternalHistoryNavigateRequest = Omit<
  Extract<CdpRequest, { method: "Page.navigate" }>,
  "params"
> & {
  params: Omit<CdpParamsOf<"Page.navigate">, "transitionType"> & {
    transitionType: "back_forward";
  };
};

// The frame a session is attached to, if any. Unlike findOopifFrameBySession this does not require
// an installed page script: a session can attach before the isolate exists.
function frameOwningSession(
  ctx: { target: TargetState },
  sessionId: string | undefined,
): FrameState | null {
  if (!sessionId) return null;
  for (const f of ctx.target.frames.values()) {
    if (f.sessions.has(sessionId)) return f;
  }
  return null;
}

export const pageDomain = defineDomain("Page", {
  context: pageContext,
  methods: {
    "Page.enable": stub,
    "Page.disable": stub,
    "Page.setLifecycleEventsEnabled": stub,
    "Page.setInterceptFileChooserDialog": stub,

    "Page.getFrameTree": (ctx, req) => {
      // A session attached to a child frame answers with that frame's subtree. Returning the whole
      // page tree there is a shape Chrome never produces.
      const owner = frameOwningSession(ctx, req.sessionId);
      return { frameTree: buildFrameTree(ctx.target, owner ?? undefined) };
    },

    "Page.getResourceTree": ({ target }) => {
      return { frameTree: buildFrameResourceTree(target) };
    },

    "Page.getNavigationHistory": ({ target }) => {
      const live = target.navigationHistory[target.navigationHistoryIndex];
      if (live) live.title = target.title;
      return {
        currentIndex: target.navigationHistoryIndex,
        entries: target.navigationHistory.map((e) => ({ ...e })),
      };
    },

    "Page.getLayoutMetrics": async ({ ctx, target }) => {
      // Playwright reads visualViewport before every screenshot. Never spawn
      // an isolate for this read: a target with no document is about:blank,
      // whose content size is the viewport.
      const metrics = await sessionOf(ctx, target).callIfLive.layoutMetrics({});
      if (metrics) return layoutMetricsResponse(metrics);
      const width = target.viewportWidth ?? DEFAULT_VIEWPORT_WIDTH;
      const height = target.viewportHeight ?? DEFAULT_VIEWPORT_HEIGHT;
      return layoutMetricsResponse({
        viewportWidth: width,
        viewportHeight: height,
        scrollX: 0,
        scrollY: 0,
        contentWidth: width,
        contentHeight: height,
      });
    },

    "Page.navigateToHistoryEntry": async (page, req) => {
      const entryId: unknown = req.params?.entryId;
      if (typeof entryId !== "number") {
        throw new Error("Page.navigateToHistoryEntry: entryId (integer) is required");
      }
      await navigateToHistoryEntry(page, req, entryId);
      return {};
    },

    "Page.reload": async ({ ctx, target }, req) => {
      const params = req.params || {};
      if (typeof params.loaderId === "string" && params.loaderId !== target.loaderId) {
        throw new Error(
          "Page.reload: loaderId mismatch (target navigated since the loaderId was issued)",
        );
      }
      const reloadUrl = target.url || "about:blank";
      if (ctx.browser.cdpDebug) {
        console.log(
          `[kitesurf-nav] Page.reload received id=${req.id} ` +
            `sessionId=${JSON.stringify(req.sessionId)} url=${reloadUrl} ` +
            `gen=${target.navigateGeneration}`,
        );
      }
      const reloadReq: CdpRequestOf<"Page.navigate"> = {
        ...req,
        method: "Page.navigate",
        params: {
          url: reloadUrl,
          transitionType: "reload",
          _kitesurfInternal: true,
          ...(target.docReferrer ? { referrer: target.docReferrer } : {}),
        },
      };
      return await navigatePage({ ctx, target }, reloadReq);
    },

    "Page.navigate": navigatePage,

    "Page.addScriptToEvaluateOnNewDocument": ({ ctx }, req) => {
      const id = crypto.randomUUID();
      const source = typeof req.params?.source === "string" ? req.params.source : "";
      if (source) {
        // Session-scoped adds die with their page target; session-less adds apply to every
        // target, which is what a browser-level client asked for. A session on the browser
        // target has no page, so it stays browser-wide rather than writing a map that navigate
        // never reads.
        const owner = req.sessionId ? resolvePreNavScriptTarget(ctx, req.sessionId) : null;
        (owner ? owner.preNavScripts : ctx.browser.preNavScripts).set(id, source);
      }
      return { identifier: id };
    },

    "Page.removeScriptToEvaluateOnNewDocument": ({ ctx }, req) => {
      const id = typeof req.params?.identifier === "string" ? req.params.identifier : null;
      if (id) {
        if (req.sessionId) {
          resolvePreNavScriptTarget(ctx, req.sessionId)?.preNavScripts.delete(id);
        }
        ctx.browser.preNavScripts.delete(id);
      }
      return {};
    },

    "Page.createIsolatedWorld": ({ ctx }, req) => {
      const targetForIsoWorld = pickTarget(ctx, req.sessionId);
      const worldName = req.params?.worldName ?? "";
      const frameId = req.params?.frameId ?? targetForIsoWorld?.frameId ?? "";
      const existing = targetForIsoWorld?.isolatedWorlds?.find(
        (w) => w.name === worldName && w.frameId === frameId,
      );
      if (existing && existing.id > 0) {
        return { executionContextId: existing.id };
      }
      const id = ctx.browser.execContextSeq++;
      if (existing) {
        existing.id = id;
      } else if (targetForIsoWorld) {
        (targetForIsoWorld.isolatedWorlds ??= []).push({
          name: worldName,
          frameId,
          id,
        });
      }
      ctx.emit({
        method: "Runtime.executionContextCreated",
        params: {
          context: {
            id,
            origin: targetForIsoWorld ? originOf(targetForIsoWorld.url) : "",
            name: worldName,
            uniqueId: `cs-iso-${targetForIsoWorld?.targetId ?? "?"}-${id}`,
            auxData: {
              isDefault: false,
              type: "isolated",
              frameId,
            },
          },
        },
        sessionId: req.sessionId,
      });
      return { executionContextId: id };
    },

    "Page.setBypassCSP": stub,
    "Page.stopLoading": stub,
    "Page.bringToFront": stub,
    "Page.handleJavaScriptDialog": stub,

    "Page.setDocumentContent": async ({ ctx, target }, req) => {
      if (target.type !== "page") {
        return { error: "setDocumentContent requires a page target" };
      }
      const html = req.params?.html ?? "";
      const requestedUrl = target.url || "about:blank";
      const url = sanitizeBaseUrl(requestedUrl);
      target.url = url;
      target.html = html;
      target.fallbackHtmlReleased = false;
      releaseTargetDom(target);
      target.docCsp = null;
      target.docCspReportOnly = null;
      target.docCharset = null;
      target.docContentType = null;
      target.docDefaultStyle = null;
      target.crossOriginIsolated = false;
      // Scan every document, synthetic origin included: the scan is what puts its scripts
      // through the script gate and into the bundle.
      target.docScan = scanDocument(html);
      target.title = target.docScan.title;
      target.historyNavigation = undefined;
      ctx.browser.dedicatedWorkers.terminateTarget(target.targetId, "setDocumentContent");
      const {
        console: capturedConsole,
        cdpMutations,
        exceptions,
        sameDocumentNavigations,
      } = await pushNavigateToPageScript(ctx, target, html, url);
      teardownOopifStubs(target, "setDocumentContent", ctx);
      target.frames = new Map();
      target.frames.set(
        target.frameId,
        makeMainFrameState({
          frameId: target.frameId,
          loaderId: target.loaderId,
          url: target.url,
        }),
      );
      emitNavigationLifecycle(ctx, target, req.sessionId);
      replaySameDocumentNavigations(ctx, target, sameDocumentNavigations, url);
      emitExecutionContextCreated(ctx, target, req.sessionId);
      emitCapturedConsole(ctx, target, capturedConsole, req.sessionId);
      emitCapturedExceptions(ctx, target, exceptions, req.sessionId);
      emitMutations(ctx, target, cdpMutations);
      if (target.pageScript) {
        const pageScript = target.pageScript;
        // Consume the background load summary so mutations drained at load completion are
        // forwarded to CDP instead of dropped while the caller evaluates against the document.
        ctx.ctx.waitUntil(
          pageScript
            .awaitLoad()
            .then((summary) => {
              if (ctx.browser.wsClosing || target.pageScript !== pageScript) return;
              if (summary.console && summary.console.length > 0) {
                emitCapturedConsole(ctx, target, summary.console, req.sessionId);
              }
              if (summary.exceptions && summary.exceptions.length > 0) {
                emitCapturedExceptions(ctx, target, summary.exceptions, req.sessionId);
              }
              if (summary.cdpMutations && summary.cdpMutations.length > 0) {
                emitMutations(ctx, target, summary.cdpMutations);
              }
            })
            .catch(() => {}),
        );
        releaseTargetDom(target);
        releaseFallbackHtml(target);
      }
      return {};
    },

    "Page.captureScreenshot": async ({ ctx, target }, req) => {
      try {
        const reqFormat = req.params?.format;
        const format: ScreenshotFormat =
          reqFormat === "jpeg" ? "jpeg" : reqFormat === "webp" ? "webp" : "png";
        const reqQuality = req.params?.quality;
        const quality =
          typeof reqQuality === "number" && reqQuality >= 1 && reqQuality <= MAX_IMAGE_QUALITY
            ? reqQuality
            : DEFAULT_IMAGE_QUALITY;
        const omitBackground = req.params?.omitBackground === true;
        assertSupportedClipScale(req.params?.clip, target.deviceScaleFactor);
        let capture = await resolveScreenshotCapture(ctx, target, req.params);
        let clip = capture.clip;
        assertScreenshotRasterLimits(capture.width, capture.height, format);

        const pageUrl = target.url || "https://kitesurf.local/";
        let ps = target.pageScript;
        for (let attempt = 1; ps; attempt++) {
          const generation = target.navigateGeneration;
          const __drainStart = Date.now();
          let drainInfo: Record<string, unknown> | null = null;
          let __graceTimer: ReturnType<typeof setTimeout> | null = null;
          try {
            // A full-document capture drains unscoped: an unloaded image at the document bottom
            // starts at the measured height, outside any rect sized from it.
            const drain = stubQueryDom(ps, "awaitPendingResources", {
              timeoutMs: RENDER_DRAIN_TIMEOUT_MS,
              ...(capture.fullDocument
                ? {}
                : {
                    scope: clip
                      ? {
                          mode: "rect",
                          x: clip.x,
                          y: clip.y,
                          w: clip.width,
                          h: clip.height,
                        }
                      : { mode: "viewport" },
                  }),
            }).catch(() => null);
            const drainResult = await traceSpan(
              ctx.env.HOST_TRACER,
              "screenshot.drain_resources",
              () =>
                Promise.race([
                  drain,
                  new Promise((resolve) => {
                    __graceTimer = setTimeout(
                      () => resolve({ raced: true }),
                      RENDER_DRAIN_TIMEOUT_MS + RENDER_DRAIN_GRACE_MS,
                    );
                  }),
                ]),
            );
            drainInfo = isRecord(drainResult) && !Array.isArray(drainResult) ? drainResult : null;
          } catch {
          } finally {
            clearTimerIfSet(__graceTimer);
          }
          const __drainMs = Date.now() - __drainStart;
          await captureOopifFrames(
            ctx,
            target,
            __drainStart + RENDER_DRAIN_TIMEOUT_MS + RENDER_DRAIN_GRACE_MS - Date.now(),
          );
          capture = await remeasureAfterDrain(ctx, target, req.params, capture, format);
          clip = capture.clip;
          const __rpcStart = Date.now();
          const viaRenderer = await renderViaPageRenderer(ctx, target, {
            format,
            quality,
            omitBackground,
            ...(clip ? { clip } : {}),
            ...(clip && capture.fullDocument ? { documentCrop: true } : {}),
            encodedLimit: MAX_SCREENSHOT_ENCODED_BYTES,
            ...(ctx.browser.screencasts.has(target.targetId)
              ? {}
              : { partialKey: partialKeyFor(ctx, target) }),
          });
          const __rpcMs = Date.now() - __rpcStart;
          const __drainDetail =
            drainInfo &&
            (drainInfo.raced === true || drainInfo.timedOut === true || __drainMs > 2_000)
              ? ` drainDetail=${JSON.stringify(drainInfo)}`
              : "";
          if (ctx.browser.cdpDebug || __drainDetail !== "" || __drainMs + __rpcMs > 1_000) {
            console.log(
              `[screenshot] phases: drain=${__drainMs}ms render=${__rpcMs}ms url=${target.url ?? "?"}${__drainDetail}`,
            );
          }
          if ("failed" in viaRenderer) {
            // A navigation that started during the capture unloads this document; capture its
            // replacement, as Chrome captures whatever document is committed.
            const replaced = !!target.blankReady || target.navigateGeneration !== generation;
            if (replaced && attempt < SCREENSHOT_NAVIGATION_ATTEMPTS) {
              ps = await sessionOf(ctx, target).ready();
              capture = await resolveScreenshotCapture(ctx, target, req.params);
              clip = capture.clip;
              assertScreenshotRasterLimits(capture.width, capture.height, format);
              continue;
            }
            throw rendererFailure(viaRenderer.failed, capture.width, capture.height);
          }
          if (viaRenderer.bytes && viaRenderer.bytes.length > 0) {
            return { data: bytesToBase64(viaRenderer.bytes) };
          }
          throw new Error("Page.captureScreenshot failed: renderer returned no bytes");
        }

        let html: string | null = null;
        const leased = ensureTargetDom(target);
        if (leased) {
          const epochAtLease = target.domEpoch;
          target.dom = null;
          try {
            await inlineStylesheets(
              leased,
              pageUrl,
              ctx.browser.sandboxOutbound,
              ctx.connectionId,
              {
                cache: ctx.browser.styleCache,
                tracker: ctx.browser.networkEvents,
                loaderId: target.loaderId,
                frameId: target.frameId,
              },
            );
            html = leased.snapshotHTML(0);
          } finally {
            returnScreenshotDomLease(target, leased, epochAtLease);
          }
        }
        if (!html) {
          if (target.fallbackHtmlReleased) throw releasedFallbackError("Page.captureScreenshot");
          return { data: TINY_TRANSPARENT_PNG_B64 };
        }
        const width = target.viewportWidth ?? DEFAULT_VIEWPORT_WIDTH;
        const height = target.viewportHeight ?? DEFAULT_VIEWPORT_HEIGHT;
        const { renderHtmlToImage } = await import("../wasm.ts");
        const bytes = renderHtmlToImage(html, pageUrl, width, height, format, quality);
        if (bytes.length === 0) {
          return {
            data: TINY_TRANSPARENT_PNG_B64,
            error: "renderHtmlToImage returned empty",
          };
        }
        return { data: bytesToBase64(bytes) };
      } catch (err) {
        if (err instanceof Error && err.message.startsWith("Page.captureScreenshot failed:")) {
          throw err;
        }
        return {
          data: TINY_TRANSPARENT_PNG_B64,
          error: err instanceof Error ? err.message : String(err),
        };
      }
    },

    "Page.printToPDF": async ({ ctx, target }, req) => {
      try {
        const inchToPx = 96;
        const paperWidthIn =
          typeof req.params?.paperWidth === "number" && req.params.paperWidth > 0
            ? req.params.paperWidth
            : DEFAULT_PDF_PAPER_WIDTH_INCHES;
        const paperHeightIn =
          typeof req.params?.paperHeight === "number" && req.params.paperHeight > 0
            ? req.params.paperHeight
            : DEFAULT_PDF_PAPER_HEIGHT_INCHES;
        const landscape = req.params?.landscape === true;
        const preferCSSPageSize = req.params?.preferCSSPageSize === true;
        const omitBackground = req.params?.omitBackground === true;
        // Margins count in whole points, and the page is laid out in whole pixels.
        const readMarginIn = (v: unknown = DEFAULT_PDF_MARGIN_INCHES) =>
          typeof v === "number" && Number.isFinite(v) && v > 0
            ? Math.round((Math.floor(Math.min(v, MAX_PDF_MARGIN_INCHES) * 72) * inchToPx) / 72)
            : 0;
        const printBackground = req.params?.printBackground === true;
        const pdfLayout: PdfPageLayout = {
          width: Math.round(paperWidthIn * inchToPx),
          height: Math.round(paperHeightIn * inchToPx),
          cssPageSize: false,
          marginTopPx: readMarginIn(req.params?.marginTop),
          marginRightPx: readMarginIn(req.params?.marginRight),
          marginBottomPx: readMarginIn(req.params?.marginBottom),
          marginLeftPx: readMarginIn(req.params?.marginLeft),
        };

        if (!target.pageScript) {
          return {
            data: EMPTY_PDF_B64,
            error: "no PageScript for target (PDF requires live paint dom)",
          };
        }
        const pdfPs = target.pageScript;
        const prevMedia = target.emulatedMedia;
        if (prevMedia !== "print") {
          try {
            await stubQueryDom(pdfPs, "setMediaType", {
              media: "print",
              quiet: true,
            });
            target.emulatedMedia = "print";
          } catch {}
        }
        {
          let pdfGraceTimer: ReturnType<typeof setTimeout> | null = null;
          try {
            await traceSpan(ctx.env.HOST_TRACER, "pdf.drain_resources", () =>
              Promise.race([
                stubQueryDom(pdfPs, "awaitPendingResources", {
                  timeoutMs: RENDER_DRAIN_TIMEOUT_MS,
                  upgradeFonts: true,
                }).catch(() => null),
                new Promise((resolve) => {
                  pdfGraceTimer = setTimeout(
                    () => resolve(null),
                    RENDER_DRAIN_TIMEOUT_MS + RENDER_DRAIN_GRACE_MS,
                  );
                }),
              ]),
            );
          } catch {
          } finally {
            clearTimerIfSet(pdfGraceTimer);
          }
        }
        let laterLayouts: PdfPageLayout[] = [];
        // pageBoxJson flushes layout, so read it after the drain's font upgrade dirties it.
        try {
          const pbResp = await stubQueryDom(pdfPs, "pageBoxJson", {});
          if (pbResp?.ok && typeof pbResp.json === "string") {
            laterLayouts = applyPdfPageBoxJson(pbResp.json, preferCSSPageSize, pdfLayout);
          }
        } catch {}
        for (const layout of [pdfLayout, ...laterLayouts]) {
          if (!landscape || layout.cssPageSize) continue;
          const tmp = layout.width;
          layout.width = layout.height;
          layout.height = tmp;
        }
        const laterPages = laterLayouts.flatMap((layout) => [
          layout.width,
          layout.height,
          layout.marginTopPx,
          layout.marginRightPx,
          layout.marginBottomPx,
          layout.marginLeftPx,
        ]);
        let bgSuppressed = false;
        if (!printBackground) {
          try {
            const r = await stubQueryDom(pdfPs, "setSuppressBackgrounds", {
              enabled: true,
            });
            bgSuppressed = r?.ok === true;
          } catch {}
        }
        try {
          const manager = getRendererManager(ctx, target);
          const viaRenderer = await traceSpan(ctx.env.HOST_TRACER, "render.pdf", () =>
            manager.renderPdf(pdfPs, {
              paperWidth: pdfLayout.width,
              paperHeight: pdfLayout.height,
              omitBackground,
              marginTop: pdfLayout.marginTopPx,
              marginRight: pdfLayout.marginRightPx,
              marginBottom: pdfLayout.marginBottomPx,
              marginLeft: pdfLayout.marginLeftPx,
              ...(laterPages.length > 0 ? { laterPages } : {}),
            }),
          );
          if (viaRenderer.ok && viaRenderer.bytes && viaRenderer.bytes.length > 0) {
            return { data: bytesToBase64(viaRenderer.bytes) };
          }
          return {
            data: EMPTY_PDF_B64,
            error: viaRenderer.error ?? "pageRenderer returned no bytes",
          };
        } catch (err) {
          return {
            data: EMPTY_PDF_B64,
            error: err instanceof Error ? err.message : String(err),
          };
        } finally {
          await restorePdfState(target, prevMedia, bgSuppressed);
        }
      } catch (err) {
        return {
          data: EMPTY_PDF_B64,
          error: err instanceof Error ? err.message : String(err),
        };
      }
    },

    "Page.startScreencast": async ({ ctx, target }, req) => {
      const existing = ctx.browser.screencasts.get(target.targetId);
      const reqFormat = req.params?.format;
      const format: "png" | "jpeg" =
        reqFormat === "png" || reqFormat === "jpeg" ? reqFormat : "jpeg";
      const quality = clampInt(req.params?.quality, 1, MAX_IMAGE_QUALITY, DEFAULT_IMAGE_QUALITY);
      const { width: maxWidth, height: maxHeight } = clampViewport(
        clampInt(req.params?.maxWidth, MIN_SCREENCAST_DIMENSION, MAX_SIDE, DEFAULT_VIEWPORT_WIDTH),
        clampInt(
          req.params?.maxHeight,
          MIN_SCREENCAST_DIMENSION,
          MAX_SIDE,
          DEFAULT_VIEWPORT_HEIGHT,
        ),
      );
      const everyNthFrame = clampInt(
        req.params?.everyNthFrame,
        1,
        MAX_SCREENCAST_EVERY_NTH_FRAME,
        1,
      );
      const minFrameIntervalMs = clampInt(
        req.params?.minFrameIntervalMs,
        MIN_SCREENCAST_FRAME_INTERVAL_MS,
        MAX_SCREENCAST_FRAME_INTERVAL_MS,
        POLL_INTERVAL_MS,
      );
      // Drop-V8 pipelines two frames so the wire RTT hides behind the next render.
      const defaultMaxInFlight = ctx.env.KITESURF_DROP_V8 === "1" ? 2 : 1;
      const maxInFlight = clampInt(
        req.params?.maxFramesInFlight ?? req.params?.maxInFlight,
        1,
        MAX_SCREENCAST_FRAMES_IN_FLIGHT,
        defaultMaxInFlight,
      );
      const nextOwner = req.sessionId || undefined;
      const configurationVersion = ++target.screencastConfigurationVersion;
      const state: ScreencastState = existing ?? {
        format,
        quality,
        maxWidth,
        maxHeight,
        everyNthFrame,
        pollIntervalMs: minFrameIntervalMs,
        maxInFlight,
        wheelQueue: getWheelQueue(ctx.browser, target.targetId, nextOwner),
        ownerSessionId: nextOwner,
        configurationVersion,
        appliedConfigurationVersion: configurationVersion - 1,
        lastAckedSeq: 0,
        frameSeq: 0,
        lastRenderedMutationSeq: -1,
        pendingAckSessionId: null,
        pendingAckSetAt: 0,
        stopped: false,
        consecutiveRenderFailures: 0,
        lastRenderError: null,
        framesDropped: 0,
      };
      state.configurationVersion = configurationVersion;
      if (!existing) {
        ctx.browser.screencasts.set(target.targetId, state);
        ctx.ctx.waitUntil(screencastLoop(ctx, target, state));
      }

      let formerDrain: Promise<unknown> | null = null;
      if (existing && existing.ownerSessionId !== nextOwner) {
        const formerOwner = existing.ownerSessionId;
        const formerQueues = [...findWheelQueues(ctx.browser, target.targetId, formerOwner)];
        for (const formerQueue of formerQueues) {
          moveWheelQueue(ctx.browser, target.targetId, formerOwner, nextOwner, formerQueue);
        }
        const drains = formerQueues.map((formerQueue) =>
          formerQueue.stop().then(() => {
            removeWheelQueue(ctx.browser, target.targetId, nextOwner, formerQueue);
          }),
        );
        existing.ownerSessionId = nextOwner;
        existing.wheelQueue = getWheelQueue(ctx.browser, target.targetId, nextOwner);
        existing.lastAckedSeq = existing.frameSeq;
        existing.pendingAckSessionId = null;
        existing.pendingAckSetAt = 0;
        const drainBarrier = Promise.all(drains);
        setWheelHandoffDrain(ctx.browser, target.targetId, formerOwner, drainBarrier);
        formerDrain = drainBarrier;
      }

      const previousConfiguration = target.screencastConfigurationBarrier;
      let releaseConfiguration!: () => void;
      target.screencastConfigurationBarrier = new Promise<void>((resolve) => {
        releaseConfiguration = resolve;
      });
      await previousConfiguration;
      try {
        if (
          state.stopped ||
          ctx.browser.wsClosing ||
          ctx.browser.targets.get(target.targetId) !== target ||
          ctx.browser.screencasts.get(target.targetId) !== state
        )
          return {};
        if (target.screencastConfigurationVersion !== configurationVersion) {
          if (formerDrain) await formerDrain;
          return {};
        }

        const viewportChanged =
          target.viewportWidth !== maxWidth || target.viewportHeight !== maxHeight;
        target.viewportWidth = maxWidth;
        target.viewportHeight = maxHeight;
        if (target.pageScript && (viewportChanged || target.viewportMobile || target.blankReady)) {
          try {
            await stubQueryDom(target.pageScript, "setViewport", {
              width: maxWidth,
              height: maxHeight,
              mobile: target.viewportMobile,
            });
          } catch {}
        }
        if (formerDrain) await formerDrain;
        if (
          state.stopped ||
          ctx.browser.wsClosing ||
          ctx.browser.targets.get(target.targetId) !== target ||
          ctx.browser.screencasts.get(target.targetId) !== state ||
          target.screencastConfigurationVersion !== configurationVersion
        )
          return {};

        state.format = format;
        state.quality = quality;
        state.maxWidth = maxWidth;
        state.maxHeight = maxHeight;
        state.everyNthFrame = everyNthFrame;
        state.pollIntervalMs = minFrameIntervalMs;
        state.maxInFlight = maxInFlight;
        state.lastRenderedMutationSeq = -1;
        state.appliedConfigurationVersion = configurationVersion;
        state.wake?.();

        ctx.emit({
          method: "Page.screencastVisibilityChanged",
          params: { visible: true },
          sessionId: state.ownerSessionId,
        });
        return {};
      } finally {
        releaseConfiguration();
      }
    },

    "Page.stopScreencast": ({ ctx, target }, req) => {
      const state = ctx.browser.screencasts.get(target.targetId);
      if (state && state.ownerSessionId === (req.sessionId || undefined)) {
        state.stopped = true;
        state.wake?.();
        stopAndRemoveWheelQueue(
          ctx.browser,
          target.targetId,
          state.ownerSessionId,
          state.wheelQueue,
        );
        ctx.browser.screencasts.delete(target.targetId);
      }
      return {};
    },

    "Page.screencastFrameAck": ({ ctx, target }, req) => {
      const state = ctx.browser.screencasts.get(target.targetId);
      if (!state) return {};
      const rawAckId = req.params?.sessionId ?? -1;
      const ackId =
        typeof rawAckId === "number" && Number.isInteger(rawAckId)
          ? Math.min(rawAckId, state.frameSeq)
          : -1;
      target.screencastAckCount = (target.screencastAckCount ?? 0) + 1;
      if (target.screencastAckCount % 5 === 1) {
        console.log(
          `[kitesurf-screencast] ack #${target.screencastAckCount} ` +
            `ackId=${ackId} pendingAck=${state.pendingAckSessionId} ` +
            `frameSeq=${state.frameSeq}`,
        );
      }
      if (state.pendingAckSessionId !== null && ackId >= state.pendingAckSessionId) {
        state.pendingAckSessionId = null;
        state.pendingAckSetAt = 0;
      }
      if (ackId > state.lastAckedSeq) state.lastAckedSeq = ackId;
      state.wake?.();
      return {};
    },
  },
});

/** Runs a Page command for an embedder. A command Page does not define answers {}. */
export async function handlePage(ctx: DispatchCtx, req: CdpRequest): Promise<unknown> {
  const result = await pageDomain.run(ctx, req);
  return result === CDP_COMMAND_UNHANDLED ? {} : result;
}

interface PageContext {
  ctx: DispatchCtx;
  target: TargetState;
}

function pageContext(ctx: DispatchCtx, req: CdpRequest): PageContext {
  return { ctx, target: resolveTarget(ctx, req.sessionId) };
}

async function navigateToHistoryEntry(
  { ctx, target }: PageContext,
  req: Pick<CdpRequest, "id" | "sessionId">,
  entryId: number,
): Promise<void> {
  const indexOfEntry = () => {
    const index = target.navigationHistory.findIndex((e) => e.id === entryId);
    if (index < 0) throw new Error(`Page.navigateToHistoryEntry: no entry with id ${entryId}`);
    return index;
  };
  if (indexOfEntry() === target.navigationHistoryIndex) return;
  if (await traverseInDocument(ctx, target, indexOfEntry())) return;
  // Looked up again: the page can push while it answers, and a push at the limit shifts every
  // index or drops this entry.
  const dest = target.navigationHistory[indexOfEntry()]!;
  const navReq = {
    ...req,
    method: "Page.navigate",
    params: {
      url: dest.url,
      transitionType: "back_forward",
      _kitesurfInternal: true,
      _kitesurfHistoryEntry: entryId,
    },
  } satisfies InternalHistoryNavigateRequest;
  await navigatePage({ ctx, target }, navReq);
}

// A script's history.back() out of its document, in the tab's page or in a frame of it.
// `target` is the tab that script runs in, so it can move no other.
function traverseFromScript(ctx: DispatchCtx, target: TargetState, delta: unknown): void {
  if (typeof delta !== "number" || delta === 0) return;
  const entry = target.navigationHistory[target.navigationHistoryIndex + delta];
  if (!entry) return;
  const req = { id: -1, sessionId: targetSessionsNetwork(target, undefined)[0] };
  void settlePageNavigation(
    ctx,
    "script history",
    navigateToHistoryEntry({ ctx, target }, req, entry.id),
  );
}

// A navigation the page started. It takes the page's own target and never looks one up by
// session: a tab whose session is gone, or that has none, would then navigate the first tab.
export function navigateFromPage(
  ctx: DispatchCtx,
  target: TargetState,
  what: string,
  params: CdpParamsOf<"Page.navigate">,
  sessionId = targetSessionsNetwork(target, undefined)[0],
): Promise<void> {
  const req = {
    id: -1,
    method: "Page.navigate",
    params: { ...params, _kitesurfInternal: true },
    sessionId,
  } satisfies CdpRequestOf<"Page.navigate">;
  return settlePageNavigation(ctx, what, navigatePage({ ctx, target }, req));
}

// No request answers for it: a failure goes to the log, and the last network events have no
// reply to go out with.
async function settlePageNavigation(
  ctx: DispatchCtx,
  what: string,
  navigation: Promise<unknown>,
): Promise<void> {
  try {
    await navigation;
  } catch (err) {
    const message = err instanceof Error ? err.message : String(err);
    console.warn(`kitesurf: ${what} Page.navigate failed:`, message);
  } finally {
    ctx.browser.networkEvents.drain();
  }
}

// The Page.navigate handler. A history navigation and a reload call it directly; a history
// navigation's back_forward transition is Kitesurf's own, not a protocol TransitionType.
async function navigatePage(
  { ctx, target }: PageContext,
  req: CdpRequestOf<"Page.navigate"> | InternalHistoryNavigateRequest,
): Promise<Protocol.Page.NavigateResponse> {
  let url = req.params?.url ?? "about:blank";
  const ksParams = req.params;
  // target.url and its policy already name an earlier navigation's URL while it runs, and
  // still do after one that failed; the page that starts this one is the committed one.
  const committed = target.committedDocument ?? {
    url: target.url,
    referrerPolicy: target.docReferrerPolicy ?? null,
  };
  const leaving = {
    url: committed.url,
    referrerPolicy:
      parseReferrerPolicy(ksParams?._kitesurfReferrerPolicy) ||
      parseReferrerPolicy(committed.referrerPolicy),
  };
  const ksPostData =
    typeof ksParams?._kitesurfPostData === "string" ? ksParams._kitesurfPostData : null;
  const ksPostContentType =
    typeof ksParams?._kitesurfPostContentType === "string"
      ? ksParams._kitesurfPostContentType
      : "application/x-www-form-urlencoded";
  if (ctx.browser.cdpDebug) {
    console.log(
      `[kitesurf-nav] Page.navigate received id=${req.id} ` +
        `sessionId=${JSON.stringify(req.sessionId)} url=${url} ` +
        `prevTargetUrl=${JSON.stringify(target.url)} ` +
        `gen=${target.navigateGeneration}`,
    );
  }
  if (url !== "about:blank" && url !== "") {
    try {
      new URL(url);
    } catch {
      throw new Error("Cannot navigate to invalid URL");
    }
  }
  // Before this navigation takes over the target: a reopened document's lifecycle it may
  // replay belongs to the loader the old document still has.
  if (/^https?:/i.test(url)) await drainBeforeNavigate(ctx, target);
  // The tab can close while its page answers. Nothing would retire a document loaded into it.
  // Page.closeTarget aborts what it finds pending, and this navigation is not pending yet.
  if (ctx.browser.targets.get(target.targetId) !== target) {
    return navigateReply(target.frameId, target.loaderId, "net::ERR_ABORTED");
  }
  const traversal = req.params?.transitionType === "back_forward";
  target.pendingHistoryEntry =
    ksParams?._kitesurfInternal === true ? ksParams._kitesurfHistoryEntry : undefined;
  // Abort the previous signal so its redirect walk and egress request can stop.
  target.pendingNavAbort?.abort();
  const navAbort = new AbortController();
  target.pendingNavAbort = navAbort;
  // An input-started navigation announced its loader in Page.frameStartedNavigating.
  target.loaderId =
    ksParams?._kitesurfInternal === true && typeof ksParams._kitesurfLoaderId === "string"
      ? ksParams._kitesurfLoaderId
      : makeTargetId();
  const loaderId = target.loaderId;

  try {
    const parsedNavUrl = new URL(url);
    target.refetchOnPushState = parsedNavUrl.searchParams.get("ks_refetch_on_pushstate") === "1";
    if (parsedNavUrl.searchParams.has("ks_refetch_on_pushstate")) {
      parsedNavUrl.searchParams.delete("ks_refetch_on_pushstate");
      url = parsedNavUrl.toString();
    }
    if (
      ksParams?._kitesurfInternal !== true &&
      applyTtyNavParams(parsedNavUrl.searchParams, ctx.browser)
    ) {
      url = parsedNavUrl.toString();
    }
  } catch {}
  target.url = url;
  target.title = "";
  target.html = "";
  target.fallbackHtmlReleased = false;
  releaseTargetDom(target);
  target.docScan = null;
  target.docCsp = null;
  target.docCspReportOnly = null;
  target.docReferrerPolicy = null;
  target.docReferrer = null;
  target.docCharset = null;
  target.docContentType = null;
  target.docDefaultStyle = null;
  target.crossOriginIsolated = false;
  teardownOopifStubs(target, "parent navigate", ctx);
  ctx.browser.dedicatedWorkers.terminateTarget(target.targetId, "parent navigate");
  target.frames = new Map();
  target.frames.set(target.frameId, makeMainFrameState({ frameId: target.frameId, loaderId, url }));

  ctx.browser.networkEvents.setTargetAttribution(
    target.frameId,
    loaderId,
    targetSessionsNetwork(target, req.sessionId),
  );
  ctx.browser.networkEvents.dropStaleLoaderBodies(target.frameId);

  if (url === "about:blank" || url === "") {
    const html = "<html><head></head><body></body></html>";
    target.html = html;
    target.fallbackHtmlReleased = false;
    const blitzUrl = sanitizeBaseUrl(url);
    try {
      target.dom = createDom(html, blitzUrl, true);
    } catch (e) {
      const msg = e instanceof Error ? e.message : String(e);
      console.warn("kitesurf: navigate(about:blank) createDom trap:", msg);
      target.dom = null;
      return navigateReply(target.frameId, loaderId, `navigate: wasm trap during parse: ${msg}`);
    }
    recordNavigationHistory(target, url, req.params?.transitionType ?? "typed");
    // Page script treats an empty source as the unparsed blank document, which keeps
    // about:blank in CSS1Compat; the synthetic HTML above is only the fallback/layout tree.
    const {
      console: capturedConsole,
      cdpMutations,
      exceptions,
      sameDocumentNavigations,
    } = await pushNavigateToPageScript(ctx, target, "", blitzUrl);
    emitNavigationLifecycle(ctx, target, req.sessionId);
    replaySameDocumentNavigations(ctx, target, sameDocumentNavigations, blitzUrl);
    emitExecutionContextCreated(ctx, target, req.sessionId);
    emitCapturedConsole(ctx, target, capturedConsole, req.sessionId);
    emitCapturedExceptions(ctx, target, exceptions, req.sessionId);
    emitMutations(ctx, target, cdpMutations);
    clearPendingNavAbort(target, navAbort);
    return navigateReply(target.frameId, loaderId);
  }

  if (traversal) emitHistoryNavigationStarted(ctx, target, url, req.sessionId);
  emitFrameStartedLoading(ctx, target, mainFrame(target), req.sessionId);

  let earlyStylesheetPrefetch: EarlyStylesheetPrefetch | null = null;
  let earlyHoldKey: string | null = null;
  const abortEarlyPrefetch = (): void => {
    earlyStylesheetPrefetch?.cancel();
    earlyStylesheetPrefetch = null;
    if (earlyHoldKey !== null) {
      getTracker(ctx.connectionId)?.discardHeld(earlyHoldKey);
      earlyHoldKey = null;
    }
  };

  try {
    const reqHeaders: Record<string, string> = {
      "user-agent":
        "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/145.0.0.0 Safari/537.36",
      accept: "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
    };
    // A page-started navigation carries the initiating document's origin,
    // so SameSite=Strict is withheld on a cross-site top-level navigation
    // just as it is in a browser. CDP-started navigations have no
    // initiator and keep the existing same-site behavior.
    const ksInitiatorOrigin =
      typeof ksParams?._kitesurfInitiatorOrigin === "string"
        ? ksParams._kitesurfInitiatorOrigin
        : null;
    const navExtraHeaders = {
      ...navigationExtraHeaders(effectiveExtraHeaders(target), ksInitiatorOrigin, url),
    };
    if (ksInitiatorOrigin !== null) {
      const originKeys = Object.keys(navExtraHeaders).filter((k) => k.toLowerCase() === "origin");
      for (const key of originKeys) delete navExtraHeaders[key];
    }
    const cookieHeader = jarForTarget(ctx, target).cookieHeaderForUrl(
      url,
      ksInitiatorOrigin !== null
        ? {
            initiatorOrigin: ksInitiatorOrigin === "null" ? null : ksInitiatorOrigin,
            topLevel: true,
            method: ksPostData !== null ? "POST" : "GET",
          }
        : undefined,
    );
    if (cookieHeader) reqHeaders.cookie = cookieHeader;

    const startedBy =
      ksParams?._kitesurfInternal === true ? ksParams._kitesurfStartedBy : undefined;
    Object.assign(reqHeaders, navigationFetchMetadata(startedBy, ksInitiatorOrigin, url));
    const navReferrer: unknown = req.params?.referrer;
    const referrerSource =
      typeof navReferrer === "string" && navReferrer
        ? null
        : navigationReferrerSource(leaving, ksInitiatorOrigin);
    if (typeof navReferrer === "string" && navReferrer) {
      reqHeaders.referer = navReferrer;
    } else {
      const referer = navigationReferrer(leaving, ksInitiatorOrigin, url);
      if (referer) reqHeaders.referer = referer;
    }

    for (const [k, v] of Object.entries(navExtraHeaders)) {
      reqHeaders[k] = v;
    }
    const sentReferer =
      Object.entries(reqHeaders).find(([k]) => k.toLowerCase() === "referer")?.[1] ?? null;
    target.docReferrer = sentReferer;

    if (ksPostData !== null) {
      reqHeaders["content-type"] = ksPostContentType;
      if (ksInitiatorOrigin !== null) reqHeaders.origin = ksInitiatorOrigin;
    }
    const requestId = ctx.browser.networkEvents.beginRequest({
      url,
      method: ksPostData !== null ? "POST" : "GET",
      headers: reqHeaders,
      type: "Document",
      initiator: { type: "other" },
      loaderId,
      frameId: target.frameId,
      requestId: loaderId,
    });
    // Flush requestWillBeSent before egress can complete the document request.
    ctx.browser.networkEvents.drain();

    let docPageOrigin = "";
    if (ksInitiatorOrigin === null) {
      try {
        docPageOrigin = new URL(url).origin;
      } catch {}
    } else if (ksInitiatorOrigin !== "null") {
      docPageOrigin = ksInitiatorOrigin;
    }
    const docProps: CallerOutboundProps = {
      pageOrigin: docPageOrigin,
      // A navigation the page started names its initiating document; one the CDP client
      // started has none, so Private Network Access leaves it alone. An opaque initiator
      // ("null") still reaches privateNetworkRefusal, which treats it as public.
      privateNetworkInitiator: ksInitiatorOrigin === null ? undefined : ksInitiatorOrigin,
      mainFrameId: target.frameId,
      mainLoaderId: target.loaderId,
      interceptConnectionId: ctx.connectionId,
      cookieKey: cookieKeyFor(ctx.connectionId, target.browserContextId),
      allowDocumentBypass: true,
      skipRequestBlocker: true,
      topLevelDocument: true,
      walksOwnRedirects: true,
      extraHeaders: navExtraHeaders,
    };
    const docOutbound = ctx.browser.sandboxOutbound.parent(docProps);
    let resp: Response;
    const abortP = new Promise<never>((_, rej) => {
      navAbort.signal.addEventListener("abort", () =>
        rej(new DOMException("navigation replaced", "AbortError")),
      );
    });
    abortP.catch(() => {});
    let currentUrl = url;
    const initialSite = schemefulSite(url);
    const initiatorSite = ksInitiatorOrigin === null ? null : schemefulSite(ksInitiatorOrigin);
    let chainLeftSite =
      ksInitiatorOrigin !== null &&
      (initiatorSite === null || initialSite === null || initiatorSite !== initialSite);
    let hopBody: Uint8Array | undefined;
    if (ksPostData !== null) {
      hopBody = new Uint8Array(ksPostData.length);
      for (let i = 0; i < ksPostData.length; i++) {
        hopBody[i] = ksPostData.charCodeAt(i) & 0xff;
      }
    }
    try {
      const walk = await walkRedirects({
        url,
        method: ksPostData !== null ? "POST" : "GET",
        body: hopBody,
        signal: navAbort.signal,
        headers: {
          ...reqHeaders,
          "x-kitesurf-resource-type": "Document",
          "x-kitesurf-initiator": "parser",
          "x-kitesurf-allow-cross-origin": "1",
          "x-kitesurf-page-origin": docPageOrigin,
          "x-kitesurf-network-id": loaderId,
          ...(sentReferer === null ? { "x-kitesurf-referrer": "no-referrer" } : {}),
        },
        taintOriginFrom: ksPostData !== null ? (ksInitiatorOrigin ?? undefined) : undefined,
        ...(referrerSource ? { referrer: referrerSource } : {}),
        ...(ksInitiatorOrigin !== null ? { initiatorOrigin: ksInitiatorOrigin } : {}),
        cookieHeaderFor: (hopUrl, method) =>
          jarForTarget(ctx, target).cookieHeaderForUrl(
            hopUrl,
            chainLeftSite ? { initiatorOrigin: null, topLevel: true, method } : undefined,
          ),
        onSetCookie: (hopUrl, hopResp) => {
          for (const sc of readSetCookieHeaders(hopResp)) {
            jarForTarget(ctx, target).setFromHeader(hopUrl, sc);
          }
        },
        onRedirect: (hop) => {
          if (!chainLeftSite) {
            const from = schemefulSite(hop.fromUrl);
            const to = schemefulSite(hop.newUrl);
            if (from === null || to === null || from !== to) {
              chainLeftSite = true;
            }
          }
          ctx.browser.networkEvents.redirectRequest(requestId, {
            newUrl: hop.newUrl,
            method: hop.method,
            headers: withoutPlumbingHeaders(hop.headers),
            status: hop.status,
            statusText: hop.statusText,
            responseHeaders: headersToRecord(hop.responseHeaders),
            loaderId,
            frameId: target.frameId,
            type: "Document",
          });
        },
        fetchHop: (hopReq) => {
          const fetchP = traceSpan(
            ctx.env.HOST_TRACER,
            "navigate.fetch_document",
            () => docOutbound.fetch(hopReq),
            { url: redactUrl(hopReq.url) },
          );
          fetchP.catch(() => {});
          return Promise.race([fetchP, abortP]);
        },
      });
      if (!walk.ok) {
        ctx.browser.networkEvents.failRequest(requestId, "net::ERR_TOO_MANY_REDIRECTS");
        return navigateReply(target.frameId, loaderId, "net::ERR_TOO_MANY_REDIRECTS");
      }
      resp = walk.response;
      currentUrl = walk.finalUrl;
      // A cross-origin hop cuts the Referer down to its origin, so the
      // terminal hop's value replaces the one the first request sent.
      target.docReferrer = walk.referrer || null;
    } catch (fetchErr) {
      const errorText = navErrorText(fetchErr, navAbort.signal.aborted);
      ctx.browser.networkEvents.failRequest(
        requestId,
        errorText ?? (fetchErr instanceof Error ? fetchErr.message : String(fetchErr)),
      );
      if (errorText) {
        return navigateReply(target.frameId, loaderId, errorText);
      }
      throw fetchErr;
    }
    const docKind = documentKind(resp.headers);
    if (resp.status === 204 || resp.status === 205 || docKind === "blocked") {
      void resp.body?.cancel().catch(() => {});
      ctx.browser.networkEvents.completeRequest(requestId, {
        url: currentUrl,
        status: resp.status,
        statusText: resp.statusText,
        headers: headersToRecord(resp.headers),
        mimeType: (resp.headers.get("content-type")?.split(";")[0] ?? "").trim() || "text/html",
        bodyLength: 0,
        errorText: "net::ERR_ABORTED",
      });
      ctx.browser.networkEvents.drain();
      clearPendingNavAbort(target, navAbort);
      return navigateReply(target.frameId, loaderId, "net::ERR_ABORTED");
    }
    const finalUrl = currentUrl;
    target.url = finalUrl;
    target.docReferrerPolicy = resp.headers.get("referrer-policy");
    target.docCsp = resp.headers.get("content-security-policy");
    target.docCspReportOnly = resp.headers.get("content-security-policy-report-only");
    target.docDefaultStyle = docKind === "html" ? resp.headers.get("default-style") : null;
    target.crossOriginIsolated = crossOriginIsolatedFromHeaders(resp.headers);
    recordNavigationHistory(target, finalUrl, req.params?.transitionType ?? "typed");

    const setCookies = readSetCookieHeaders(resp);
    for (const sc of setCookies) {
      jarForTarget(ctx, target).setFromHeader(finalUrl, sc);
    }

    const ct = resp.headers.get("content-type") ?? "text/html";
    let pageHtml: string;
    let pageUtf8: Uint8Array | undefined;
    let networkBody: { body: string; length: number } | null = null;
    if (docKind === "html") {
      const headerCsp = target.docCsp ? [target.docCsp] : [];
      if (!cspMayRestrictStyles(headerCsp)) {
        earlyHoldKey = `early-stylesheet-${target.loaderId}`;
        getTracker(ctx.connectionId)?.beginHold(earlyHoldKey);
        earlyStylesheetPrefetch = createEarlyStylesheetPrefetch({
          pageUrl: finalUrl,
          pageOrigin: pageScriptOriginOf(finalUrl),
          connectionId: ctx.connectionId,
          mainFrameId: target.frameId,
          mainLoaderId: target.loaderId,
          extraHeaders: effectiveExtraHeaders(target),
          cookieKey: cookieKeyFor(ctx.connectionId, target.browserContextId),
          referrerPolicy: target.docReferrerPolicy ?? undefined,
          cspHeaders: headerCsp,
          sandboxOutbound: ctx.browser.sandboxOutbound,
          networkHoldKey: earlyHoldKey,
        });
      }
      let earlyLinkScanner: LinkTagScanner | null = null;
      let earlyTextDecoder: TextDecoder | null = null;
      const earlyScanner = (): LinkTagScanner => {
        if (earlyLinkScanner) return earlyLinkScanner;
        const collector = new LinkPrefetchCollector(finalUrl, (link) => {
          earlyStylesheetPrefetch?.addLinks([link]);
        });
        const scanner: LinkTagScanner = new LinkTagScanner(
          (attrs) => collector.visit(attrs),
          () => {
            scanner.stop();
            return false;
          },
          (href) => collector.setBase(documentBaseUrl(finalUrl, href)),
        );
        earlyLinkScanner = scanner;
        return scanner;
      };
      const earlyScan = new EarlyDocumentScan(ct, (chunk) => {
        if (!earlyStylesheetPrefetch || earlyLinkScanner?.isStopped) return;
        earlyTextDecoder ??= new TextDecoder("utf-8");
        const text = earlyTextDecoder.decode(chunk, { stream: true });
        if (text.length > 0) earlyScanner().push(text);
      });
      let read: CappedBody;
      try {
        read = await traceSpan(ctx.env.HOST_TRACER, "navigate.read_document_body", () =>
          readCappedBytes(
            resp,
            MAX_DOCUMENT_BYTES,
            ctx.connectionId,
            undefined,
            undefined,
            (chunk) => earlyScan.push(chunk),
          ),
        );
      } catch (err) {
        earlyScan.cancel();
        abortEarlyPrefetch();
        throw err;
      }
      if (!read.ok) {
        earlyScan.cancel();
        abortEarlyPrefetch();
        const errorText = cappedErrorText(read.failure);
        ctx.browser.networkEvents.failRequest(requestId, errorText);
        clearPendingNavAbort(target, navAbort);
        return navigateReply(target.frameId, loaderId, errorText);
      }
      const buf = read.bytes;
      let decoded: ReturnType<typeof decodeHtmlBytes>;
      try {
        decoded = decodeHtmlBytes(buf, ct);
      } catch (err) {
        earlyScan.cancel();
        abortEarlyPrefetch();
        throw err;
      }
      let html = decoded.html;
      target.docCharset = decoded.charset;
      target.docContentType = ct;
      let xhtmlPrologAdded = false;
      if (ct.includes("application/xhtml")) {
        const sniffHead = html.replace(/^\uFEFF?\s*/, "");
        if (needsXhtmlXmlProlog(sniffHead)) {
          html = '<?xml version="1.0" encoding="UTF-8"?>\n' + sniffHead;
          xhtmlPrologAdded = true;
        }
      }
      target.html = html;
      target.fallbackHtmlReleased = false;
      releaseTargetDom(target);
      // Scan UTF-8 bytes directly to skip TextEncoder re-encoding, using the bytes decodeHtmlBytes
      // kept after its BOM stripping. When the buffer is owned whole, reuse the same bytes as the
      // HTML parse input so PageScript also skips TextEncoder and can still detach it.
      const scanInput =
        decoded.charset === "utf-8" && !xhtmlPrologAdded && decoded.utf8Bytes !== undefined
          ? decoded.utf8Bytes
          : html;
      let earlyDocScan: DocScan | null = null;
      if (
        earlyScan.isScanning &&
        decoded.charset === "utf-8" &&
        decoded.utf8Bytes === buf &&
        !xhtmlPrologAdded
      ) {
        try {
          earlyDocScan = traceSpan(
            ctx.env.HOST_TRACER,
            "navigate.scan_document",
            () => earlyScan.finish(),
            { bytes: html.length },
          );
        } catch (err) {
          earlyScan.cancel();
          throw err;
        }
      } else {
        earlyScan.cancel();
      }
      target.docScan =
        earlyDocScan ??
        traceSpan(ctx.env.HOST_TRACER, "navigate.scan_document", () => scanDocument(scanInput), {
          bytes: html.length,
        });
      target.title = target.docScan.title;
      pageHtml = html;
      if (
        scanInput instanceof Uint8Array &&
        scanInput === buf &&
        scanInput.byteOffset === 0 &&
        scanInput.byteLength === scanInput.buffer.byteLength
      ) {
        pageUtf8 = scanInput;
      }
    } else {
      const read = await readCappedBytes(resp, MAX_DOCUMENT_BYTES, ctx.connectionId);
      if (!read.ok) {
        const errorText = cappedErrorText(read.failure);
        ctx.browser.networkEvents.failRequest(requestId, errorText);
        clearPendingNavAbort(target, navAbort);
        return navigateReply(target.frameId, loaderId, errorText);
      }
      let wrapper: string;
      if (docKind === "image") {
        const base64 = bytesToBase64(read.bytes);
        wrapper = imageDocumentHtml(read.bytes, base64, ct, finalUrl);
        networkBody = { body: base64, length: read.bytes.byteLength };
      } else {
        const text = new TextDecoder().decode(read.bytes);
        wrapper =
          docKind === "json"
            ? jsonViewerHtml(text, finalUrl)
            : docKind === "svg"
              ? svgDocumentHtml(text, {
                  width: target.viewportWidth ?? DEFAULT_VIEWPORT_WIDTH,
                  height: target.viewportHeight ?? DEFAULT_VIEWPORT_HEIGHT,
                })
              : `<html><head></head><body><pre>${escapeHtml(text)}</pre></body></html>`;
      }
      releaseTargetDom(target);
      target.docScan = scanDocument(wrapper);
      target.html = wrapper;
      target.fallbackHtmlReleased = false;
      pageHtml = wrapper;
    }

    ctx.browser.networkEvents.completeRequest(requestId, {
      url: finalUrl,
      status: resp.status,
      statusText: resp.statusText,
      headers: headersToRecord(resp.headers),
      mimeType: (ct.split(";")[0] ?? "").trim() || "text/html",
      bodyLength: networkBody?.length ?? pageHtml.length,
      body: networkBody?.body ?? pageHtml,
      bodyBase64Encoded: networkBody !== null,
    });
    // Drain Network completion before Page.frameNavigated for the main frame.
    ctx.browser.networkEvents.drain();
    // The tab can close as the last bytes arrive, too late for its abort to fail the read. The
    // frames found from here on would each start an isolate.
    if (!isOpen(ctx, target)) {
      abortEarlyPrefetch();
      return navigateReply(target.frameId, loaderId, "net::ERR_ABORTED");
    }

    {
      const mf = mainFrame(target);
      mf.url = finalUrl;
      mf.securityOrigin = originOf(finalUrl);
    }
    emitFrameNavigated(ctx, target, mainFrame(target), req.sessionId);
    if (earlyHoldKey !== null) {
      getTracker(ctx.connectionId)?.releaseHeld(earlyHoldKey);
      earlyHoldKey = null;
    }

    // One admission owner for every child frame and child DOM this navigation retains,
    // shared by discovery and every load branch.
    const childBudget = newChildFrameBudget();
    rebuildFrameTreeChildren(target, childBudget);
    const childFrames = [...target.frames.values()].filter(
      (frame) => frame.parentFrameId !== null && frame.lifecycle === "init",
    );
    emitChildFrameAttachAndStart(
      ctx,
      target.frames,
      childFrames,
      targetSessions(target, req.sessionId),
      target.crossOriginIsolated === true,
    );
    resetPrespawnBudget(target);
    for (const f of target.frames.values()) {
      if (f.parentFrameId === null) continue;
      if (f.lifecycle !== "init") continue;
      // An opaque child is served by its isolate, whose fetch the prespawn overlaps. A srcdoc
      // child has no isolate to prespawn.
      const prespawnable =
        (f.isCrossOrigin || childFrameIsOpaque(f)) && /^(https?|data):/i.test(f.url);
      if (prespawnable || f.url === "about:blank" || f.url === "") {
        f.readyState = "complete";
        f.pendingLoad = Promise.resolve();
        prespawnOopifFrame(ctx, target, f);
        continue;
      }
      f.pendingLoad = loadChildFrame(ctx, target, f, req.sessionId, 1, new Set(), childBudget);
    }

    const armedIframeGate = navigateOwesIframeInstalls(target);
    const {
      console: capturedConsole,
      cdpMutations,
      exceptions,
      sameDocumentNavigations,
    } = await pushNavigateToPageScript(
      ctx,
      target,
      pageHtml,
      finalUrl,
      armedIframeGate,
      pageUtf8,
      earlyStylesheetPrefetch,
    );
    earlyStylesheetPrefetch = null;
    if (!isOpen(ctx, target)) return navigateReply(target.frameId, loaderId, "net::ERR_ABORTED");
    replaySameDocumentNavigations(ctx, target, sameDocumentNavigations, finalUrl);
    if (target.pageScript) {
      releaseTargetDom(target);
      releaseFallbackHtml(target);
    }
    await backfillIframeOwnerNodeIds(target);
    emitFrameDclComplete(ctx, target, mainFrame(target), req.sessionId);
    scheduleLoadCompleteEmit(ctx, target, req.sessionId, armedIframeGate);
    emitExecutionContextCreated(ctx, target, req.sessionId);
    // Reset the DOM domain before delivering mutations from the new generation.
    emitDocumentUpdated(ctx, target, req.sessionId);
    emitCapturedConsole(ctx, target, capturedConsole, req.sessionId);
    emitCapturedExceptions(ctx, target, exceptions, req.sessionId);
    emitMutations(ctx, target, cdpMutations);
    if (target.pendingNavAbort === navAbort) target.pendingNavAbort = null;
    if (target.historyNavigation) await restoreHistoryScroll(target);
    return navigateReply(target.frameId, loaderId);
  } catch (err) {
    abortEarlyPrefetch();
    const errorText = err instanceof Error ? err.message : String(err);
    return navigateReply(target.frameId, loaderId, errorText);
  }
}

const TINY_TRANSPARENT_PNG_B64 =
  "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNgAAIAAAUAAen63NgAAAAASUVORK5CYII=";

const EMPTY_PDF_B64 =
  "JVBERi0xLjQKMSAwIG9iago8PC9UeXBlIC9DYXRhbG9nIC9QYWdlcyAyIDAgUj4+CmVuZG9iagoyIDAgb2JqCjw8L1R5cGUgL1BhZ2VzIC9LaWRzIFszIDAgUl0gL0NvdW50IDE+PgplbmRvYmoKMyAwIG9iago8PC9UeXBlIC9QYWdlIC9QYXJlbnQgMiAwIFIgL01lZGlhQm94IFswIDAgNjEyIDc5Ml0gL1Jlc291cmNlcyA8PD4+IC9Db250ZW50cyA0IDAgUj4+CmVuZG9iago0IDAgb2JqCjw8L0xlbmd0aCAwPj4Kc3RyZWFtCgplbmRzdHJlYW0KZW5kb2JqCnhyZWYKMCA1CjAwMDAwMDAwMDAgNjU1MzUgZgowMDAwMDAwMDA5IDAwMDAwIG4KMDAwMDAwMDA1OCAwMDAwMCBuCjAwMDAwMDAxMTEgMDAwMDAgbgowMDAwMDAwMjEzIDAwMDAwIG4KdHJhaWxlcgo8PC9TaXplIDUgL1Jvb3QgMSAwIFI+PgpzdGFydHhyZWYKMjY0CiUlRU9G";

function rendererFailure(failed: string, width: number, height: number): Error {
  if (failed.startsWith("encoded-limit:")) {
    return new Error(
      `Page.captureScreenshot failed: encoded image exceeds ${MAX_SCREENSHOT_ENCODED_BYTES} bytes (${width}x${height} px); capture a smaller clip, or use format "jpeg" with a lower quality`,
    );
  }
  return new Error(`Page.captureScreenshot failed: ${failed}`);
}

function bytesToBase64(bytes: Uint8Array): string {
  return bytes.toBase64();
}

// blitz-html already routes XHTML PUBLIC/SYSTEM doctypes to its XML parser. A bare
// `<html xmlns=...>` or a plain `<!DOCTYPE html>` before it still needs the prolog. A
// PUBLIC/SYSTEM doctype or internal subset must keep its position: the prolog becomes a
// synthetic empty comment before it, and the HTML doctype scan only matches `^<!doctype`.
function needsXhtmlXmlProlog(sniffHead: string): boolean {
  // Only an XML declaration counts as a prolog: `<?xml-stylesheet ...?>` and `<?xml-model ...?>`
  // are processing instructions, and XHTML served without a declaration still needs one.
  if (sniffHead.length === 0 || /^<\?xml(?:\s|\?>)/.test(sniffHead)) return false;
  return !/^<!doctype\b[^>]*(?:public|system|\[)/i.test(sniffHead);
}

function sanitizeBaseUrl(url: string): string {
  if (!url) return "https://kitesurf.local/";
  try {
    const parsed = new URL(url);
    const hierarchical = ["http:", "https:", "file:", "ftp:", "ws:", "wss:"];
    if (hierarchical.includes(parsed.protocol)) return url;
    return "https://kitesurf.local/";
  } catch {
    return "https://kitesurf.local/";
  }
}

function frameGatesLoadEvent(f: FrameState): boolean {
  if (f.parentFrameId === null) return false;
  if (!f.pendingLoad) return false;
  if (!f.delaysLoadEvent) return false;
  return true;
}

function navigateOwesIframeInstalls(target: TargetState): boolean {
  for (const f of target.frames.values()) {
    if (frameGatesLoadEvent(f)) return true;
  }
  return false;
}

// Every external script fetched before the page parsed it has no Resource Timing entry of its
// own, so report one for each prefetched body.
function prefetchedResourceTimingsFor(
  descriptors: readonly ParentScriptDescriptor[],
): NonNullable<NavigateOptions["resourceTimings"]> {
  const urls = new Set<string>();
  for (const d of descriptors) {
    const src = d.resolvedSrc ?? d.src;
    if (src && typeof d.prefetchedSource === "string" && !d.prefetchError && !d.blocked) {
      urls.add(src);
    }
  }
  return [...urls].map((name) => ({
    name,
    initiatorType: "script",
    startTime: 0,
    duration: 0,
  }));
}

async function pushNavigateToPageScript(
  ctx: DispatchCtx,
  target: TargetState,
  html: string,
  url: string,
  owesIframeInstalls = false,
  htmlUtf8?: Uint8Array,
  earlyStylesheetPrefetch?: EarlyStylesheetPrefetch | null,
): Promise<NavigatePushResult> {
  if (target.type !== "page") {
    earlyStylesheetPrefetch?.cancel();
    return { console: [] };
  }
  let release!: () => void;
  const gate = new Promise<void>((r) => (release = r));
  target.blankReady = gate;
  try {
    return await pushNavigateToPageScriptInner(
      ctx,
      target,
      html,
      url,
      owesIframeInstalls,
      htmlUtf8,
      earlyStylesheetPrefetch,
    );
  } finally {
    if (target.blankReady === gate) target.blankReady = null;
    release();
  }
}

interface NavigatePushResult {
  console: ConsoleEntry[];
  phases?: Record<string, number>;
  cdpMutations?: CdpMutation[];
  exceptions?: ExceptionEntry[];
  sameDocumentNavigations?: SameDocumentNavigationEvent[];
}

function replaySameDocumentNavigations(
  ctx: DispatchCtx,
  target: TargetState,
  events: SameDocumentNavigationEvent[] | undefined,
  isolateUrl: string,
): void {
  if (!events?.length) return;
  for (const nav of events) {
    handleUpstreamFrameEvent(
      ctx,
      target,
      undefined,
      "kitesurf.navigatedWithinDocument",
      { ...nav },
      isolateUrl,
    );
  }
}

async function pushNavigateToPageScriptInner(
  ctx: DispatchCtx,
  target: TargetState,
  html: string,
  url: string,
  owesIframeInstalls = false,
  htmlUtf8?: Uint8Array,
  earlyStylesheetPrefetch?: EarlyStylesheetPrefetch | null,
): Promise<NavigatePushResult> {
  const docScan = target.docScan ?? scanDocument(html);
  const scriptBaseUrl = documentBaseUrl(url, docScan.baseHref);
  const preloadSeeds = modulePreloadSeeds(docScan.modulePreloads, scriptBaseUrl);
  target.wheelTeardownDepth += 1;
  const consoleAcc: ConsoleEntry[] = [];
  let pendingBlankRetire: Promise<void> | null = null;
  const leavingHistory = target.leavingHistory ?? liveHistory(target);
  target.leavingHistory = undefined;
  try {
    await cancelAndRemoveTargetWheelQueues(ctx.browser, target.targetId);

    if (target.pageScript) {
      const retiringUrl = target.pageScriptUrl;
      if (!retiringUrl || retiringUrl === "about:blank") {
        // about:blank cannot write HTTP cookies, so overlap its unload with subresource
        // prefetching; keep the live holder on target so closeTarget / WS close can take ownership
        // and kill it immediately without double-retiring it.
        const retiringStub = target.pageScript;
        const oldHolder = {
          pageScript: retiringStub,
          pageScriptLease: target.pageScriptLease,
        };
        target.pageScript = null;
        target.pageScriptLease = null;
        const prevRetiring = target.retiringPageScript;
        target.retiringPageScript = oldHolder;
        if (prevRetiring) {
          void retireStub(
            prevRetiring,
            "closeTarget",
            "Page.navigate: superseded retiring holder",
            {
              budget: ctx.browser.workerBudget,
            },
          );
        }
        pendingBlankRetire = (async () => {
          try {
            const result = await retiringStub.unload();
            for (const e of Array.isArray(result?.console) ? result.console : []) {
              consoleAcc.push(e);
            }
          } catch {}
          if (target.retiringPageScript === oldHolder) {
            target.retiringPageScript = null;
            await retireStub(oldHolder, "closeTarget", "Page.navigate: generation bump", {
              budget: ctx.browser.workerBudget,
            });
          }
        })();
      } else {
        const harvest = await retireStub(target, "navigate", "Page.navigate: generation bump", {
          budget: ctx.browser.workerBudget,
        });
        for (const e of harvest?.console ?? []) consoleAcc.push(e);
        for (const raw of harvest?.cookieWrites ?? []) {
          jarForTarget(ctx, target).setFromDocumentCookie(retiringUrl, raw);
        }
        if (leavingHistory) keepHistoryEntries(target, leavingHistory, harvest?.history);
      }
    }
  } finally {
    target.wheelTeardownDepth -= 1;
  }

  // The tab can close while the old document unloads. The checks below would miss it: they
  // compare the generation, which the next line makes this navigation's own.
  if (!isOpen(ctx, target)) {
    earlyStylesheetPrefetch?.cancel();
    return { console: consoleAcc };
  }
  // Invalidate late-result checks before clearing per-document state.
  target.navigateGeneration += 1;
  const generation = target.navigateGeneration;
  const currentStream = ctx.browser.screencasts.get(target.targetId);
  if (currentStream && !currentStream.wheelQueue.isAccepting) {
    currentStream.wheelQueue = getWheelQueue(
      ctx.browser,
      target.targetId,
      currentStream.ownerSessionId,
    );
  }
  target.lastLoadAt = 0;
  dropTargetImages(ctx.connectionId, target.targetId);
  recycleRenderer(ctx, true);
  target.compiledScripts.length = 0;
  clearStyleSheetsForNavigate(ctx, target);
  clearToolsForNavigate(ctx, target);

  const raPreSpawnWaitMs = ctx.analytics.sessionAgeMs();
  const raBakeStart = ctx.analytics.now();
  const scriptExecutionDisabled = target.scriptExecutionDisabled;
  let scriptDescriptors: ParentScriptDescriptor[] = [];
  let scriptBundle: ScriptBundle | null = null;
  let wasmBake: WasmBake | null = null;
  let stylesheetPrefetch: PrefetchedStylesheets | null = null;
  let prefetchedResourceTimings: NonNullable<NavigateOptions["resourceTimings"]> = [];
  scriptPrep: try {
    const linkPrefetches = scanLinkPrefetches(html, scriptBaseUrl);
    const stylesheetCspHeaders = [
      ...(target.docCsp ? [target.docCsp] : []),
      ...(docScan.metaCsp ?? []),
    ];
    if (earlyStylesheetPrefetch) {
      stylesheetPrefetch = earlyStylesheetPrefetch.finalize(
        linkPrefetches.stylesheets,
        stylesheetCspHeaders,
      )
        ? earlyStylesheetPrefetch
        : null;
    } else {
      stylesheetPrefetch = startStylesheetPrefetch({
        scannedLinks: linkPrefetches.stylesheets,
        pageUrl: url,
        pageOrigin: pageScriptOriginOf(url),
        connectionId: ctx.connectionId,
        mainFrameId: target.frameId,
        mainLoaderId: target.loaderId,
        extraHeaders: effectiveExtraHeaders(target),
        cookieKey: cookieKeyFor(ctx.connectionId, target.browserContextId),
        referrerPolicy: target.docReferrerPolicy ?? undefined,
        cspHeaders: stylesheetCspHeaders,
        sandboxOutbound: ctx.browser.sandboxOutbound,
      });
    }
    const preNav: ParentScriptDescriptor[] = [];
    if (ctx.browser.preNavScripts.size > 0 || target.preNavScripts.size > 0) {
      for (const source of [
        ...ctx.browser.preNavScripts.values(),
        ...target.preNavScripts.values(),
      ]) {
        preNav.push({
          src: null,
          kind: "classic",
          defer: false,
          async: false,
          body: source,
          injected: true,
        });
      }
    }
    if (scriptExecutionDisabled) {
      if (preNav.length > 0 && ctx.env.KITESURF_DROP_V8 !== "1") {
        scriptBundle = traceSpan(ctx.env.HOST_TRACER, "navigate.build_bundle", () =>
          buildScriptBundle(preNav, { cdpDebug: ctx.browser.cdpDebug }),
        );
      }
      break scriptPrep;
    }
    const raw = target.docScan ? docScan.scripts : extractScriptDescriptorsFromDom(target.dom);
    const rawWithPreNav = preNav.length > 0 ? [...preNav, ...raw] : raw;
    const scriptGate = documentGateContext(url, {
      csp: target.docCsp,
      cspReportOnly: target.docCspReportOnly,
      scan: docScan,
    });
    const gatedDescriptors = await traceSpan(ctx.env.HOST_TRACER, "navigate.script_gate", () =>
      applyPreFetchScriptGate(rawWithPreNav, scriptGate, scriptBaseUrl),
    );
    for (const d of gatedDescriptors) {
      if (!d.blocked) continue;
      console.warn(
        `[kitesurf-csp] blocked (${d.blocked.reason}) ${d.src ?? "inline"}: ` + d.blocked.message,
      );
    }
    const learnedUrls = learnedScriptsFor(
      ctx.browser.learnedInsertedScripts,
      url,
      target.browserContextId,
    );
    const parserScriptUrls = new Set<string>();
    for (const d of gatedDescriptors) {
      if (d.resolvedSrc) parserScriptUrls.add(d.resolvedSrc);
      if (d.src) {
        parserScriptUrls.add(d.src);
        // Preload links resolve against the document base, while a descriptor keeps the raw
        // attribute, so compare the resolved form too or a page that preloads a script it also
        // loads with `<script src>` fetches it twice.
        const resolved = resolveScriptUrl(d.src, scriptBaseUrl);
        if (resolved !== null) parserScriptUrls.add(resolved);
      }
    }
    const preloadScriptUrls = linkPrefetches.preloadScripts.filter(
      (u) => !parserScriptUrls.has(u) && !learnedUrls.includes(u),
    );
    const learnedGate = learnedScriptGate(scriptGate);
    const earlySpeculativeUrls = [...learnedUrls, ...preloadScriptUrls];
    // Analyse each body as it lands so the bundle build does not rescan every
    // byte after the last script arrives. Inline bodies are primed here, after
    // the prefetch call has issued its requests, so analysis never delays a
    // request start.
    const classicAnalysis: ClassicAnalysisCache = new Map();
    const analyzeFetched = (d: ParentScriptDescriptor): void => {
      if (typeof d.prefetchedSource === "string") {
        analyzeClassicSource(classicAnalysis, d.prefetchedSource);
      }
    };
    const SPECULATIVE_EARLY_CONCURRENCY = 16;
    const SPECULATIVE_EARLY_DEADLINE_MS = 1_000;
    const MAX_SPECULATIVE_BAKE_CHARS = 4 * 1024 * 1024;
    const prefetchSpeculativeBatch = (
      urls: readonly string[],
      gate: typeof scriptGate,
      concurrency?: number,
    ): Promise<ParentScriptDescriptor[]> =>
      urls.length === 0
        ? Promise.resolve<ParentScriptDescriptor[]>([])
        : traceSpan(ctx.env.HOST_TRACER, "navigate.prefetch_speculative", () =>
            applyPreFetchScriptGate(
              urls.map((src) => ({
                src,
                kind: "classic" as const,
                defer: false,
                async: false,
                body: "",
              })),
              gate,
              scriptBaseUrl,
            ).then((gated) =>
              prefetchBestEffort(
                gated.filter(
                  (d) => !d.blocked && maySpeculate(ctx.connectionId, d.resolvedSrc ?? d.src ?? ""),
                ),
                (d, signal) =>
                  prefetchExternalScripts({
                    descriptors: [d],
                    pageUrl: url,
                    connectionId: "",
                    mainFrameId: target.frameId,
                    mainLoaderId: target.loaderId,
                    extraHeaders: {},
                    cookieKey: "",
                    baseUrl: scriptBaseUrl,
                    sandboxOutbound: ctx.browser.sandboxOutbound,
                    signal,
                    gate,
                    onFetched: analyzeFetched,
                  }).then((fetched) => fetched[0] ?? d),
                SPECULATIVE_EARLY_DEADLINE_MS,
                concurrency,
              ),
            ),
          ).catch((): ParentScriptDescriptor[] => []);

    const astroSeeds = astroIslandModuleUrls(html, scriptBaseUrl);
    const dropV8 = ctx.env.KITESURF_DROP_V8 === "1";
    const prefetchClassic = traceSpan(ctx.env.HOST_TRACER, "navigate.prefetch_scripts", () =>
      prefetchExternalScripts({
        descriptors: gatedDescriptors,
        pageUrl: url,
        connectionId: ctx.connectionId,
        mainFrameId: target.frameId,
        mainLoaderId: target.loaderId,
        extraHeaders: effectiveExtraHeaders(target),
        cookieKey: cookieKeyFor(ctx.connectionId, target.browserContextId),
        baseUrl: scriptBaseUrl,
        sandboxOutbound: ctx.browser.sandboxOutbound,
        gate: scriptGate,
        initiator: "parser",
        ...(dropV8 ? {} : { onFetched: analyzeFetched }),
      }),
    );
    // wave-wind fetches its scripts from these prefetched bodies and never uses the V8 bundle,
    // so skip module walking, speculative baking, and V8 bundle building; still bake WebAssembly
    // modules when any script references WebAssembly (early-exits in <0.1 ms otherwise).
    if (dropV8) {
      scriptDescriptors = await prefetchClassic;
      prefetchedResourceTimings = prefetchedResourceTimingsFor(scriptDescriptors);
      const wasmScanSources: Array<{ body: string; baseUrl: string }> = [];
      for (const d of scriptDescriptors) {
        if (!d.src && d.body) {
          wasmScanSources.push({ body: d.body, baseUrl: url });
        } else if (d.src && d.prefetchedSource) {
          wasmScanSources.push({
            body: d.prefetchedSource,
            baseUrl: d.resolvedSrc ?? url,
          });
        }
      }
      if (wasmScanSources.some(({ body }) => body.includes("WebAssembly"))) {
        try {
          const wasmUrls = scanForWasmUrls(wasmScanSources);
          const inlineWasm = scanForInlineWasm(wasmScanSources);
          const stringWasm = scanForWasmStringLiterals(wasmScanSources);
          if (wasmUrls.length > 0 || inlineWasm.length > 0 || stringWasm.length > 0) {
            const prefetchedWasmBake = await prefetchWasmModules({
              urls: wasmUrls,
              pageUrl: url,
              connectionId: ctx.connectionId,
              mainFrameId: target.frameId,
              mainLoaderId: target.loaderId,
              extraHeaders: effectiveExtraHeaders(target),
              cookieKey: cookieKeyFor(ctx.connectionId, target.browserContextId),
              sandboxOutbound: ctx.browser.sandboxOutbound,
            });
            wasmBake = prefetchedWasmBake;
            if (inlineWasm.length > 0) await bakeInlineWasm(inlineWasm, prefetchedWasmBake);
            if (stringWasm.length > 0) await bakeWasmStringLiterals(stringWasm, prefetchedWasmBake);
          }
        } catch {
          wasmBake = null;
        }
      }
      break scriptPrep;
    }
    const earlySpeculativePrefetch = Promise.all([
      prefetchSpeculativeBatch(learnedUrls, learnedGate, SPECULATIVE_EARLY_CONCURRENCY),
      prefetchSpeculativeBatch(preloadScriptUrls, scriptGate, SPECULATIVE_EARLY_CONCURRENCY),
    ]).then(([learned, preload]) => [...learned, ...preload]);
    const importMapsPromise = applyImportMapGate(docScan.importMaps, scriptGate, url);
    for (const d of gatedDescriptors) {
      if (!d.src && d.kind === "classic" && !d.blocked && d.body) {
        analyzeClassicSource(classicAnalysis, d.body);
      }
    }
    const classicsReadyPromise = (async () => {
      const afterClassicPrefetch = await prefetchClassic;
      const earlySet = new Set(earlySpeculativeUrls);
      const routeChunkUrls = nextRouteChunkUrls(afterClassicPrefetch, url).filter(
        (u) => !earlySet.has(u) && !parserScriptUrls.has(u),
      );
      const routeSpeculativePrefetch = prefetchSpeculativeBatch(
        routeChunkUrls,
        scriptGate,
        SPECULATIVE_EARLY_CONCURRENCY,
      );
      const [earlyFetched, routeFetched] = await Promise.all([
        earlySpeculativePrefetch,
        routeSpeculativePrefetch,
      ]);
      const speculativeUrls = [...earlySpeculativeUrls, ...routeChunkUrls];
      const speculativeFetched = [...earlyFetched, ...routeFetched];
      const learnedSet = new Set(learnedUrls);
      for (const d of speculativeFetched) {
        if (d.src && learnedSet.has(d.src) && (d.prefetchError || d.blocked)) {
          forgetLearnedScript(
            ctx.browser.learnedInsertedScripts,
            url,
            d.src,
            target.browserContextId,
          );
        }
      }
      const insertedBake: ParentScriptDescriptor[] = [];
      let bakedChars = 0;
      for (const d of speculativeFetched) {
        if (typeof d.prefetchedSource !== "string" || d.prefetchError || d.blocked) continue;
        if (bakedChars + d.prefetchedSource.length > MAX_SPECULATIVE_BAKE_CHARS) continue;
        bakedChars += d.prefetchedSource.length;
        insertedBake.push(d);
      }
      if (ctx.browser.cdpDebug && speculativeUrls.length > 0) {
        console.log(
          `[kitesurf-nav] speculative scripts baked ${insertedBake.length}/${speculativeUrls.length}`,
        );
      }
      prefetchedResourceTimings = prefetchedResourceTimingsFor([
        ...afterClassicPrefetch,
        ...speculativeFetched,
      ]);
      // Hash the bytes the page will fetch, before the walk rewrites them.
      const insertedDigests = await insertedSourceDigests(insertedBake);
      return {
        descriptors: afterClassicPrefetch,
        insertedDescriptors: insertedBake,
        insertedDigests,
      };
    })();

    const hasExternalClassicNonce = gatedDescriptors.some(
      (d) => d.kind === "classic" && !!d.src && !d.blocked && !!d.nonce,
    );
    const overlapModuleWalk =
      docScan.importMaps.length === 0 &&
      (scriptGateIsNoop(scriptGate) || !hasExternalClassicNonce) &&
      (gatedDescriptors.some((d) => d.kind === "module" && !d.blocked) ||
        preloadSeeds.length > 0 ||
        astroSeeds.length > 0);
    let insertedDigests: Map<string, string>;
    let walkResult: Awaited<ReturnType<typeof walkModuleGraph>>;
    if (overlapModuleWalk) {
      const earlyWalk = traceSpan(ctx.env.HOST_TRACER, "navigate.walk_module_graph", () =>
        walkModuleGraph({
          descriptors: gatedDescriptors,
          deferredClassics: classicsReadyPromise,
          pageUrl: url,
          connectionId: ctx.connectionId,
          mainFrameId: target.frameId,
          mainLoaderId: target.loaderId,
          extraHeaders: effectiveExtraHeaders(target),
          cookieKey: cookieKeyFor(ctx.connectionId, target.browserContextId),
          options: {
            baseUrl: scriptBaseUrl,
            gate: scriptGate,
            importMaps: [],
            moduleSeeds: astroSeeds,
            preloadSeeds,
            documentHtml: html,
          },
          sandboxOutbound: ctx.browser.sandboxOutbound,
        }),
      );
      const [classicsReady, walked] = await Promise.all([classicsReadyPromise, earlyWalk]);
      insertedDigests = classicsReady.insertedDigests;
      walkResult = walked;
    } else {
      const [importMaps, classicsReady] = await Promise.all([
        importMapsPromise,
        classicsReadyPromise,
      ]);
      insertedDigests = classicsReady.insertedDigests;
      walkResult = await traceSpan(ctx.env.HOST_TRACER, "navigate.walk_module_graph", () =>
        walkModuleGraph({
          descriptors: classicsReady.descriptors,
          insertedDescriptors: classicsReady.insertedDescriptors,
          pageUrl: url,
          connectionId: ctx.connectionId,
          mainFrameId: target.frameId,
          mainLoaderId: target.loaderId,
          extraHeaders: effectiveExtraHeaders(target),
          cookieKey: cookieKeyFor(ctx.connectionId, target.browserContextId),
          options: {
            baseUrl: scriptBaseUrl,
            gate: scriptGate,
            importMaps,
            moduleSeeds: astroSeeds,
            preloadSeeds,
            documentHtml: html,
          },
          sandboxOutbound: ctx.browser.sandboxOutbound,
        }),
      );
    }
    scriptDescriptors = walkResult.descriptors;
    scriptBundle = traceSpan(ctx.env.HOST_TRACER, "navigate.build_bundle", () =>
      buildScriptBundle(scriptDescriptors, {
        cdpDebug: ctx.browser.cdpDebug,
        additionalModules: walkResult.additionalModules,
        importMapModuleSource: walkResult.importMapModuleSource,
        insertedBake: walkResult.insertedDescriptors,
        insertedDigests,
        analysisCache: classicAnalysis,
      }),
    );
    try {
      {
        const wasmScanSources: Array<{ body: string; baseUrl: string }> = [];
        for (const d of scriptDescriptors) {
          if (!d.src && d.body) {
            wasmScanSources.push({ body: d.body, baseUrl: url });
          } else if (d.src && d.prefetchedSource) {
            wasmScanSources.push({
              body: d.prefetchedSource,
              baseUrl: d.resolvedSrc ?? url,
            });
          }
        }
        for (const [modUrl, baked] of Object.entries(walkResult.additionalModules)) {
          if (typeof baked === "string") {
            wasmScanSources.push({ body: baked, baseUrl: modUrl });
          }
        }
        const wasmUrls = traceSpan(
          ctx.env.HOST_TRACER,
          "navigate.scan_wasm_literals",
          () => scanForWasmUrls(wasmScanSources),
          { sources: wasmScanSources.length },
        );
        const inlineWasm = traceSpan(ctx.env.HOST_TRACER, "navigate.scan_inline_wasm", () =>
          scanForInlineWasm(wasmScanSources),
        );
        const stringWasm = traceSpan(ctx.env.HOST_TRACER, "navigate.scan_wasm_strings", () =>
          scanForWasmStringLiterals(wasmScanSources),
        );
        if (wasmUrls.length > 0 || inlineWasm.length > 0 || stringWasm.length > 0) {
          const prefetchedWasmBake = await traceSpan(
            ctx.env.HOST_TRACER,
            "navigate.prefetch_wasm",
            () =>
              prefetchWasmModules({
                urls: wasmUrls,
                pageUrl: url,
                connectionId: ctx.connectionId,
                mainFrameId: target.frameId,
                mainLoaderId: target.loaderId,
                extraHeaders: effectiveExtraHeaders(target),
                cookieKey: cookieKeyFor(ctx.connectionId, target.browserContextId),
                sandboxOutbound: ctx.browser.sandboxOutbound,
              }),
            { count: wasmUrls.length },
          );
          wasmBake = prefetchedWasmBake;
          if (inlineWasm.length > 0) {
            await traceSpan(
              ctx.env.HOST_TRACER,
              "navigate.bake_inline_wasm",
              () => bakeInlineWasm(inlineWasm, prefetchedWasmBake),
              { count: inlineWasm.length },
            );
          }
          if (stringWasm.length > 0) {
            await traceSpan(
              ctx.env.HOST_TRACER,
              "navigate.bake_wasm_strings",
              () => bakeWasmStringLiterals(stringWasm, prefetchedWasmBake),
              { count: stringWasm.length },
            );
          }
          const okCount = Object.keys(prefetchedWasmBake.modules).length;
          const errs = Object.entries(prefetchedWasmBake.errors)
            .map(([u, e]) => `${u}: ${e.slice(0, MAX_NAVIGATION_ERROR_PREVIEW_CHARS)}`)
            .slice(0, MAX_NAVIGATION_ERROR_SAMPLES);
          console.log(
            `[kitesurf-nav] wasm bake: discovered=${wasmUrls.length} ` +
              `inline=${inlineWasm.length} strings=${stringWasm.length} baked=${okCount}` +
              (errs.length ? ` errors=[${errs.join(" | ")}]` : ""),
          );
        }
      }
    } catch (err) {
      console.warn(
        "[kitesurf-nav] wasm bake threw (non-fatal):",
        err instanceof Error ? err.message : String(err),
      );
      wasmBake = null;
    }
    traceSpan(ctx.env.HOST_TRACER, "navigate.register_bundle", () =>
      registerBundleScripts(ctx, target, scriptBundle),
    );
  } catch (err) {
    console.warn(
      "[kitesurf-nav] script descriptor extraction/prefetch threw:",
      err instanceof Error ? err.message : String(err),
    );
    scriptDescriptors = [];
    scriptBundle = null;
    if (earlyStylesheetPrefetch && stylesheetPrefetch !== earlyStylesheetPrefetch) {
      earlyStylesheetPrefetch.cancel();
    }
  }

  try {
    let totalScripts = scriptDescriptors.length;
    let inlineScripts = 0;
    let externalOk = 0;
    let externalErr = 0;
    const errSamples: string[] = [];
    for (const d of scriptDescriptors) {
      if (!d.src) {
        inlineScripts++;
        continue;
      }
      if (d.prefetchError) {
        externalErr++;
        if (errSamples.length < MAX_NAVIGATION_ERROR_SAMPLES) {
          errSamples.push(
            `${d.src}: ${d.prefetchError.slice(0, MAX_NAVIGATION_ERROR_PREVIEW_CHARS)}`,
          );
        }
        continue;
      }
      if (d.prefetchedSource) externalOk++;
    }
    const errsSuffix = externalErr > 0 ? ` errors=[${errSamples.join(" | ")}]` : "";
    console.log(
      `[kitesurf-nav] url=${url} scripts: total=${totalScripts} inline=${inlineScripts} ext-ok=${externalOk} ext-err=${externalErr}${errsSuffix}`,
    );
    if (ctx.browser.cdpDebug) {
      for (let i = 0; i < scriptDescriptors.length; i++) {
        const d = scriptDescriptors[i];
        if (!d) continue;
        const srcLen = d.prefetchedSource ? d.prefetchedSource.length : 0;
        const bodyLen = d.body ? d.body.length : 0;
        const errSnippet = d.prefetchError
          ? d.prefetchError.slice(0, MAX_CDP_DEBUG_ERROR_PREVIEW_CHARS)
          : "";
        console.log(
          `[kitesurf-nav] script #${i}: src=${JSON.stringify(d.src)} ` +
            `kind=${d.kind} defer=${d.defer} async=${d.async} ` +
            `srcLen=${srcLen} bodyLen=${bodyLen}` +
            (errSnippet ? ` err="${errSnippet}"` : ""),
        );
      }
      const htmlPreview = typeof target.html === "string" ? target.html : "";
      console.log(
        `[kitesurf-nav] htmlPreview length=${htmlPreview.length} ` +
          `first200=${JSON.stringify(htmlPreview.slice(0, 200))}`,
      );
    }
    if (scriptBundle) {
      const reg = scriptBundle.classicRegularSource?.length ?? 0;
      const asy = scriptBundle.classicAsyncSource?.length ?? 0;
      const mods = scriptBundle.moduleScriptUrls?.length ?? 0;
      const extra = Object.keys(scriptBundle.additionalModules ?? {}).length;
      console.log(
        `[kitesurf-nav] bundle: regular=${reg}chars async=${asy}chars ` +
          `modules=${mods} (${extra} baked)`,
      );
    } else if (ctx.env.KITESURF_DROP_V8 === "1") {
      console.log("[kitesurf-nav] bundle: skipped (drop-v8)");
    } else {
      console.log(
        scriptExecutionDisabled
          ? "[kitesurf-nav] bundle: null (scripts disabled)"
          : "[kitesurf-nav] bundle: null (extraction/prefetch failed)",
      );
    }
  } catch (err) {
    console.warn(
      "[kitesurf-nav] log-summary threw (non-fatal):",
      err instanceof Error ? err.message : String(err),
    );
  }

  if (pendingBlankRetire) await pendingBlankRetire;

  // The bundle and prefetch awaits above can outlast the connection or be overtaken by a newer
  // navigate; either way, load no isolate for this one.
  if (ctx.browser.wsClosing || target.navigateGeneration !== generation) {
    stylesheetPrefetch?.cancel();
    return { console: consoleAcc };
  }
  const raInitTimings: PageScriptInitTimings = {};
  let pendingPageScript: ReturnType<typeof getOrCreatePageScript> | null;
  try {
    pendingPageScript = traceSpan(
      ctx.env.HOST_TRACER,
      "init.bake_isolate",
      () =>
        getOrCreatePageScript({
          env: ctx.env,
          ctx: ctx.ctx,
          key: {
            connectionId: ctx.connectionId,
            targetId: target.targetId,
            navigateGeneration: generation,
            cookieKey: cookieKeyFor(ctx.connectionId, target.browserContextId),
          },
          pageOrigin: pageScriptOriginOf(url),
          startupInput: {
            html,
            url,
            cookies: jarForTarget(ctx, target).documentCookieString(url),
            scriptDescriptors,
            scriptBundle,
            wasmBake,
            cdpDebug: ctx.browser.cdpDebug,
            pixelFree: ctx.browser.skipSpeculativeRaster,
            fontDefer: ctx.browser.fontDefer,
            fontProfile: ctx.browser.fontProfile,
            fontScan: docScan.source?.fonts ?? null,
            userAgent: target.userAgentOverride || null,
            referrerPolicy: target.docReferrerPolicy ?? null,
            referrer: target.docReferrer ?? null,
            csp: target.docCsp ? [target.docCsp] : [],
            metaCsp: target.docScan?.metaCsp ?? [],
          },
          attributionHeaders: ctx.browser.attributionHeaders,
          mainLoaderId: target.loaderId,
          extraHeaders: effectiveExtraHeaders(target),
          initTimings: raInitTimings,
          capOverrides: ctx.browser.isolateCapOverrides,
          sandboxOutbound: ctx.browser.sandboxOutbound,
          prefetchedStylesheets: stylesheetPrefetch,
        }),
      { generation },
    );
  } catch (err) {
    stylesheetPrefetch?.cancel();
    console.warn(
      "[kitesurf-nav] getOrCreatePageScript threw:",
      err instanceof Error ? err.message : String(err),
    );
    return { console: consoleAcc };
  }

  const raBakeMs = ctx.analytics.now() - raBakeStart;

  // The browser context's localStorage and the tab's sessionStorage for the document's origin:
  // the page gets a copy of each and sends its changes back as upstream events (storage-copies.ts).
  const lsOrigin = localStorageOrigin(url);
  const storageCopy = (storage: LocalStorage) =>
    lsOrigin && pendingPageScript
      ? new StorageCopy(
          ctx.browser.targets,
          target,
          generation,
          pendingPageScript,
          storage,
          lsOrigin,
          url,
        )
      : undefined;
  const sharedLocalStorage = storageCopy(localStorageForTarget(ctx, target));
  const sharedSessionStorage = lsOrigin
    ? storageCopy(sessionStorageForTarget(ctx, target))
    : undefined;
  if (pendingPageScript) {
    if (target.navigateGeneration === generation) {
      target.pageScriptWasmBake = wasmBake;
    }
    installUpstreamEventHandler(ctx, target, pendingPageScript, generation, url, {
      local: sharedLocalStorage,
      session: sharedSessionStorage,
    });
    installIsolateLimitSurface(
      ctx,
      target,
      generation,
      pageScriptCacheKey({
        connectionId: ctx.connectionId,
        targetId: target.targetId,
        navigateGeneration: generation,
      }),
    );
  }

  try {
    // Read after retireStub, so the old document's last writes are in.
    const localStorageSeed = await sharedLocalStorage?.seed();
    const sessionStorageSeed = await sharedSessionStorage?.seed();
    const initialCookies = jarForTarget(ctx, target).documentCookieString(url);
    const ps = pendingPageScript;
    const earlyScene = earlySceneRequest(ctx.browser, target.targetId);
    const history = documentHistory(target, url);
    const sentViewport = viewportNavigateOptions(target);
    const sentLayoutMode = target.layoutMode;
    const raNavStart = ctx.analytics.now();
    const summary = await traceSpan(ctx.env.HOST_TRACER, "init.pagescript_navigate", async (s) => {
      const tracer = ctx.env.HOST_TRACER;
      const traced = !!(s && s.isRecording && tracer);
      if (traced && tracer) {
        target.diagSpans?.closeAll("superseded");
        target.diagSpans = new DiagSpanTracker(tracer, tracer.getSpanContext());
        registerTailTrace(
          pageScriptCacheKey({
            connectionId: ctx.connectionId,
            targetId: target.targetId,
            navigateGeneration: generation,
          }),
          tracer,
          tracer.getSpanContext(),
        );
      }
      const navPromise = ps.navigate(
        docScan.source
          ? navigateSourceFromScan(htmlUtf8 ?? html, docScan.source)
          : navigateSourceOf(html),
        url,
        {
          cookies: initialCookies,
          ...(traced ? { traced: true } : {}),
          expectIframeInstalls: owesIframeInstalls,
          ...(target.docCharset ? { charset: target.docCharset } : {}),
          ...(target.docContentType ? { contentType: target.docContentType } : {}),
          ...(target.docDefaultStyle ? { defaultStyle: target.docDefaultStyle } : {}),
          ...((target.emulatedDarkColorScheme ?? ctx.browser.darkColorScheme) !== undefined
            ? { darkColorScheme: target.emulatedDarkColorScheme ?? ctx.browser.darkColorScheme }
            : {}),
          ...(ctx.browser.ttyUaCss
            ? {
                ttyUaCss: ctx.browser.ttyUaCss,
                ttyCellW: ctx.browser.ttyCellW ?? DEFAULT_TTY_CELL_WIDTH_PX,
                ttyCellH: ctx.browser.ttyCellH ?? DEFAULT_TTY_CELL_HEIGHT_PX,
                ttyCss: ttyUaStylesheet(
                  ctx.browser.ttyUaCss,
                  ctx.browser.ttyCellH ?? DEFAULT_TTY_CELL_HEIGHT_PX,
                  ctx.browser.ttyCellW ?? DEFAULT_TTY_CELL_WIDTH_PX,
                ),
              }
            : ctx.browser.ttyKeyboard
              ? { ttyCss: ttyFocusStylesheet }
              : {}),
          connectionId: ctx.connectionId,
          mainFrameId: target.frameId,
          cookieKey: cookieKeyFor(ctx.connectionId, target.browserContextId),
          ...(localStorageSeed ? { localStorage: localStorageSeed } : {}),
          ...(sessionStorageSeed ? { sessionStorage: sessionStorageSeed } : {}),
          ...(scriptExecutionDisabled ? { scriptExecutionDisabled: true } : {}),
          modulePreloadPins: scriptExecutionDisabled
            ? []
            : preloadSeeds.map(({ url, integrity }) => ({ url, integrity })),
          ...(prefetchedResourceTimings.length > 0
            ? { resourceTimings: prefetchedResourceTimings }
            : {}),
          crossOriginIsolated: target.crossOriginIsolated,
          ...(history ? { history, navigationType: target.historyNavigation } : {}),
          // The legacy plan (no bundle: a failed bake) gates its parser scripts from these.
          scriptPolicy: {
            cspHeaders: target.docCsp ? [target.docCsp] : [],
            cspReportOnlyHeaders: target.docCspReportOnly ? [target.docCspReportOnly] : [],
            metaCsp: target.docScan?.metaCsp ?? [],
          },
          bindingNames:
            ctx.browser.pendingBindings.size > 0
              ? Array.from(ctx.browser.pendingBindings)
              : undefined,
          ...sentViewport,
          ...(target.layoutMode && target.layoutMode !== "full"
            ? { layoutMode: target.layoutMode }
            : {}),
          ...(earlyScene ? { earlyScene } : {}),
        },
      );
      ps.armAwaitLoad?.();

      const sum = await navPromise;
      const ph = sum.phases;
      if (s && ph && typeof ph === "object") {
        const tags: Record<string, string | number | boolean> = {};
        for (const [k, v] of Object.entries(ph)) {
          if (typeof v === "number") tags["phase." + k] = v;
        }
        s.setTags(tags);
      }
      return sum;
    });

    if (target.navigateGeneration !== generation) {
      await disposeStub(
        pendingPageScript,
        { unload: "awaited", reason: "Page.navigate: superseded" },
        { budget: ctx.browser.workerBudget },
      );
      return { console: consoleAcc };
    }

    try {
      const consoleCount = summary.console?.length ?? 0;
      const mutationsCount = summary.cdpMutations?.length ?? 0;
      const cookieWritesCount = summary.cookieWrites?.length ?? 0;
      const firstError = firstConsoleWarningOrError(summary.console);
      const errSuffix = firstError ? ` firstError="${firstError}"` : "";
      const bundleExec = summary.bundleExec;
      const bundleExecSuffix =
        bundleExec && bundleExec.length > 0 ? ` bundleExec=${JSON.stringify(bundleExec)}` : "";
      const fontDegraded = summary.fontDegradedReads ?? 0;
      const fontDegradedSuffix = fontDegraded > 0 ? ` fontDegradedReads=${fontDegraded}` : "";
      console.log(
        `[kitesurf-nav] done url=${url} consoleEntries=${consoleCount} mutations=${mutationsCount} cookieWrites=${cookieWritesCount}${errSuffix}${bundleExecSuffix}${fontDegradedSuffix}`,
      );
    } catch (err) {
      console.warn(
        "[kitesurf-nav] post-navigate log threw (non-fatal):",
        err instanceof Error ? err.message : String(err),
      );
    }

    if (summary.console) {
      for (const e of summary.console) consoleAcc.push(e);
    }
    if (summary.cookieWrites && summary.cookieWrites.length > 0) {
      for (const raw of summary.cookieWrites) {
        jarForTarget(ctx, target).setFromDocumentCookie(url, raw);
      }
    }
    const cdpMutations =
      summary.cdpMutations && summary.cdpMutations.length > 0 ? summary.cdpMutations : undefined;

    const phases = summary.phases;
    if (phases && typeof phases === "object") {
      target.lastNavigatePhases = phases;
    }

    {
      const raNavMs = ctx.analytics.now() - raNavStart;
      const wsUpgradeMs = raInitTimings.wsUpgradeMs ?? 0;
      const ph = (k: string): number => {
        const v = phases?.[k];
        return typeof v === "number" && Number.isFinite(v) ? v : 0;
      };
      emitSessionStart(ctx.analytics, {
        totalMs: ctx.analytics.sessionAgeMs(),
        preSpawnWaitMs: raPreSpawnWaitMs,
        bakeMs: raBakeMs,
        wsUpgradeMs,
        navRpcMs: Math.max(0, raNavMs - wsUpgradeMs),
        parseMs: ph("parseMs"),
        shimMs: ph("shimMs"),
        fontsMs: ph("fontsMs"),
        regularScriptsMs: ph("regularScriptsMs"),
        moduleScriptsMs: ph("moduleScriptsMs"),
        teardownMs: ph("teardownMs"),
        spawnKind: "navigate",
        host: pageScriptOriginOf(url),
      });
    }

    // Desktop viewport dimensions were already applied inside `ps.navigate`;
    // only issue the follow-up RPC if mobile meta-viewport or concurrent resize applies.
    if (
      target.viewportWidth != null &&
      target.viewportHeight != null &&
      (target.viewportMobile === true ||
        target.viewportWidth !== sentViewport.viewportWidth ||
        target.viewportHeight !== sentViewport.viewportHeight ||
        target.viewportMobile !== sentViewport.viewportMobile)
    ) {
      try {
        await stubQueryDom(pendingPageScript, "setViewport", {
          width: target.viewportWidth,
          height: target.viewportHeight,
          mobile: target.viewportMobile,
        });
      } catch {}
    }

    if (target.layoutMode && target.layoutMode !== "full" && target.layoutMode !== sentLayoutMode) {
      try {
        await stubQueryDom(pendingPageScript, "setLayoutMode", {
          mode: target.layoutMode,
        });
      } catch {}
    }

    // Keep the replacement private until its initial navigation and viewport setup finish.
    if (
      !publishStub(
        target,
        pendingPageScript,
        {
          isStale: () => target.navigateGeneration !== generation,
          reason: "Page.navigate: superseded",
        },
        { budget: ctx.browser.workerBudget },
      )
    ) {
      return { console: consoleAcc };
    }
    try {
      await drainGaleEmitted(ctx, target, pendingPageScript, pageScriptOriginOf(url));
    } catch {}
    const livePageScript = target.pageScript ?? pendingPageScript;
    ctx.browser.screencasts.get(target.targetId)?.wake?.();
    // Wake an RBI stream waiting on this target's new generation as well.
    wakeSceneStream(ctx.browser, target.targetId);
    if (target.scriptExecutionDisabled !== scriptExecutionDisabled) {
      try {
        await stubQueryDom(livePageScript, "setScriptExecutionDisabled", {
          disabled: target.scriptExecutionDisabled,
        });
      } catch {}
    }
    // New isolates default to screen; restore print mode before the new cascade.
    if (target.emulatedMedia === "print") {
      try {
        await stubQueryDom(livePageScript, "setMediaType", {
          media: "print",
        });
      } catch {}
    }
    if (target.domEnabledSessions.size > 0) {
      try {
        await stubQueryDom(livePageScript, "setCdpDomActive", {
          active: true,
        });
      } catch {}
    }
    if (target.cssEnabledSessions.size > 0 || ctx.client.connectionMode === "page") {
      try {
        await syncStyleSheetsFromEnumeration(ctx, target, livePageScript);
      } catch {}
    }
    return {
      console: consoleAcc,
      phases: target.lastNavigatePhases ?? undefined,
      cdpMutations,
      exceptions: summary.exceptions,
      sameDocumentNavigations: summary.sameDocumentNavigations,
    };
  } catch (err) {
    console.warn(
      "[kitesurf-nav] PageScript.navigate threw:",
      err instanceof Error ? err.message : String(err),
    );
    if (pendingPageScript && target.pageScript !== pendingPageScript) {
      await disposeStub(
        pendingPageScript,
        { unload: "awaited", reason: "Page.navigate: navigate threw" },
        { budget: ctx.browser.workerBudget },
      );
    } else if (pendingPageScript) {
      try {
        await pendingPageScript.unload();
      } catch {}
    }
    // Reporting success here leaves a target with no page, and its next DOM call starts a blank
    // isolate that answers as this document, so a failed load is served as an empty page.
    if (target.navigateGeneration === generation && !target.pageScript) throw err;
    return { console: consoleAcc };
  }
}

function emitExecutionContextCreated(
  ctx: DispatchCtx,
  target: TargetState,
  sessionId: string | undefined,
): void {
  const sessions = targetSessions(target, sessionId);
  if (target.defaultContextId > 0) {
    emitContextsCleared(ctx, target, sessionId);
  }
  target.defaultContextId = 1;
  const params = {
    context: {
      id: target.defaultContextId,
      origin: originOf(target.url),
      name: "",
      uniqueId: `cs-ctx-${target.targetId}-${target.navigateGeneration}`,
      auxData: {
        isDefault: true,
        type: "default",
        frameId: target.frameId,
      },
    },
  };
  for (const s of sessions) {
    ctx.emit({
      method: "Runtime.executionContextCreated",
      params,
      sessionId: s,
    });
  }
  for (const w of target.isolatedWorlds ?? []) {
    w.id = ctx.browser.execContextSeq++;
    const isoParams = {
      context: {
        id: w.id,
        origin: originOf(target.url),
        name: w.name,
        uniqueId: `cs-iso-${target.targetId}-${w.id}`,
        auxData: { isDefault: false, type: "isolated", frameId: w.frameId },
      },
    };
    for (const s of sessions) {
      ctx.emit({
        method: "Runtime.executionContextCreated",
        params: isoParams,
        sessionId: s,
      });
    }
  }
}

function emitCapturedConsole(
  ctx: DispatchCtx,
  target: TargetState,
  entries: ConsoleEntry[],
  sessionId: string | undefined,
): void {
  const sessions = targetSessions(target, sessionId);
  for (const e of entries) {
    const ev = consoleEntryToCdpEvent(e, target.defaultContextId || 1);
    for (const s of sessions) {
      ctx.emit({ method: ev.method, params: ev.params, sessionId: s });
    }
  }
}

const MAX_UNATTACHED_SCRIPT_SOURCE_CHARS = 64 * 1024;

function registerBundleScripts(
  ctx: DispatchCtx,
  target: TargetState,
  bundle: ScriptBundle | null,
): void {
  if (!bundle) return;
  const sessions = target.debuggerEnabledSessions;
  const debuggerAttached = hasDebuggerListeners(target);
  const retainedSource = (src: string): string | undefined =>
    debuggerAttached || src.length <= MAX_UNATTACHED_SCRIPT_SOURCE_CHARS ? src : undefined;
  const emit = (meta: ReturnType<typeof makeCompiledScriptMeta>) => {
    target.compiledScripts.push(meta);
    if (debuggerAttached) {
      for (const sid of sessions) {
        emitScriptParsed(
          ctx,
          meta,
          sid === "" ? undefined : sid,
          target.frameId,
          target.defaultContextId || undefined,
        );
      }
    }
  };
  if (bundle.classicRegularSource) {
    emit(
      makeCompiledScriptMeta(
        "bundle:classic-regular",
        bundle.classicRegularSource,
        "/__ks_user_classic_regular.js",
        {
          source: retainedSource(bundle.classicRegularSource),
          sourceMapURL: bundle.classicRegularSourceMapURL ?? "",
        },
      ),
    );
  }
  if (bundle.classicAsyncSource) {
    emit(
      makeCompiledScriptMeta(
        "bundle:classic-async",
        bundle.classicAsyncSource,
        "/__ks_user_classic_async.js",
        {
          source: retainedSource(bundle.classicAsyncSource),
          sourceMapURL: bundle.classicAsyncSourceMapURL ?? "",
        },
      ),
    );
  }
  for (let i = 0; i < bundle.moduleScriptUrls.length; i++) {
    const moduleUrl = bundle.moduleScriptUrls[i] ?? "";
    if (!moduleUrl) continue;
    const src = bundle.additionalModules[moduleUrl];
    if (typeof src !== "string" || !src) continue;
    emit(
      makeCompiledScriptMeta("bundle:module-" + i, src, moduleUrl, {
        source: retainedSource(src),
        isModule: true,
      }),
    );
  }
}

function emitCapturedExceptions(
  ctx: DispatchCtx,
  target: TargetState,
  entries: ExceptionEntry[] | undefined,
  sessionId: string | undefined,
): void {
  if (!entries || entries.length === 0) return;
  const sessions = targetSessions(target, sessionId);
  for (const entry of entries) {
    const id = ++exceptionIdSeq;
    const ev = exceptionEntryToCdpEvent(entry, id, target.defaultContextId || 1);
    for (const s of sessions) {
      ctx.emit({ method: ev.method, params: ev.params, sessionId: s });
    }
  }
}

let exceptionIdSeq = 0;

export function mainFrame(t: TargetState): FrameState {
  const main = t.frames.get(t.frameId);
  if (main) return main;
  return makeMainFrameState({ frameId: t.frameId, loaderId: t.loaderId, url: t.url });
}

// Chrome includes isDownload in every Page.navigate reply, and Playwright reads it. Kitesurf
// aborts a response Chrome would download (net::ERR_ABORTED), so it never reports a download.
function navigateReply(
  frameId: string,
  loaderId: string,
  errorText?: string,
): Protocol.Page.NavigateResponse {
  return errorText === undefined
    ? { frameId, loaderId, isDownload: false }
    : { frameId, loaderId, errorText, isDownload: false };
}

// Nothing ends what a closed tab starts: Target.closeTarget has been through it, and the end of
// the connection only goes through the tabs that are open.
function isOpen(ctx: DispatchCtx, target: TargetState): boolean {
  return ctx.browser.targets.get(target.targetId) === target;
}

function navErrorText(err: unknown, aborted: boolean): string | null {
  if (aborted) return "net::ERR_ABORTED";
  const name = err instanceof Error ? err.name : "";
  const msg = err instanceof Error ? err.message : String(err);
  if (name === "AbortError" || /\baborted\b/i.test(msg)) return "net::ERR_ABORTED";
  if (name === "InvalidRedirectError") return "net::ERR_INVALID_REDIRECT";
  if (/refused|ECONNREFUSED|network connection lost/i.test(msg)) {
    return "net::ERR_CONNECTION_REFUSED";
  }
  if (/ENOTFOUND|name not resolved|could not resolve|dns/i.test(msg)) {
    return "net::ERR_NAME_NOT_RESOLVED";
  }
  return null;
}

function targetSessions(
  target: TargetState,
  fallback: string | undefined,
): Array<string | undefined> {
  const out = new Set<string | undefined>();
  for (const s of target.sessions) out.add(s);
  out.add(fallback ? fallback : undefined);
  return Array.from(out);
}

function targetSessionsNetwork(
  target: TargetState,
  fallback: string | undefined,
): Array<string | undefined> {
  if (target.sessions.size > 0) {
    return Array.from(target.sessions);
  }
  return [fallback ? fallback : undefined];
}

// Chrome announces a renderer-initiated navigation before the input that started it replies, and
// chrome-devtools-mcp waits for a click's page only when frameStartedNavigating comes first.
export function emitInputNavigationStarted(
  ctx: DispatchCtx,
  target: TargetState,
  nav: { url: string; loaderId: string; reason: Protocol.Page.ClientNavigationReason },
  sessionId: string | undefined,
): void {
  const frameId = target.frameId;
  for (const s of targetSessions(target, sessionId)) {
    ctx.emit({
      method: "Page.frameRequestedNavigation",
      params: { frameId, reason: nav.reason, url: nav.url, disposition: "currentTab" },
      sessionId: s,
    });
    ctx.emit({
      method: "Page.frameStartedNavigating",
      params: {
        frameId,
        url: nav.url,
        loaderId: nav.loaderId,
        navigationType: "differentDocument",
      },
      sessionId: s,
    });
  }
}

function emitHistoryNavigationStarted(
  ctx: DispatchCtx,
  target: TargetState,
  url: string,
  sessionId: string | undefined,
): void {
  const { frameId, loaderId } = target;
  for (const s of targetSessions(target, sessionId)) {
    ctx.emit({
      method: "Page.frameStartedNavigating",
      params: { frameId, url, loaderId, navigationType: "historyDifferentDocument" },
      sessionId: s,
    });
  }
}

function emitFrameStartedLoading(
  ctx: DispatchCtx,
  target: TargetState,
  frame: FrameState,
  sessionId: string | undefined,
): void {
  for (const s of targetSessions(target, sessionId)) {
    ctx.emit({
      method: "Page.frameStartedLoading",
      params: { frameId: frame.frameId },
      sessionId: s,
    });
  }
}

function emitFrameNavigated(
  ctx: DispatchCtx,
  target: TargetState,
  frame: FrameState,
  sessionId: string | undefined,
): void {
  if (frame.frameId === target.frameId) {
    emitContextsCleared(ctx, target, sessionId);
  }
  const params: Protocol.Page.FrameNavigatedEvent = {
    frame: makeFrameInfo(frame, target.frames, target.crossOriginIsolated === true),
    type: "Navigation",
  };
  for (const s of targetSessions(target, sessionId)) {
    ctx.emit({
      method: "Page.frameNavigated",
      params,
      sessionId: s,
    });
  }
}

// A client can still use an id it had just before a navigation. Older ones are no longer told
// apart from ids that never were, which gives an error too.
function retireContextId(target: TargetState, id: number): void {
  const MAX_RETIRED_CONTEXT_IDS = 100;
  if (id <= 0) return;
  const retired = (target.retiredContextIds ??= new Set());
  retired.add(id);
  const [oldest] = retired;
  if (oldest !== undefined && retired.size > MAX_RETIRED_CONTEXT_IDS) retired.delete(oldest);
}

function emitContextsCleared(
  ctx: DispatchCtx,
  target: TargetState,
  sessionId: string | undefined,
): void {
  if (target.defaultContextId === 0) return;
  target.defaultContextId = 0;
  for (const w of target.isolatedWorlds ?? []) {
    retireContextId(target, w.id);
    w.id = 0;
  }
  // The child frames went with the document, and the next one's have other ids, so their worlds
  // would only pile up in a tab that navigates often.
  target.isolatedWorlds = target.isolatedWorlds?.filter((w) => target.frames.has(w.frameId));
  for (const s of targetSessions(target, sessionId)) {
    ctx.emit({ method: "Runtime.executionContextsCleared", sessionId: s });
  }
}

export function emitFrameDclComplete(
  ctx: DispatchCtx,
  target: TargetState,
  frame: FrameState,
  sessionId: string | undefined,
): void {
  const ts = Date.now() / MILLISECONDS_PER_SECOND;
  const sessions = targetSessions(target, sessionId);
  for (const name of ["init", "DOMContentLoaded"] as const) {
    const params: Protocol.Page.LifecycleEventEvent = {
      frameId: frame.frameId,
      loaderId: frame.loaderId,
      name,
      timestamp: ts,
    };
    for (const s of sessions) {
      ctx.emit({
        method: "Page.lifecycleEvent",
        params,
        sessionId: s,
      });
    }
  }
  if (frame.parentFrameId === null) {
    for (const s of sessions) {
      ctx.emit({
        method: "Page.domContentEventFired",
        params: { timestamp: ts },
        sessionId: s,
      });
    }
  }
  frame.lifecycle = "dcl";
}

export function emitFrameLoadComplete(
  ctx: DispatchCtx,
  target: TargetState,
  frame: FrameState,
  sessionId: string | undefined,
): void {
  const ts = Date.now() / MILLISECONDS_PER_SECOND;
  const sessions = targetSessions(target, sessionId);
  const params: Protocol.Page.LifecycleEventEvent = {
    frameId: frame.frameId,
    loaderId: frame.loaderId,
    name: "load",
    timestamp: ts,
  };
  for (const s of sessions) {
    ctx.emit({
      method: "Page.lifecycleEvent",
      params,
      sessionId: s,
    });
  }
  if (frame.parentFrameId === null) {
    target.lastLoadAt = Date.now();
    for (const s of sessions) {
      ctx.emit({
        method: "Page.loadEventFired",
        params: { timestamp: ts },
        sessionId: s,
      });
    }
  }
  for (const s of sessions) {
    ctx.emit({
      method: "Page.frameStoppedLoading",
      params: { frameId: frame.frameId },
      sessionId: s,
    });
  }
  if (frame.parentFrameId === null) {
    scheduleNetworkIdleEmit(ctx, target, frame, sessions);
  }
  frame.lifecycle = "load";
}

function scheduleLoadCompleteEmit(
  ctx: DispatchCtx,
  target: TargetState,
  sessionId: string | undefined,
  armedIframeGate = false,
): void {
  const pageScript = target.pageScript;
  if (!pageScript) return;
  if (typeof (pageScript as { awaitLoad?: unknown }).awaitLoad !== "function") {
    emitFrameLoadComplete(ctx, target, mainFrame(target), sessionId);
    return;
  }
  const generationAtSchedule = target.navigateGeneration;
  const urlAtSchedule = target.pageScriptUrl;
  const browser = ctx.browser;
  const work = (async () => {
    const iframeWaits: Promise<void>[] = [];
    const installWaits: Promise<void>[] = [];
    for (const f of target.frames.values()) {
      if (f.parentFrameId === null) continue;
      if (!f.pendingLoad) continue;
      let markInstalled: () => void = () => {};
      if (frameGatesLoadEvent(f)) {
        installWaits.push(
          new Promise<void>((resolve) => {
            markInstalled = resolve;
          }),
        );
      }
      iframeWaits.push(
        f.pendingLoad
          .catch(() => {})
          .then(async () => {
            const ps = target.pageScript;
            let removed = false;
            try {
              if (
                browser.wsClosing ||
                target.navigateGeneration !== generationAtSchedule ||
                f.detached
              ) {
                releaseFrameDom(f);
                return;
              }
              if (
                ps &&
                typeof (ps as { installIframeContent?: unknown }).installIframeContent ===
                  "function"
              ) {
                const crossOrigin =
                  !!f.url && f.url !== "about:blank" && frameFacadeIsCrossOrigin(f);
                // A cross-origin facade has no document to install, so skip the serialization.
                let html = "";
                if (f.dom && !crossOrigin) {
                  try {
                    html = f.dom.snapshotHTML(0);
                  } catch {}
                }
                try {
                  const installed = await ps.installIframeContent({
                    frameId: f.frameId,
                    ownerBackendNodeId: f.ownerBackendNodeId,
                    html,
                    url: f.url,
                    baseUrl: isSrcdocUrl(f.url) ? f.baseUrl : f.url,
                    failed: !f.dom,
                    mimeType: f.mimeType,
                    crossOrigin,
                    sandbox: f.sandbox,
                    doctype: childFrameDoctypes.get(f) ?? null,
                  });
                  // The page only knows its own iframes, not the ones of a document in a frame.
                  removed = installed?.ok === false && f.parentFrameId === target.frameId;
                } catch (err) {
                  console.warn(
                    "[kitesurf-iframe] installIframeContent failed for " + f.url + ":",
                    err instanceof Error ? err.message : String(err),
                  );
                }
              }
              releaseFrameDom(f);
            } finally {
              markInstalled();
            }
            if (removed) {
              if (target.frames.get(f.frameId) === f) detachFrame(ctx, target, f, sessionId);
              return;
            }
            if (f.url && f.url !== "about:blank" && frameNeedsIsolate(f) && ps) {
              await spawnOopifPipeline(ctx, target, f);
            } else if (ps) {
              announceParentHostedFrameContext(ctx, target, f);
            }
            emitChildFrameDclLoad(ctx, target, f, sessionId);
          }),
      );
    }
    if (armedIframeGate) {
      void Promise.all(installWaits)
        .then(() => {
          if (browser.wsClosing || target.navigateGeneration !== generationAtSchedule) {
            return;
          }
          const ps = target.pageScript;
          return ps?.iframeInstallsSettled?.();
        })
        .catch(() => {});
    }
    let summary: Partial<LoadCompletion> = {};
    const summaryWait = traceSpan(ctx.env.HOST_TRACER, "navigate.await_load", async (sp) => {
      const s = await pageScript.awaitLoad();
      if (sp && typeof s.sentAt === "number") {
        const recvAt = Date.now();
        sp.setTags({
          reply_transit_ms: recvAt - s.sentAt,
          ...(typeof s.readyAt === "number" ? { summary_queue_ms: s.sentAt - s.readyAt } : {}),
          outbound_inflight_at_recv: getOutboundInflight(ctx.connectionId),
        });
      }
      return s;
    })
      .then((s) => {
        summary = s;
      })
      .catch((err) => {
        console.warn(
          "[kitesurf-nav] awaitLoad threw (firing load lifecycle anyway):",
          err instanceof Error ? err.message : String(err),
        );
      });
    drivePageTasks(ctx, target, summaryWait);
    await Promise.all([summaryWait, ...iframeWaits]);
    if (browser.wsClosing) return;
    const sameHotSwappedDocument =
      typeof pageScript.isolateStamp === "string" &&
      pageScript.isolateStamp.length > 0 &&
      target.pageScript?.isolateStamp === pageScript.isolateStamp;
    if (
      target.navigateGeneration !== generationAtSchedule ||
      (target.pageScript !== pageScript && !sameHotSwappedDocument)
    ) {
      return;
    }
    if (target.diagSpans) {
      target.diagSpans.settleFromSummary(summary.phases ?? {});
      target.diagSpans.closeAll("load-complete");
      target.diagSpans = null;
    }
    if (summary.cookieWrites && summary.cookieWrites.length > 0 && urlAtSchedule) {
      for (const raw of summary.cookieWrites) {
        jarForTarget(ctx, target).setFromDocumentCookie(urlAtSchedule, raw);
      }
    }
    if (summary.console && summary.console.length > 0) {
      emitCapturedConsole(ctx, target, summary.console, sessionId);
    }
    if (summary.exceptions && summary.exceptions.length > 0) {
      emitCapturedExceptions(ctx, target, summary.exceptions, sessionId);
    }
    if (summary.cdpMutations && summary.cdpMutations.length > 0) {
      emitMutations(ctx, target, summary.cdpMutations);
    }
    if (summary.phases) {
      target.lastNavigatePhases = {
        ...(target.lastNavigatePhases ?? {}),
        ...summary.phases,
      };
    }
    try {
      await reconcileTools(ctx, target);
    } catch (err) {
      console.warn(
        "kitesurf: WebMCP reconcile failed:",
        err instanceof Error ? err.message : String(err),
      );
    }
    emitFrameLoadComplete(ctx, target, mainFrame(target), sessionId);
  })();
  ctx.ctx.waitUntil(work);
}

const backgroundDrainInFlight = new WeakSet<TargetState>();

export function pumpBackgroundEvents(ctx: DispatchCtx, target: TargetState): void {
  if (target.type !== "page") return;
  if (target.domEnabledSessions.size === 0) return;
  const pageScript = target.pageScript;
  if (!pageScript) return;
  drainInBackground(ctx, target, pageScript);
}

function drainInBackground(
  ctx: DispatchCtx,
  target: TargetState,
  pageScript: PageScriptStub,
): void {
  if (typeof pageScript.drainConsole !== "function") return;
  if (backgroundDrainInFlight.has(target)) return;
  backgroundDrainInFlight.add(target);
  const work = (async () => {
    try {
      await drainLiveDocument(ctx, target, pageScript);
    } catch {
    } finally {
      backgroundDrainInFlight.delete(target);
    }
  })();
  ctx.ctx.waitUntil(work);
}

// A page that keeps raising exceptions would set the drain rate from its own task rate, so a wake
// drains at most once per interval; one inside it, or during a drain, drains when that ends.
const WAKE_DRAIN_INTERVAL_MS = 100;
const wakeDrainNext = new WeakMap<TargetState, number>();
const wakeDrainQueued = new WeakSet<TargetState>();

function drainOnWake(ctx: DispatchCtx, target: TargetState, pageScript: PageScriptStub): void {
  if (wakeDrainQueued.has(target)) return;
  const wait = (wakeDrainNext.get(target) ?? 0) - Date.now();
  if (wait <= 0 && !backgroundDrainInFlight.has(target)) {
    wakeDrainNext.set(target, Date.now() + WAKE_DRAIN_INTERVAL_MS);
    drainInBackground(ctx, target, pageScript);
    return;
  }
  wakeDrainQueued.add(target);
  setTimeout(
    () => {
      wakeDrainQueued.delete(target);
      if (ctx.browser.wsClosing || target.pageScript !== pageScript) return;
      drainOnWake(ctx, target, pageScript);
    },
    Math.max(wait, WAKE_DRAIN_INTERVAL_MS / 4),
  );
}

// What a live document queued since it was last asked: its cookie writes go to the jar, and its
// console, exceptions and DOM changes to the CDP sessions. A replaced document's are dropped.
async function drainLiveDocument(
  ctx: DispatchCtx,
  target: TargetState,
  pageScript: PageScriptStub,
): Promise<void> {
  const summary = await pageScript.drainConsole();
  if (ctx.browser.wsClosing) return;
  if (target.pageScript !== pageScript) return;
  // target.url already names the next document while a navigate fetches it.
  const cookieUrl = target.pageScriptUrl;
  if (summary.cookieWrites && summary.cookieWrites.length > 0 && cookieUrl) {
    for (const raw of summary.cookieWrites) {
      jarForTarget(ctx, target).setFromDocumentCookie(cookieUrl, raw);
    }
  }
  if (summary.console && summary.console.length > 0) {
    emitCapturedConsole(ctx, target, summary.console, undefined);
  }
  if (summary.exceptions && summary.exceptions.length > 0) {
    emitCapturedExceptions(ctx, target, summary.exceptions, undefined);
  }
  if (summary.cdpMutations && summary.cdpMutations.length > 0) {
    emitMutations(ctx, target, summary.cdpMutations);
  }
  if (summary.documentReopened) {
    const { replayReopenedLifecycle } = await import("./runtime.ts");
    replayReopenedLifecycle(ctx, target, summary, undefined);
  }
}

const NAVIGATE_DRAIN_TIMEOUT_MS = 1_000;

// A page-started navigation reports the cookies its document stored before it, which the drain
// below cannot reach while that document's stub is still unpublished (page-script index.ts).
function applyReportedCookieWrites(
  ctx: DispatchCtx,
  target: TargetState,
  params: { readonly cookieWrites?: unknown },
  documentUrl: string,
): void {
  if (!Array.isArray(params.cookieWrites) || !documentUrl.startsWith("http")) return;
  for (const raw of params.cookieWrites as unknown[]) {
    if (typeof raw === "string") jarForTarget(ctx, target).setFromDocumentCookie(documentUrl, raw);
  }
}

// A page that stores a cookie and then navigates expects the request to carry it, as a challenge
// page that sets its token and reloads does. A document too busy to answer keeps its writes.
async function drainBeforeNavigate(ctx: DispatchCtx, target: TargetState): Promise<void> {
  const pageScript = target.pageScript;
  if (!pageScript || typeof pageScript.drainConsole !== "function") return;
  if (!target.pageScriptUrl?.startsWith("http")) return;
  const drained = drainLiveDocument(ctx, target, pageScript).catch(() => {});
  await withTimeout(drained, NAVIGATE_DRAIN_TIMEOUT_MS, "drain before navigate").catch(() => {});
}

const PUMP_TASKS_TIMEOUT_MS = 5_000;
const GALE_HARVEST_TICKS = 200;
const GALE_SETTLE_QUIET_TICKS = 5;
const GALE_JS_WARMUP_TICKS = 25;
const GALE_JS_LEARN_TICKS = 15;
const GALE_HOT_SWAP_CHUNK_BYTES = 1024 * 1024;
// newPs runs in a separate isolate; the canary pumpTasks frame rolls back on an Edge restore OOM.
const GALE_HOT_SWAP_MAX_MEM_BYTES = 256 * 1024 * 1024;
const GALE_JS_COMPILE_BITS = 15 | (120 << 20);
const GALE_HOT_SWAP_RPC_TIMEOUT_MS = 15_000;
const galeHarvestTicks = new WeakMap<TargetState, { generation: number; remaining: number }>();
const galeHotSwappedGen = new WeakMap<TargetState, number>();

interface GaleSettleState {
  generation: number;
  seenEmitted: boolean;
  quietTicks: number;
  postLoadTicks: number;
  jsQuietTicks: number;
  jsStatsTicks: number;
  loggedAttached: boolean;
}

const galeSettleStates = new WeakMap<TargetState, GaleSettleState>();

// Waits for shader emits to go quiet across ticks before hot-swapping, so late XHR shaders
// reach the cache instead of triggering an early swap with a partial shader set.
function galeSettleStateFor(target: TargetState, generation: number): GaleSettleState {
  let state = galeSettleStates.get(target);
  if (!state || state.generation !== generation) {
    state = {
      generation,
      seenEmitted: false,
      quietTicks: 0,
      postLoadTicks: 0,
      jsQuietTicks: 0,
      jsStatsTicks: 0,
      loggedAttached: false,
    };
    galeSettleStates.set(target, state);
  }
  return state;
}

// Re-binds the document's Web Storage copies to the hot-swapped isolate; their old stub dies.
export function retargetStorageCopiesForHotSwap(
  ctx: DispatchCtx,
  target: TargetState,
  newPs: PageScriptStub,
  generation: number,
  url: string,
): { local?: StorageCopy; session?: StorageCopy } {
  const lsOrigin = localStorageOrigin(url);
  if (!lsOrigin) return {};
  const bind = (storage: LocalStorage): StorageCopy => {
    let found: StorageCopy | undefined;
    for (const copy of liveCopies(storage, lsOrigin)) {
      if (copy.target !== target || copy.generation !== generation) continue;
      found ??= copy;
      (copy as unknown as { stub: PageScriptStub }).stub = newPs;
    }
    if (found) return found;
    return new StorageCopy(
      ctx.browser.targets,
      target,
      generation,
      newPs,
      storage,
      lsOrigin,
      url,
    );
  };
  return {
    local: bind(localStorageForTarget(ctx, target)),
    session: bind(sessionStorageForTarget(ctx, target)),
  };
}

// Transfers host-side WebAssembly handles and linear memories from oldPs into newPs.
async function restoreWasmStateForHotSwap(
  ctx: DispatchCtx,
  target: TargetState,
  oldPs: PageScriptStub,
  newPs: PageScriptStub,
  generation: number,
  wasmSnap: QueryDomResult<"snapshotWasmState">,
): Promise<number> {
  const memories = Array.isArray(wasmSnap.memories) ? wasmSnap.memories : [];
  const began = await withTimeout(
    stubQueryDom(newPs, "beginWasmRestore", {
      nextId: typeof wasmSnap.nextId === "number" ? wasmSnap.nextId : 1,
      records: Array.isArray(wasmSnap.records) ? wasmSnap.records : [],
      memories,
      globals: Array.isArray(wasmSnap.globals) ? wasmSnap.globals : [],
      tables: Array.isArray(wasmSnap.tables) ? wasmSnap.tables : [],
      tableFns: Array.isArray(wasmSnap.tableFns) ? wasmSnap.tableFns : [],
    }),
    GALE_HOT_SWAP_RPC_TIMEOUT_MS,
    "gale hot-swap beginWasmRestore",
  );
  if (!began || began.ok === false) {
    throw new Error(began?.error || "beginWasmRestore failed");
  }
  let copiedWasmBytes = 0;
  for (const mem of memories) {
    let off = 0;
    while (off < mem.byteLength) {
      const length = Math.min(GALE_HOT_SWAP_CHUNK_BYTES, mem.byteLength - off);
      const chunk = await withTimeout(
        stubQueryDom(oldPs, "readWasmMemoryChunk", { key: mem.key, offset: off, length }),
        GALE_HOT_SWAP_RPC_TIMEOUT_MS,
        "gale hot-swap readWasmMemoryChunk",
      );
      if (chunk?.zero === true) {
        off += typeof chunk.length === "number" && chunk.length > 0 ? chunk.length : length;
        continue;
      }
      const bytes = chunk?.bytes;
      if (!(bytes instanceof Uint8Array) || bytes.byteLength === 0) {
        throw new Error(`readWasmMemoryChunk returned no bytes for ${mem.key} at ${off}`);
      }
      if (
        ctx.browser.wsClosing ||
        target.navigateGeneration !== generation ||
        target.pageScript !== oldPs
      ) {
        throw new Error("superseded during wasm memory copy");
      }
      const written = await withTimeout(
        stubQueryDom(newPs, "writeWasmMemoryChunk", { key: mem.key, offset: off, bytes }),
        GALE_HOT_SWAP_RPC_TIMEOUT_MS,
        "gale hot-swap writeWasmMemoryChunk",
      );
      if (written && written.ok === false) {
        throw new Error(written.error || `writeWasmMemoryChunk failed for ${mem.key} at ${off}`);
      }
      copiedWasmBytes += bytes.byteLength;
      off += bytes.byteLength;
    }
  }
  const finished = await withTimeout(
    stubQueryDom(newPs, "finishWasmRestore", { memories }),
    GALE_HOT_SWAP_RPC_TIMEOUT_MS,
    "gale hot-swap finishWasmRestore",
  );
  if (finished && finished.ok === false) {
    throw new Error(finished.error || "finishWasmRestore failed");
  }
  return copiedWasmBytes;
}

export interface HotSwapResult {
  swapped: boolean;
  reason?: string;
  memBytes?: number;
  copiedBytes?: number;
  reattached?: number;
  jsLinked?: boolean;
  jsEntries?: number;
  wasmHandles?: number;
  copiedWasmBytes?: number;
  ms: number;
}

// Moves a live page's Wasm linear memory into a fresh isolate pre-loaded with its Gale AOT
// shaders, reattaches them to the restored WebGL programs, and swaps the target's stub. Runs
// at most once per navigation unless `force` is set, and never fails the old isolate on error.
export async function hotSwapGalePageScript(
  ctx: DispatchCtx,
  target: TargetState,
  oldPs: PageScriptStub,
  origin: string,
  opts?: { includeJs?: boolean; force?: boolean },
): Promise<HotSwapResult> {
  const started = Date.now();
  const fail = (reason: string): HotSwapResult => ({
    swapped: false,
    reason,
    ms: Date.now() - started,
  });
  if (ctx.env.KITESURF_DROP_V8 !== "1") return fail("KITESURF_DROP_V8 is not enabled");
  const force = opts?.force === true;
  if (!origin && !force) return fail("no origin");
  const generation = target.navigateGeneration;
  if (target.pageScript !== oldPs) return fail("superseded");
  if (!force && galeHotSwappedGen.get(target) === generation) return fail("already swapped");
  const hasShaders = origin ? hasCachedGaleShaders(origin) : false;
  const includeJs = opts?.includeJs === true;
  if (!hasShaders && !includeJs && !force) return fail("nothing to hot-swap");
  if (!force) galeHotSwappedGen.set(target, generation);
  const originLabel = origin || "opaque";
  let newPs: PageScriptStub | null = null;
  let swapped = false;
  try {
    if (ctx.browser.wsClosing) return fail("connection closing");
    const meta = await withTimeout(
      stubQueryDom(oldPs, "snapshotMemoryMeta", {}),
      GALE_HOT_SWAP_RPC_TIMEOUT_MS,
      "gale hot-swap snapshotMemoryMeta",
    );
    const metaInFlight =
      (typeof meta.inFlightLoads === "number" ? meta.inFlightLoads : 0) +
      ctx.browser.networkEvents.getInFlight();
    const metaOpenSockets = typeof meta.openSockets === "number" ? meta.openSockets : 0;
    const metaWasmHandles = typeof meta.wasmHandles === "number" ? meta.wasmHandles : 0;
    const metaCryptoKeys = typeof meta.cryptoKeys === "number" ? meta.cryptoKeys : 0;
    // Host-side WebCrypto handles live in worker.js JS maps outside Wasm linear memory.
    if (metaCryptoKeys > 0) {
      console.log(
        `[gale-aot] skipping live hot-swap origin=${originLabel} cryptoKeys=${metaCryptoKeys}`,
      );
      return fail(`cryptoKeys=${metaCryptoKeys}`);
    }
    if (metaInFlight > 0 || metaOpenSockets > 0 || meta.pageLoaded === false) {
      if (!force) galeHotSwappedGen.delete(target);
      return fail(
        `busy (inFlight=${metaInFlight} openSockets=${metaOpenSockets} pageLoaded=${meta.pageLoaded !== false})`,
      );
    }
    let memBytes =
      typeof meta.memBytes === "number" && Number.isFinite(meta.memBytes)
        ? Math.max(0, Math.floor(meta.memBytes))
        : 0;
    if (memBytes <= 0) {
      if (!force) galeHotSwappedGen.delete(target);
      return fail("empty memory");
    }
    if (!force && memBytes > GALE_HOT_SWAP_MAX_MEM_BYTES) return fail("memory exceeds cap");
    let wasmSnap: QueryDomResult<"snapshotWasmState"> | null = null;
    if (metaWasmHandles > 0) {
      const snap = await withTimeout(
        stubQueryDom(oldPs, "snapshotWasmState", {}),
        GALE_HOT_SWAP_RPC_TIMEOUT_MS,
        "gale hot-swap snapshotWasmState",
      );
      if (!snap || snap.ok !== true) {
        const reason = snap?.reason ?? "unsupported";
        console.log(
          `[gale-aot] skipping live hot-swap origin=${originLabel} ` +
            `wasmHandles=${metaWasmHandles} reason=${reason}`,
        );
        return fail(`wasm: ${reason}`);
      }
      wasmSnap = snap;
    }
    let galeJs: { wasm: Uint8Array; entries: number } | null = null;
    let galeJsMeta: Uint8Array | undefined;
    if (includeJs) {
      const preMemMiB = (memBytes / (1024 * 1024)).toFixed(2);
      try {
        const compiled = await withTimeout(
          stubQueryDom(oldPs, "compileGaleJs", { bits: GALE_JS_COMPILE_BITS }),
          GALE_HOT_SWAP_RPC_TIMEOUT_MS,
          "gale hot-swap compileGaleJs",
        );
        if (typeof compiled?.memBytes === "number" && Number.isFinite(compiled.memBytes)) {
          memBytes = Math.max(memBytes, Math.floor(compiled.memBytes));
        }
        const postMemMiB = (memBytes / (1024 * 1024)).toFixed(2);
        const entries = typeof compiled?.entries === "number" ? compiled.entries : 0;
        if (
          compiled?.ok !== false &&
          entries > 0 &&
          compiled?.wasm instanceof Uint8Array &&
          compiled.wasm.byteLength > 0 &&
          compiled?.meta instanceof Uint8Array &&
          compiled.meta.byteLength > 0
        ) {
          galeJs = { wasm: compiled.wasm, entries };
          galeJsMeta = compiled.meta;
          console.log(
            `[gale-js] compiled origin=${origin} entries=${entries} ` +
              `wasmKiB=${(compiled.wasm.byteLength / 1024).toFixed(1)} ` +
              `metaKiB=${(compiled.meta.byteLength / 1024).toFixed(1)} ` +
              `ms=${compiled.compileMs ?? 0} memMiB=${preMemMiB}->${postMemMiB}`,
          );
          if (typeof compiled.log === "string" && compiled.log) {
            const lines = compiled.log.trim().split("\n");
            console.log(`[gale-js] log (${lines.length} lines):\n${lines.slice(0, 20).join("\n")}`);
          }
        } else if (compiled?.error) {
          console.warn(
            `[gale-js] compile failed origin=${origin}: ${compiled.error} memMiB=${preMemMiB}->${postMemMiB}`,
          );
        } else {
          console.log(
            `[gale-js] compiled origin=${origin} entries=0 ms=${compiled?.compileMs ?? 0} memMiB=${preMemMiB}->${postMemMiB}`,
          );
        }
      } catch (err) {
        console.warn(
          `[gale-js] compile error origin=${origin}: ${err instanceof Error ? err.message : String(err)}`,
        );
      }
    }
    if (!hasShaders && !galeJs && !force) return fail("no shaders or compiled JS entries");
    const totalMemBytes =
      memBytes + (typeof wasmSnap?.totalMemoryBytes === "number" ? wasmSnap.totalMemoryBytes : 0);
    if (!force && totalMemBytes > GALE_HOT_SWAP_MAX_MEM_BYTES) {
      console.warn(
        `[gale-aot] skipping live hot-swap origin=${originLabel} ` +
          `memMiB=${(totalMemBytes / (1024 * 1024)).toFixed(2)} exceeds cap`,
      );
      return fail(`memMiB=${(totalMemBytes / (1024 * 1024)).toFixed(2)} exceeds cap`);
    }
    if (
      ctx.browser.wsClosing ||
      target.navigateGeneration !== generation ||
      target.pageScript !== oldPs
    ) {
      return fail("superseded");
    }
    const url =
      typeof meta.url === "string" && meta.url ? meta.url : (target.pageScriptUrl ?? target.url);
    newPs = createWaveWindHotSwapStub({
      env: ctx.env,
      ctx: ctx.ctx,
      key: {
        connectionId: ctx.connectionId,
        targetId: target.targetId,
        navigateGeneration: generation,
        cookieKey: cookieKeyFor(ctx.connectionId, target.browserContextId),
      },
      pageOrigin: origin,
      url,
      attributionHeaders: ctx.browser.attributionHeaders,
      mainLoaderId: target.pageScriptLoaderId ?? target.loaderId,
      extraHeaders: effectiveExtraHeaders(target),
      capOverrides: ctx.browser.isolateCapOverrides,
      sandboxOutbound: ctx.browser.sandboxOutbound,
      isolateStamp: oldPs.isolateStamp,
      galeJs,
      wasmBake: wasmSnap ? (target.pageScriptWasmBake ?? null) : null,
      hotswapWasm: wasmSnap
        ? {
            extraModules: wasmSnap.extraModules,
            stripStartBakeUrls: wasmSnap.usedBakeUrls,
          }
        : null,
    });
    await withTimeout(
      stubQueryDom(newPs, "beginMemoryRestore", {
        memBytes,
        url,
        seq: typeof meta.seq === "number" ? meta.seq : 0,
        timerClockAt: typeof meta.timerClockAt === "number" ? meta.timerClockAt : Date.now(),
        smoothFrameMs: typeof meta.smoothFrameMs === "number" ? meta.smoothFrameMs : 33,
        ticksSinceClockMove:
          typeof meta.ticksSinceClockMove === "number" ? meta.ticksSinceClockMove : 0,
        width: typeof meta.width === "number" ? meta.width : 1280,
        height: typeof meta.height === "number" ? meta.height : 720,
      }),
      GALE_HOT_SWAP_RPC_TIMEOUT_MS,
      "gale hot-swap beginMemoryRestore",
    );
    let offset = 0;
    let copiedBytes = 0;
    while (offset < memBytes) {
      const length = Math.min(GALE_HOT_SWAP_CHUNK_BYTES, memBytes - offset);
      const chunk = await withTimeout(
        stubQueryDom(oldPs, "readMemoryChunk", { offset, length }),
        GALE_HOT_SWAP_RPC_TIMEOUT_MS,
        "gale hot-swap readMemoryChunk",
      );
      if (chunk?.zero === true) {
        const skip = typeof chunk.length === "number" && chunk.length > 0 ? chunk.length : length;
        offset += skip;
        continue;
      }
      const bytes = chunk?.bytes;
      if (!(bytes instanceof Uint8Array) || bytes.byteLength === 0) {
        throw new Error(`readMemoryChunk returned no bytes at offset ${offset}`);
      }
      if (
        ctx.browser.wsClosing ||
        target.navigateGeneration !== generation ||
        target.pageScript !== oldPs
      ) {
        throw new Error("superseded during memory copy");
      }
      const written = await withTimeout(
        stubQueryDom(newPs, "writeMemoryChunk", { offset, bytes }),
        GALE_HOT_SWAP_RPC_TIMEOUT_MS,
        "gale hot-swap writeMemoryChunk",
      );
      if (written && written.ok === false) {
        throw new Error(written.error || `writeMemoryChunk failed at offset ${offset}`);
      }
      copiedBytes += bytes.byteLength;
      offset += bytes.byteLength;
    }
    let copiedWasmBytes = 0;
    if (wasmSnap) {
      copiedWasmBytes = await restoreWasmStateForHotSwap(
        ctx,
        target,
        oldPs,
        newPs,
        generation,
        wasmSnap,
      );
    }
    const restored = await withTimeout(
      stubQueryDom(newPs, "finishMemoryRestore", galeJsMeta ? { galeJsMeta } : {}),
      GALE_HOT_SWAP_RPC_TIMEOUT_MS,
      "gale hot-swap finishMemoryRestore",
    );
    const reattached = typeof restored?.reattached === "number" ? restored.reattached : 0;
    const jsLinked = restored?.jsLinked === true;
    const jsEntries = typeof restored?.jsEntries === "number" ? restored.jsEntries : 0;
    if ((restored && restored.ok === false) || (!force && reattached <= 0 && !jsLinked)) {
      throw new Error(
        restored?.error ||
          `finishMemoryRestore attached ${reattached} shaders (jsLinked=${jsLinked}); keeping old isolate`,
      );
    }
    // Run one canary frame on the restored isolate before retiring the live one so an Edge OOM
    // or Gale shader trap falls back cleanly instead of leaving a black viewport.
    await withTimeout(
      stubQueryDom(newPs, "pumpTasks", { nowMs: Date.now() } as QueryDomArgs<"pumpTasks">),
      GALE_HOT_SWAP_RPC_TIMEOUT_MS,
      "gale hot-swap canary pumpTasks",
    );
    if (
      ctx.browser.wsClosing ||
      target.navigateGeneration !== generation ||
      target.pageScript !== oldPs
    ) {
      throw new Error("superseded after memory restore");
    }
    if (target.scriptExecutionDisabled) {
      try {
        await stubQueryDom(newPs, "setScriptExecutionDisabled", { disabled: true });
      } catch {}
    }
    if (target.layoutMode && target.layoutMode !== "full") {
      try {
        await stubQueryDom(newPs, "setLayoutMode", { mode: target.layoutMode });
      } catch {}
    }
    if (target.domEnabledSessions.size > 0) {
      try {
        await stubQueryDom(newPs, "setCdpDomActive", { active: true });
      } catch {}
    }
    const previousLease = target.pageScriptLease;
    target.pageScript = newPs;
    target.pageScriptLease = null;
    previousLease?.release();
    target.pageScriptLease = ctx.browser.workerBudget.acquire("pageScript");
    target.blankReady = null;
    swapped = true;
    void retireStub(
      { pageScript: oldPs },
      "closeTarget",
      "gale-aot: live hot-swap",
      { budget: ctx.browser.workerBudget },
    );
    const shared = retargetStorageCopiesForHotSwap(ctx, target, newPs, generation, url);
    installUpstreamEventHandler(ctx, target, newPs, generation, url, shared);
    const screencast = ctx.browser.screencasts.get(target.targetId);
    if (screencast) {
      screencast.lastRenderedMutationSeq = -1;
      screencast.paintDirty = true;
      screencast.wake?.();
    }
    wakeSceneStream(ctx.browser, target.targetId);
    const memMiB = (memBytes / (1024 * 1024)).toFixed(2);
    const copiedMiB = (copiedBytes / (1024 * 1024)).toFixed(2);
    const wasmInfo =
      metaWasmHandles > 0
        ? ` wasmHandles=${metaWasmHandles} wasmCopiedMiB=${(copiedWasmBytes / (1024 * 1024)).toFixed(2)}`
        : "";
    const elapsedMs = Date.now() - started;
    console.log(
      `[gale-aot] live hot-swap complete origin=${originLabel} memMiB=${memMiB} ` +
        `copiedMiB=${copiedMiB} ms=${elapsedMs} reattached=${reattached} ` +
        `jsLinked=${jsLinked} jsEntries=${jsEntries}${wasmInfo}`,
    );
    return {
      swapped: true,
      memBytes,
      copiedBytes,
      reattached,
      jsLinked,
      jsEntries,
      wasmHandles: metaWasmHandles,
      copiedWasmBytes,
      ms: elapsedMs,
    };
  } catch (err) {
    if (newPs && !swapped) {
      try {
        await disposeStub(
          newPs,
          { unload: "background", reason: "gale-aot: live hot-swap failed" },
          { budget: ctx.browser.workerBudget },
        );
      } catch {}
    }
    const reason = err instanceof Error ? err.message : String(err);
    console.warn(`[gale-aot] live hot-swap failed origin=${originLabel}: ${reason}`);
    return fail(reason);
  }
}

// On-demand CDP trigger (`Kitesurf.hotSwap`): drains any emitted shaders first, then swaps.
export async function hotSwapTargetNow(
  ctx: DispatchCtx,
  target: TargetState,
  opts?: { includeJs?: boolean; force?: boolean },
): Promise<HotSwapResult> {
  const ps = target.pageScript;
  if (!ps) return { swapped: false, reason: "no pageScript", ms: 0 };
  const origin = pageScriptOriginOf(target.pageScriptUrl ?? target.url);
  if (ctx.env.KITESURF_DROP_V8 === "1" && origin) {
    try {
      const done = await withTimeout(
        stubQueryDom(ps, "takeGaleEmitted", {}),
        PUMP_TASKS_TIMEOUT_MS,
        "takeGaleEmitted",
      );
      const emitted = Array.isArray(done?.emitted) ? done.emitted : [];
      if (emitted.length > 0) recordGaleShaders(origin, emitted);
    } catch {}
  }
  const includeJs =
    opts?.includeJs !== undefined ? opts.includeJs : ctx.env.KITESURF_JS_GALE !== "0";
  return hotSwapGalePageScript(ctx, target, ps, origin, {
    includeJs,
    force: opts?.force ?? true,
  });
}

export async function drainGaleEmitted(
  ctx: DispatchCtx,
  target: TargetState,
  ps: PageScriptStub,
  origin: string,
  remaining: number = GALE_HARVEST_TICKS,
): Promise<void> {
  if (ctx.env.KITESURF_DROP_V8 !== "1") return;
  const generation = target.navigateGeneration;
  let result: QueryDomResult<"takeGaleEmitted"> | null = null;
  try {
    result = await withTimeout(
      stubQueryDom(ps, "takeGaleEmitted", {}),
      PUMP_TASKS_TIMEOUT_MS,
      "takeGaleEmitted",
    );
  } catch {
    return;
  }
  if (!result) return;
  const done = result;
  const emitted = Array.isArray(done.emitted) ? done.emitted : [];
  const stats = done.stats && typeof done.stats === "object" ? done.stats : { attached: 0 };
  const added = recordGaleShaders(origin, emitted);
  const attached = typeof stats.attached === "number" ? stats.attached : 0;
  if (target.navigateGeneration !== generation) return;
  const settle = galeSettleStateFor(target, generation);
  if (added > 0) {
    settle.seenEmitted = true;
    settle.quietTicks = 0;
    console.log(`[gale-aot] origin=${origin} newlyCached=${added} stats=${JSON.stringify(stats)}`);
  } else if (attached > 0 && !settle.loggedAttached) {
    settle.loggedAttached = true;
    console.log(`[gale-aot] origin=${origin} newlyCached=0 stats=${JSON.stringify(stats)}`);
  }
  const inFlightLoads =
    (typeof done.inFlightLoads === "number" ? done.inFlightLoads : 0) +
    ctx.browser.networkEvents.getInFlight();
  const openSockets = typeof done.openSockets === "number" ? done.openSockets : 0;
  const cryptoKeys = typeof done.cryptoKeys === "number" ? done.cryptoKeys : 0;
  const pageLoaded = done.pageLoaded === true;
  const jsGaleEnabled = ctx.env.KITESURF_JS_GALE !== "0";
  const jsGaleReady = jsGaleEnabled && done.jsGaleReady === true;
  const jsGaleLearning = done.jsGaleLearning === true;
  const jsGaleLinked = done.jsGaleLinked === true;
  if (jsGaleLinked && typeof done.jsStats === "string" && done.jsStats) {
    settle.jsStatsTicks += 1;
    if (settle.jsStatsTicks === 30 || (remaining <= 1 && settle.jsStatsTicks < 30)) {
      console.log(
        `[gale-js] origin=${origin} stats=${done.jsStats.replace(/\s+/g, " ").trim()}`,
      );
    }
  }
  if (cryptoKeys > 0) {
    if ((settle.seenEmitted || jsGaleReady) && galeHotSwappedGen.get(target) !== generation) {
      galeHotSwappedGen.set(target, generation);
      console.log(
        `[gale-aot] skipping live hot-swap origin=${origin} cryptoKeys=${cryptoKeys}`,
      );
    }
    return;
  }
  const busy = inFlightLoads > 0 || openSockets > 0;
  if (pageLoaded && !busy) {
    settle.postLoadTicks += 1;
  } else if (busy) {
    settle.postLoadTicks = 0;
  }
  if (
    jsGaleReady &&
    !jsGaleLinked &&
    !jsGaleLearning &&
    pageLoaded &&
    !busy &&
    settle.postLoadTicks >= GALE_JS_WARMUP_TICKS &&
    target.pageScript === ps &&
    galeHotSwappedGen.get(target) !== generation
  ) {
    try {
      await withTimeout(
        stubQueryDom(ps, "startJsGaleLearn", {}),
        PUMP_TASKS_TIMEOUT_MS,
        "startJsGaleLearn",
      );
      settle.jsQuietTicks = 0;
    } catch {}
    return;
  }
  if (added === 0 && settle.seenEmitted && attached === 0 && pageLoaded && !busy) {
    settle.quietTicks += 1;
  } else if (busy) {
    settle.quietTicks = 0;
  }
  if (jsGaleReady && jsGaleLearning && !jsGaleLinked && pageLoaded && !busy) {
    settle.jsQuietTicks += 1;
  } else if (busy) {
    settle.jsQuietTicks = 0;
  }
  const jsWarmed =
    !jsGaleReady || jsGaleLinked || (jsGaleLearning && settle.jsQuietTicks >= GALE_JS_LEARN_TICKS);
  const shaderSwapReady =
    settle.seenEmitted &&
    attached === 0 &&
    ((settle.quietTicks >= GALE_SETTLE_QUIET_TICKS && jsWarmed) || remaining <= 1);
  const jsSwapReady =
    jsGaleReady &&
    jsGaleLearning &&
    !jsGaleLinked &&
    !settle.seenEmitted &&
    settle.jsQuietTicks >= GALE_JS_LEARN_TICKS;
  if (
    (shaderSwapReady || jsSwapReady) &&
    pageLoaded &&
    !busy &&
    target.pageScript === ps &&
    galeHotSwappedGen.get(target) !== generation
  ) {
    await hotSwapGalePageScript(ctx, target, ps, origin, {
      includeJs: jsGaleReady && jsGaleLearning && !jsGaleLinked,
    });
  }
}

// Drains shaders the drop-v8 wasm bridge emitted so the next isolate reuses them from cache.
async function harvestGaleEmitted(
  ctx: DispatchCtx,
  target: TargetState,
  ps: PageScriptStub,
): Promise<void> {
  if (ctx.env.KITESURF_DROP_V8 !== "1") return;
  if (target.pageScript !== ps) return;
  const generation = target.navigateGeneration;
  let state = galeHarvestTicks.get(target);
  if (!state || state.generation !== generation) {
    state = { generation, remaining: GALE_HARVEST_TICKS };
    galeHarvestTicks.set(target, state);
  }
  if (state.remaining <= 0) return;
  state.remaining -= 1;
  await drainGaleEmitted(
    ctx,
    target,
    ps,
    pageScriptOriginOf(target.pageScriptUrl ?? target.url),
    state.remaining,
  );
}

async function pumpPageTasks(
  ctx: DispatchCtx,
  target: TargetState,
  timeoutMs: number = PUMP_TASKS_TIMEOUT_MS,
  armWakeAfterSeq?: number,
  frameIntervalMs?: number,
): Promise<{
  seq: number;
  animating: boolean;
  pumped: number;
  idle: boolean;
  nextRafDelayMs?: number;
} | null> {
  const ps = target.pageScript;
  if (!ps) return null;
  try {
    // nowMs sits outside the QueryDom contract; WaveWind reads it for a fresh frame clock.
    const args: QueryDomArgs<"pumpTasks"> & { nowMs: number } = {
      armWakeAfterSeq,
      frameIntervalMs,
      nowMs: makeWallClock(ctx.env)(),
    };
    const r = await withTimeout(stubQueryDom(ps, "pumpTasks", args), timeoutMs, "pumpTasks");
    try {
      await harvestGaleEmitted(ctx, target, ps);
    } catch {}
    return {
      seq: typeof r?.seq === "number" ? r.seq : 0,
      animating: r?.animating === true,
      pumped: typeof r?.pumped === "number" ? r.pumped : 0,
      idle: r?.idle === true,
      nextRafDelayMs: r?.nextRafDelayMs,
    };
  } catch {
    return null;
  }
}

const DRIVE_IDLE_POLL_MS = 16;
const DRIVE_IDLE_STOP_MS = 1_000;
const DRIVE_MAX_MS = 15_000;

function drivePageTasks(ctx: DispatchCtx, target: TargetState, loaded: Promise<unknown>): void {
  const generation = target.navigateGeneration;
  const browser = ctx.browser;
  let isLoaded = false;
  void loaded.finally(() => {
    isLoaded = true;
  });
  const work = (async () => {
    const start = Date.now();
    let idleSince: number | null = null;
    while (Date.now() - start < DRIVE_MAX_MS) {
      if (
        browser.wsClosing ||
        target.navigateGeneration !== generation ||
        browser.screencasts.has(target.targetId)
      ) {
        return;
      }
      const r = await pumpPageTasks(ctx, target);
      if (!r || r.pumped < 0) return;
      if (r.pumped > 0) {
        idleSince = null;
        // workerd checks sockets and timers only once its ready queue drains, so back-to-back pump
        // RPCs would hold fetch responses and engine timers until the page idles. Yield a turn.
        await new Promise((resolve) => setTimeout(resolve, 0));
        continue;
      }
      idleSince ??= Date.now();
      if (isLoaded && Date.now() - idleSince >= DRIVE_IDLE_STOP_MS) return;
      await new Promise((resolve) => setTimeout(resolve, DRIVE_IDLE_POLL_MS));
    }
  })();
  ctx.ctx.waitUntil(work);
}

const NETWORK_IDLE_QUIET_MS = 500;
const NETWORK_IDLE_MAX_WAIT_MS = 5000;
const NETWORK_IDLE_POLL_MS = 50;

function scheduleNetworkIdleEmit(
  ctx: DispatchCtx,
  target: TargetState,
  frame: FrameState,
  sessions: ReadonlyArray<string | undefined>,
): void {
  const frameId = frame.frameId;
  const loaderId = frame.loaderId;
  const tracker = ctx.browser.networkEvents;
  const browser = ctx.browser;
  const work = (async () => {
    const start = Date.now();
    let quietSince: number | null = null;
    while (Date.now() - start < NETWORK_IDLE_MAX_WAIT_MS) {
      if (browser.wsClosing) return;
      const leftMs = NETWORK_IDLE_MAX_WAIT_MS - (Date.now() - start);
      if (leftMs <= 0) break;
      if (!browser.screencasts.has(target.targetId)) {
        await pumpPageTasks(ctx, target, Math.min(leftMs, PUMP_TASKS_TIMEOUT_MS));
      }
      if (browser.wsClosing) return;
      tracker.drain();
      const inFlight = tracker.getInFlight();
      if (inFlight === 0) {
        if (quietSince === null) {
          quietSince = Date.now();
        } else if (Date.now() - quietSince >= NETWORK_IDLE_QUIET_MS) {
          break;
        }
      } else {
        quietSince = null;
      }
      await new Promise((resolve) => setTimeout(resolve, NETWORK_IDLE_POLL_MS));
    }
    if (browser.wsClosing) return;
    const ts = Date.now() / MILLISECONDS_PER_SECOND;
    const params: Protocol.Page.LifecycleEventEvent = {
      frameId,
      loaderId,
      name: "networkIdle",
      timestamp: ts,
    };
    for (const s of sessions) {
      ctx.emit({
        method: "Page.lifecycleEvent",
        params,
        sessionId: s,
      });
    }
  })();
  ctx.ctx.waitUntil(work);
}

function emitNavigationLifecycle(
  ctx: DispatchCtx,
  target: TargetState,
  sessionId: string | undefined,
): void {
  emitFrameStartedLoading(ctx, target, mainFrame(target), sessionId);
  emitFrameNavigated(ctx, target, mainFrame(target), sessionId);
  // These documents register their frames but never load a child document.
  rebuildFrameTreeChildren(target, newChildFrameBudget());
  const childFrames = [...target.frames.values()].filter(
    (frame) => frame.parentFrameId !== null && frame.lifecycle === "init",
  );
  emitChildFrameAttachAndStart(
    ctx,
    target.frames,
    childFrames,
    targetSessions(target, sessionId),
    target.crossOriginIsolated === true,
  );
  for (const f of target.frames.values()) {
    if (f.parentFrameId === null) continue;
    f.readyState = "complete";
    emitChildFrameDclLoad(ctx, target, f, sessionId);
  }
  emitFrameDclComplete(ctx, target, mainFrame(target), sessionId);
  emitFrameLoadComplete(ctx, target, mainFrame(target), sessionId);
  emitDocumentUpdated(ctx, target, sessionId);
}

function emitDocumentUpdated(
  ctx: DispatchCtx,
  target: TargetState,
  sessionId: string | undefined,
): void {
  for (const s of targetSessions(target, sessionId)) {
    // The client drops its nodes and asks for the document again.
    frontendNodes(target, sessionKeyOf(s)).reset();
    ctx.emit({
      method: "DOM.documentUpdated",
      sessionId: s,
    });
  }
}

function withoutPlumbingHeaders(headers: Record<string, string>): Record<string, string> {
  const out: Record<string, string> = {};
  for (const [k, v] of Object.entries(headers)) {
    if (k.toLowerCase().startsWith("x-kitesurf-")) continue;
    out[k] = v;
  }
  return out;
}

function readSetCookieHeaders(resp: Response): string[] {
  const h = resp.headers as Headers & { getSetCookie?: () => string[] };
  if (typeof h.getSetCookie === "function") {
    try {
      return h.getSetCookie();
    } catch {}
  }
  const single = resp.headers.get("set-cookie");
  return single ? [single] : [];
}

// A document is cross-origin isolated only with COOP: same-origin and COEP: require-corp or
// credentialless. Any other combination, including a missing header, leaves it not isolated.
function crossOriginIsolatedFromHeaders(headers: Headers): boolean {
  const token = (name: string): string =>
    ((headers.get(name) ?? "").split(";")[0] ?? "").trim().toLowerCase();
  const coop = token("cross-origin-opener-policy");
  const coep = token("cross-origin-embedder-policy");
  return coop === "same-origin" && (coep === "require-corp" || coep === "credentialless");
}

const STYLE_CACHE_TTL_MS = 5 * 60 * 1000;

function readAttr(attributes: string[] | undefined, name: string): string | null {
  if (!attributes) return null;
  const lower = name.toLowerCase();
  for (let i = 0; i + 1 < attributes.length; i += 2) {
    const k = attributes[i];
    const v = attributes[i + 1];
    if (k !== undefined && v !== undefined && k.toLowerCase() === lower) return v;
  }
  return null;
}

interface ParsedNodeInfo {
  attributes?: string[];
  localName?: string;
  nodeName?: string;
}

function findStylesheetLinks(dom: DomHandle): Array<{ nodeId: number; href: string }> {
  let ids: Int32Array;
  try {
    ids = dom.querySelectorAll("link[rel='stylesheet']");
  } catch {
    return [];
  }
  const out: Array<{ nodeId: number; href: string }> = [];
  for (const id of ids) {
    if (id < 0) continue;
    const info = safeNodeInfo(dom, id);
    const href = readAttr(info?.attributes, "href");
    if (!href) continue;
    out.push({ nodeId: id, href });
  }
  return out;
}

function findIframes(dom: DomHandle): Array<{
  nodeId: number;
  src: string | null;
  srcdoc: string | null;
  sandbox: string | null;
  name: string | null;
  id: string | null;
  loading: string | null;
}> {
  let ids: Int32Array;
  try {
    ids = dom.querySelectorAll("iframe");
  } catch {
    return [];
  }
  const out: Array<{
    nodeId: number;
    src: string | null;
    srcdoc: string | null;
    sandbox: string | null;
    name: string | null;
    id: string | null;
    loading: string | null;
  }> = [];
  for (const id of ids) {
    if (id < 0) continue;
    const info = safeNodeInfo(dom, id);
    if (!info) continue;
    const src = readAttr(info.attributes, "src");
    const srcdoc = readAttr(info.attributes, "srcdoc");
    const sandbox = readAttr(info.attributes, "sandbox");
    const name = readAttr(info.attributes, "name");
    const idAttr = readAttr(info.attributes, "id");
    const loading = readAttr(info.attributes, "loading");
    out.push({
      nodeId: id,
      src: src ?? null,
      srcdoc: srcdoc ?? null,
      sandbox: sandbox ?? null,
      name: name ?? null,
      id: idAttr ?? null,
      loading: loading ?? null,
    });
  }
  return out;
}

function iframeDelaysLoadEvent(loading: string | null | undefined): boolean {
  return (loading ?? "").trim().toLowerCase() !== "lazy";
}

// A frame's active restrictions are its owner's sandbox attribute intersected with the embedding
// document's own active restrictions, so a nested frame can never regain a capability.
function childSandboxRestrictions(
  parent: SandboxRestrictions,
  ownerAttribute: string | null,
): SandboxRestrictions {
  return intersectSandbox(parent, parseSandboxAttribute(ownerAttribute));
}

function childFrameIsOpaque(frame: FrameState): boolean {
  return !frame.sandbox.sameOrigin;
}

// A child that needs its own execution context: cross-origin, script-bearing, or opaque. A
// script-disabled same-origin child keeps the parent-side document, as an unsandboxed one does.
function frameNeedsIsolate(frame: FrameState): boolean {
  return childFrameIsOpaque(frame) || frame.isCrossOrigin || frame.hasScript;
}

// The parent facade must not expose a document an isolate owns, and an opaque child has no
// same-origin document at all. srcdoc has no isolate, so its parent-side document stays visible.
function frameFacadeIsCrossOrigin(frame: FrameState): boolean {
  if (childFrameIsOpaque(frame) || frame.isCrossOrigin) return true;
  return frame.hasScript && !isSrcdocUrl(frame.url);
}

function childFrameUrl(src: string | null, srcdoc: string | null, baseUrl: string): string {
  if (srcdoc !== null) return "about:srcdoc";
  if (!src) return "about:blank";
  try {
    return new URL(src, baseUrl || undefined).toString();
  } catch {
    return "about:blank";
  }
}

// The base URL a frame's own document resolves relative URLs against. A srcdoc document inherits
// its embedder's base, and Page.Frame.url stays about:srcdoc.
function frameBaseUrl(frame: FrameState, fallback: string): string {
  return frame.baseUrl ?? frame.url ?? fallback;
}

// An iframe src resolves against its parent's document base URL, as the renderer resolves it.
// Rust's base differs from its document URL only when a <base href> applies.
function parentDocumentBaseUrl(dom: DomHandle, frameUrl: string): string {
  const base = dom.documentBaseURL();
  return base && base !== dom.baseURL() ? base : frameUrl;
}

function discoverChildFramesFor(
  target: TargetState,
  parentFrame: FrameState,
  parentDom: DomHandle,
  budget: ChildFrameBudget,
): FrameState[] {
  const baseUrl = parentDocumentBaseUrl(parentDom, frameBaseUrl(parentFrame, target.url));
  const iframes = findIframes(parentDom);
  const registered: FrameState[] = [];
  for (const ifr of iframes) {
    if (!admitChildFrame(budget, baseUrl)) break;
    const resolvedUrl = childFrameUrl(ifr.src, ifr.srcdoc, baseUrl);
    const childFrameId = mintFrameId();
    const childLoaderId = mintLoaderId();
    const isCrossOrigin =
      !resolvesToEmbedderOrigin(resolvedUrl) && originOf(resolvedUrl) !== originOf(target.url);
    const childFrame = makeChildFrameState({
      frameId: childFrameId,
      parentFrameId: parentFrame.frameId,
      loaderId: childLoaderId,
      url: resolvedUrl,
      sandbox: childSandboxRestrictions(parentFrame.sandbox, ifr.sandbox),
      srcdoc: ifr.srcdoc,
      baseUrl: ifr.srcdoc !== null ? baseUrl : resolvedUrl,
      name: ifr.name ?? "",
      ownerElementId: ifr.id ?? "",
      ownerBackendNodeId: ifr.nodeId,
      isCrossOrigin,
      delaysLoadEvent: iframeDelaysLoadEvent(ifr.loading),
    });
    target.frames.set(childFrameId, childFrame);
    childFrame.domBudget = budget;
    registered.push(childFrame);
  }
  return registered;
}

// Admits one child frame against the navigation's shared count before it is registered, so a
// byte-only cap cannot leave thousands of empty iframe entries behind.
function newChildFrameBudget(): ChildFrameBudget {
  return { frames: 0, bytes: 0, framesWarned: false, bytesWarned: false };
}

function admitChildFrame(budget: ChildFrameBudget, at: string): boolean {
  if (budget.frames < MAX_CHILD_FRAMES) {
    budget.frames += 1;
    return true;
  }
  if (!budget.framesWarned) {
    budget.framesWarned = true;
    console.warn(
      `[kitesurf-iframe] MAX_CHILD_FRAMES=${MAX_CHILD_FRAMES} reached at ${at}; ` +
        `further iframes not registered`,
    );
  }
  return false;
}

const OOPIF_POLL_TIMEOUT_MS = 10_000;

async function pollOopifFrames(ctx: DispatchCtx, target: TargetState): Promise<void> {
  const parentPs = target.pageScript;
  if (!parentPs) return;
  for (const f of target.frames.values()) {
    const child = f.pageScript;
    if (!child) {
      if (
        f.oopifBlocked &&
        !f.requestBlocked &&
        !f.detached &&
        !f.oopifSpawning &&
        ctx.browser.workerBudget.canSpawnOopif()
      ) {
        ctx.ctx.waitUntil(spawnOopifPipeline(ctx, target, f));
      }
      continue;
    }
    await pollOopifFrame(ctx, target, f, child, parentPs);
  }
}

const oopifPassInFlight = new WeakMap<TargetState, Promise<void>>();

function oopifPass(ctx: DispatchCtx, target: TargetState): Promise<void> {
  const existing = oopifPassInFlight.get(target);
  if (existing) return existing;
  const pass = (async () => {
    try {
      await pollOopifFrames(ctx, target);
    } finally {
      oopifPassInFlight.delete(target);
    }
  })();
  oopifPassInFlight.set(target, pass);
  return pass;
}

async function captureOopifFrames(
  ctx: DispatchCtx,
  target: TargetState,
  budgetMs: number,
): Promise<void> {
  const pass = oopifPass(ctx, target);
  if (budgetMs <= 0) {
    ctx.ctx.waitUntil(pass.catch(() => {}));
    return;
  }
  try {
    await withTimeout(pass, budgetMs, "oopif capture pass");
  } catch (err) {
    ctx.ctx.waitUntil(pass.catch(() => {}));
    console.warn(
      "[kitesurf-oopif] capture pass exceeded budget; capturing partial:",
      err instanceof Error ? err.message : String(err),
    );
  }
}

function pumpOopifFrames(ctx: DispatchCtx, target: TargetState): void {
  if (!target.pageScript) return;
  if (ctx.browser.wsClosing) return;
  if (oopifPassInFlight.has(target)) return;
  let anyChild = false;
  for (const f of target.frames.values()) {
    if (f.pageScript) {
      anyChild = true;
      break;
    }
  }
  if (!anyChild) return;
  ctx.ctx.waitUntil(oopifPass(ctx, target).catch(() => {}));
}

async function pollOopifFrame(
  ctx: DispatchCtx,
  target: TargetState,
  f: FrameState,
  child: PageScriptStub,
  parentPs: PageScriptStub,
): Promise<void> {
  try {
    const { recordAndRasterizeFrame } = await import("../eval/oopif-render.ts");
    const manager = getRendererManager(ctx, target);
    let res;
    try {
      res = await withTimeout(
        recordAndRasterizeFrame(manager, child, {
          raster: { format: "rgba", omitBackground: false },
          sinceSeq: f.lastRenderSeq,
        }),
        OOPIF_POLL_TIMEOUT_MS,
        "oopif recordAndRasterizeFrame",
      );
    } catch (err) {
      manager.dispose("oopif poll timed out");
      throw err;
    }
    if (!res.ok) {
      console.warn(`[kitesurf-oopif] poll re-render failed for ${f.url}: ${res.error}`);
      return;
    }
    if (res.bytes.length === 0) return;
    if (typeof res.width !== "number" || typeof res.height !== "number") {
      console.warn(`[kitesurf-oopif] poll re-render: rgba envelope missing dims for ${f.url}`);
      return;
    }
    if (ctx.browser.wsClosing) return;
    const rc = await withTimeout(
      parentPs.setFrameBitmap({
        ownerBackendNodeId: f.ownerBackendNodeId,
        width: res.width,
        height: res.height,
        rgba: res.bytes,
      }),
      OOPIF_POLL_TIMEOUT_MS,
      "oopif setFrameBitmap",
    );
    if (rc.ok) {
      f.lastRenderSeq = typeof res.seq === "number" ? res.seq : f.lastRenderSeq;
    } else {
      console.warn(
        `[kitesurf-oopif] poll setFrameBitmap rc=${rc.rc} for ${f.url}${rc.error ? ": " + rc.error : ""}`,
      );
    }
  } catch (err) {
    console.warn(
      `[kitesurf-oopif] poll threw for ${f.url}:`,
      err instanceof Error ? err.message : String(err),
    );
  }
}

/**
 * Refuses a host-blocked child frame before it takes a worker lease, so it never spawns
 * an isolate. The refusal is sticky: budget retries in pollOopifFrames skip it.
 */
function refuseBlockedFrame(ctx: DispatchCtx, target: TargetState, f: FrameState): boolean {
  if (f.requestBlocked) return true;
  if (!ctx.requestBlocker) return false;
  const embedder =
    f.parentFrameId && f.parentFrameId !== target.frameId
      ? target.frames.get(f.parentFrameId)
      : undefined;
  let parentHost = "";
  try {
    const origin = originOf(embedder ? embedder.url : target.url);
    parentHost = origin ? new URL(origin).hostname : "";
  } catch {}
  const verdict = classifyRequest(ctx.requestBlocker, f.url, parentHost, "Document");
  if (!verdict) return false;
  f.requestBlocked = true;
  f.oopifBlocked = false;
  const tracker = ctx.browser.networkEvents;
  if (tracker && f.loaderId && f.frameId) {
    const requestId = tracker.beginRequest({
      url: f.url,
      method: "GET",
      headers: {},
      type: "Document",
      initiator: { type: "parser", url: originOf(target.url) },
      loaderId: f.loaderId,
      frameId: f.frameId,
      sessionIds: targetSessionsNetwork(target, undefined),
    });
    tracker.failRequest(requestId, "net::ERR_BLOCKED_BY_CLIENT", "subresource-filter");
  }
  console.warn(`[kitesurf-oopif] ${verdict.reason}, ${f.url} renders blank`);
  return true;
}

// HTML's site for cookies of the request that loads a frame: the top-level origin when every
// ancestor is same-site with it, else none, which the cookie jar treats as cross-site with every
// host. The frame's own requests also check its document (frameDocumentCookieSite).
export function frameCookieSiteOrigin(target: TargetState, frame: FrameState): string {
  const siteOf = (url: string): string | null => schemefulSite(url);
  const topSite = siteOf(target.url);
  for (let f = target.frames.get(frame.parentFrameId ?? ""); f;) {
    if (f.parentFrameId === null) break;
    if (!/^about:(blank|srcdoc)([?#]|$)/.test(f.url) && siteOf(f.url) !== topSite) return "";
    f = target.frames.get(f.parentFrameId);
  }
  return topSite ? originOf(target.url) : "";
}

function oopifSpawnArgs(ctx: DispatchCtx, target: TargetState, f: FrameState): RenderFrameArgs {
  const embedder =
    f.parentFrameId && f.parentFrameId !== target.frameId
      ? target.frames.get(f.parentFrameId)
      : undefined;
  ctx.browser.networkEvents.setTargetAttribution(
    f.frameId,
    f.loaderId,
    f.sessions.size > 0 ? Array.from(f.sessions) : targetSessionsNetwork(target, undefined),
  );
  return {
    connectionId: ctx.connectionId,
    sandboxOutbound: ctx.browser.sandboxOutbound,
    cookieKey: cookieKeyFor(ctx.connectionId, target.browserContextId),
    targetId: target.targetId,
    frameId: f.frameId,
    frameLoaderId: f.loaderId,
    frameUrl: f.url,
    sandbox: f.sandbox,
    ...(target.scriptExecutionDisabled ? { scriptExecutionDisabled: true } : {}),
    ancestorOrigins: frameAncestorOrigins(f, target.frames, target.url),
    startedBy: f.startedBy?.origin,
    tabHistory: tabHistoryFor(target, f),
    parentOrigin: originOf(embedder ? embedder.url : target.url),
    cookieSiteOrigin: frameCookieSiteOrigin(target, f),
    attributionHeaders: ctx.browser.attributionHeaders,
    fontProfile: ctx.browser.fontProfile,
    makeUpstreamHandler: ({ stub, url }) => {
      // The isolate is sealed with the restrictions active when it was spawned; a later navigation
      // reassigns frame.sandbox before this document's unload handlers run.
      const sealedSandbox = f.sandbox;
      const workerOwner = ctx.browser.dedicatedWorkers.ownerFor(
        target,
        f,
        stub,
        url,
        f.loaderId,
        sealedSandbox.sameOrigin ? originOf(url) : "",
      );
      return (event, params) => {
        if (event === "kitesurf.postMessage") {
          routeChildFramePostMessage(target, f, params, url, sealedSandbox);
        } else if (isWorkerUpstreamEvent(event)) {
          ctx.browser.dedicatedWorkers.handle(ctx, workerOwner, event, params);
        } else if (target.frames.get(f.frameId) === f && (f.pageScript ?? stub) === stub) {
          // Not for a document the frame no longer has. One that still loads has no stub yet.
          // It can start a navigation too, as a page that only redirects does.
          const from = { url, sandbox: sealedSandbox };
          handleFrameNavigationEvent(ctx, target, f, event, params, from);
        }
      };
    },
  };
}

const MAX_PRESPAWNS_PER_NAVIGATE = 3;

const prespawnQueues = new WeakMap<TargetState, { tail: Promise<unknown>; started: number }>();

function prespawnQueueFor(target: TargetState): { tail: Promise<unknown>; started: number } {
  let q = prespawnQueues.get(target);
  if (!q) {
    q = { tail: Promise.resolve(), started: 0 };
    prespawnQueues.set(target, q);
  }
  return q;
}

function resetPrespawnBudget(target: TargetState): void {
  prespawnQueueFor(target).started = 0;
}

function prespawnOopifFrame(ctx: DispatchCtx, target: TargetState, f: FrameState): void {
  if (f.pageScript || f.oopifPrespawn || f.detached || f.framePolicyBlocked) return;
  const queue = prespawnQueueFor(target);
  if (queue.started >= MAX_PRESPAWNS_PER_NAVIGATE) return;
  if (!f.url || f.url === "about:blank") return;
  if (!f.isCrossOrigin && !childFrameIsOpaque(f)) return;
  if (!/^(https?|data):/i.test(f.url)) return;
  if (refuseBlockedFrame(ctx, target, f)) return;
  const lease = ctx.browser.workerBudget.acquire("oopif");
  if (!lease) return;
  f.pageScriptLease = lease;
  const url = f.url;
  const sandbox = f.sandbox;
  const args = oopifSpawnArgs(ctx, target, f);
  const ancestorOrigins = args.ancestorOrigins;
  queue.started++;
  const entry: NonNullable<FrameState["oopifPrespawn"]> = {
    url,
    sandbox,
    ancestorOrigins,
    promise: Promise.resolve(null),
  };
  const promise = queue.tail.then(async () => {
    if (f.detached || ctx.browser.wsClosing) return null;
    try {
      const { prespawnFrameIsolate } = await import("../eval/oopif-render.ts");
      const pre = await prespawnFrameIsolate(ctx.env, ctx.ctx, args);
      if (!pre.ok) {
        console.warn(`[kitesurf-oopif] prespawn failed for ${url}: ${pre.error}`);
        if (pre.refused) entry.refused = true;
        return null;
      }
      return pre;
    } catch (err) {
      console.warn(
        `[kitesurf-oopif] prespawn threw for ${url}:`,
        err instanceof Error ? err.message : String(err),
      );
      return null;
    }
  });
  const settled = promise.then(async (pre) => {
    if (pre && (f.detached || ctx.browser.wsClosing) && f.oopifPrespawn === entry) {
      f.oopifPrespawn = undefined;
      lease.release();
      if (f.pageScriptLease === lease) f.pageScriptLease = null;
      await discardOopifPrespawnResult(pre, "oopif prespawn detached before adopt", true);
      return null;
    }
    if (!pre) {
      lease.release();
      if (f.pageScriptLease === lease) f.pageScriptLease = null;
    }
    return pre;
  });
  queue.tail = settled.catch(() => null);
  entry.promise = settled;
  f.oopifPrespawn = entry;
  ctx.ctx.waitUntil(promise.then(() => {}));
}

async function takeOopifPrespawn(
  f: FrameState,
  currentUrl: string,
  currentAncestorOrigins: readonly CommittedOrigin[],
): Promise<PrespawnedFrame | "refused" | null> {
  const entry = f.oopifPrespawn;
  if (!entry) return null;
  f.oopifPrespawn = undefined;
  const pre = await entry.promise;
  const current =
    entry.url === currentUrl &&
    entry.sandbox === f.sandbox &&
    sameAncestorOrigins(entry.ancestorOrigins, currentAncestorOrigins);
  if (!pre) return entry.refused && current ? "refused" : null;
  if (!current) {
    await discardOopifPrespawnResult(pre, "oopif prespawn stale: src, sandbox or ancestry changed");
    return null;
  }
  return pre;
}

function sameAncestorOrigins(
  a: readonly CommittedOrigin[],
  b: readonly CommittedOrigin[],
): boolean {
  return (
    a.length === b.length && a.every((origin, index) => sameCommittedOrigin(origin, b[index]!))
  );
}

async function discardOopifPrespawnResult(
  pre: PrespawnedFrame,
  reason: string,
  final = false,
): Promise<void> {
  try {
    const { discardPrespawnedFrame } = await import("../eval/oopif-render.ts");
    await discardPrespawnedFrame(pre, reason, final);
  } catch {}
}

function discardOopifPrespawn(f: FrameState, reason: string, atClose?: GenerationDeps): void {
  const entry = f.oopifPrespawn;
  if (!entry) return;
  f.oopifPrespawn = undefined;
  if (!f.pageScript) {
    f.pageScriptLease?.release();
    f.pageScriptLease = null;
  }
  const discarding = entry.promise.then((pre) =>
    pre ? discardOopifPrespawnResult(pre, reason, atClose !== undefined) : undefined,
  );
  if (atClose?.waitUntil) atClose.waitUntil(discarding);
}

function clearRefusedFrameBitmap(target: TargetState, f: FrameState): void {
  const ps = target.pageScript;
  if (!ps || f.ownerBackendNodeId < 0) return;
  void ps.clearFrameBitmap({ ownerBackendNodeId: f.ownerBackendNodeId }).catch(() => {});
}

// A script-free same-origin child keeps its document in the parent isolate. Announcing its context
// lets CDP evaluate against that same contentWindow/contentDocument without spawning an isolate.
function isParentHostedFrame(frame: FrameState): boolean {
  return (
    frame.parentFrameId !== null &&
    !frame.detached &&
    !frame.framePolicyBlocked &&
    !frame.requestBlocked &&
    !frameNeedsIsolate(frame)
  );
}

function announceParentHostedFrameContext(
  ctx: DispatchCtx,
  target: TargetState,
  frame: FrameState,
): void {
  if (frame.execContextId > 0 || !isParentHostedFrame(frame)) return;
  const nextId = ctx.browser.execContextSeq ?? 2;
  ctx.browser.execContextSeq = nextId + 1;
  frame.execContextId = nextId;
  emitOopifExecutionContext(ctx, target, frame);
  drainPendingPostMessagesToFacade(target, frame);
}

async function spawnOopifPipeline(
  ctx: DispatchCtx,
  target: TargetState,
  f: FrameState,
): Promise<void> {
  const ps = target.pageScript;
  if (!ps) return;
  if (f.pageScript || f.oopifSpawning || f.detached || f.framePolicyBlocked) return;
  if (!f.url || f.url === "about:blank") return;
  if (!frameNeedsIsolate(f)) return;
  if (!/^(https?|data):/i.test(f.url)) return;
  if (refuseBlockedFrame(ctx, target, f)) return;
  const lease = f.pageScriptLease ?? ctx.browser.workerBudget.acquire("oopif");
  if (!lease) {
    if (!f.oopifBlocked) {
      f.oopifBlocked = true;
      console.warn(
        `[kitesurf-oopif] budget full, ${f.url} renders blank ` +
          `(${ctx.browser.workerBudget.describe()})`,
      );
    }
    return;
  }
  f.oopifBlocked = false;
  f.pageScriptLease = lease;
  f.oopifSpawning = true;
  const browser = ctx.browser;
  const generationAtStart = target.navigateGeneration;
  const urlAtStart = f.url;
  const startedByAtStart = f.startedBy;
  // A frame that reloads itself keeps its URL, and each time gets another startedBy.
  // The embedder always sets another URL.
  const movedOn = () => f.url !== urlAtStart || f.startedBy !== startedByAtStart;
  try {
    const { spawnAndNavigateFrame, navigatePrespawnedFrame, recordAndRasterizeFrame } =
      await import("../eval/oopif-render.ts");
    let viewport: { width: number; height: number } | undefined;
    try {
      const rectResp = await stubQueryDom(ps, "getRect", {
        nodeId: f.ownerBackendNodeId,
      });
      const w = rectResp?.rect?.width;
      const h = rectResp?.rect?.height;
      if (typeof w === "number" && typeof h === "number" && w >= 1 && h >= 1) {
        viewport = { width: w, height: h };
      }
    } catch {}
    const oopifDisposeDeps = {
      budget: browser.workerBudget,
      waitUntil: (p: Promise<unknown>) => ctx.ctx.waitUntil(p),
    };
    if (
      browser.wsClosing ||
      target.navigateGeneration !== generationAtStart ||
      target.frames.get(f.frameId) !== f ||
      f.detached
    ) {
      discardOopifPrespawn(f, "oopif spawn superseded", oopifDisposeDeps);
      if (f.pageScriptLease === lease) {
        lease.release();
        f.pageScriptLease = null;
      }
      return;
    }
    const args = { ...oopifSpawnArgs(ctx, target, f), viewport };
    const pre = await takeOopifPrespawn(f, f.url, args.ancestorOrigins);
    if (pre === "refused") {
      f.framePolicyBlocked = true;
      clearRefusedFrameBitmap(target, f);
      lease.release();
      f.pageScriptLease = null;
      return;
    }
    const spawn = pre
      ? await navigatePrespawnedFrame(pre, args)
      : await spawnAndNavigateFrame(ctx.env, ctx.ctx, args);
    if (!spawn.ok) {
      if (spawn.refused) {
        f.framePolicyBlocked = true;
        clearRefusedFrameBitmap(target, f);
      }
      console.warn(`[kitesurf-oopif] spawn failed for ${f.url}: ${spawn.error}`);
      lease.release();
      f.pageScriptLease = null;
      return;
    }
    if (
      browser.wsClosing ||
      target.navigateGeneration !== generationAtStart ||
      target.frames.get(f.frameId) !== f ||
      f.detached
    ) {
      const killAtOnce = browser.wsClosing || f.detached;
      await disposeStub(
        spawn.stub,
        {
          unload: killAtOnce ? "none" : "awaited",
          reason: "oopif spawn superseded",
          killAtOnce,
        },
        oopifDisposeDeps,
      );
      lease.release();
      f.pageScriptLease = null;
      return;
    }
    // The response policy was checked against the ancestry at fetch time; a parent that committed
    // a different document meanwhile must not authorize this one.
    if (
      !sameAncestorOrigins(args.ancestorOrigins, frameAncestorOrigins(f, target.frames, target.url))
    ) {
      await disposeStub(
        spawn.stub,
        { unload: "awaited", reason: "oopif spawn stale: ancestry changed" },
        oopifDisposeDeps,
      );
      lease.release();
      f.pageScriptLease = null;
      return;
    }
    if (movedOn()) {
      await disposeStub(
        spawn.stub,
        { unload: "awaited", reason: "oopif spawn stale: src changed mid-spawn" },
        oopifDisposeDeps,
      );
      lease.release();
      f.pageScriptLease = null;
      f.oopifSpawning = false;
      if (f.url && f.url !== "about:blank" && frameNeedsIsolate(f)) {
        await spawnOopifPipeline(ctx, target, f);
      }
      return;
    }
    f.pageScriptUrl = spawn.finalUrl || urlAtStart;
    f.pageScript = spawn.stub;
    f.pageScriptSandbox = args.sandbox;
    f.historyLength = args.tabHistory && args.tabHistory.before + 1 + args.tabHistory.after;
    tellFramesHistoryLength(target);
    if (target.scriptExecutionDisabled !== Boolean(args.scriptExecutionDisabled)) {
      try {
        await stubQueryDom(spawn.stub, "setScriptExecutionDisabled", {
          disabled: target.scriptExecutionDisabled,
        });
      } catch {}
    }
    if (spawn.finalUrl && spawn.finalUrl !== f.url) {
      f.url = spawn.finalUrl;
      f.securityOrigin = originOf(spawn.finalUrl);
    }
    {
      const queued = f.pendingPostMessages;
      f.pendingPostMessages = undefined;
      for (const p of queued ?? []) deliverPostMessageToChild(f, p);
    }
    f.execContextId = ctx.browser.execContextSeq++;
    emitOopifExecutionContext(ctx, target, f);
    announceOopifTarget(ctx, f);
    if (ctx.browser.skipSpeculativeRaster) return;
    const manager = getRendererManager(ctx, target);
    const res = await recordAndRasterizeFrame(manager, spawn.stub, {
      raster: { format: "rgba", omitBackground: false },
    });
    if (
      res.ok &&
      typeof res.width === "number" &&
      typeof res.height === "number" &&
      !browser.wsClosing &&
      target.navigateGeneration === generationAtStart &&
      f.pageScript === spawn.stub
    ) {
      const rc = await ps.setFrameBitmap({
        ownerBackendNodeId: f.ownerBackendNodeId,
        width: res.width,
        height: res.height,
        rgba: res.bytes,
      });
      if (rc.ok) {
        f.lastRenderSeq = typeof res.seq === "number" ? res.seq : -1;
      } else {
        console.warn(
          `[kitesurf-oopif] setFrameBitmap rc=${rc.rc} for ${f.url}${rc.error ? ": " + rc.error : ""}`,
        );
      }
    } else if (!res.ok) {
      console.warn(`[kitesurf-oopif] render failed for ${f.url}: ${res.error}`);
    }
  } catch (err) {
    console.warn(
      `[kitesurf-oopif] pipeline threw for ${f.url}:`,
      err instanceof Error ? err.message : String(err),
    );
  } finally {
    if (!f.pageScript) {
      lease.release();
      f.pageScriptLease = null;
    }
    f.oopifSpawning = false;
    // If src changed during post-publish speculative raster, teardown cleared f.pageScript while
    // oopifSpawning was still true and skipped spawning the replacement; start it now.
    if (
      !f.pageScript &&
      !browser.wsClosing &&
      target.navigateGeneration === generationAtStart &&
      movedOn() &&
      f.url &&
      f.url !== "about:blank" &&
      frameNeedsIsolate(f)
    ) {
      ctx.ctx.waitUntil(spawnOopifPipeline(ctx, target, f).catch(() => {}));
    } else {
      await reportFrameLoad(ctx, target, f).catch(() => {});
    }
  }
}

// `atClose` is for the socket close: nothing reads a frame again, so its isolate is killed without
// the background unload, and the kill stays within the request's lifetime.
export function teardownOopifStubs(
  target: TargetState,
  reason: string,
  ctx?: DispatchCtx,
  atClose?: GenerationDeps,
): void {
  const childIds = [...target.frames.keys()].filter((id) => id !== target.frameId);
  ctx?.browser.networkEvents.dropFrameBodies(new Set(childIds));
  for (const f of target.frames.values()) {
    teardownOopifStubForFrame(target, f, reason, ctx, atClose);
    releaseFrameDom(f);
  }
}

function teardownOopifStubForFrame(
  target: TargetState,
  f: FrameState,
  reason: string,
  ctx?: DispatchCtx,
  atClose?: GenerationDeps,
): void {
  discardOopifPrespawn(f, reason, atClose);
  if (ctx && f.parentFrameId !== null) {
    ctx.browser.dedicatedWorkers.terminateFrame(f, reason);
  }
  if (ctx && f.parentFrameId !== null) {
    if (ctx.client.connectionMode === "browser" || f.sessions.size > 0) {
      destroyOopifTarget(ctx, f);
    } else {
      ctx.browser.networkEvents.deleteTargetAttribution(f.frameId);
    }
  }
  if (ctx) dropTargetImages(ctx.connectionId, f.frameId);
  const destroyedCtxId = f.execContextId;
  f.execContextId = 0;
  if (ctx && destroyedCtxId > 0) {
    emitOopifExecutionContextDestroyed(ctx, target, destroyedCtxId);
  }
  if (!f.pageScript) return;
  f.lastRenderSeq = -1;
  void retireStub(
    f,
    atClose ? "wsClosed" : "frameTeardown",
    `oopif teardown: ${reason}`,
    atClose ?? { budget: ctx?.browser.workerBudget },
  );
  f.pageScriptUrl = null;
  f.pageScriptSandbox = undefined;
}

function rebuildFrameTreeChildren(target: TargetState, budget: ChildFrameBudget): void {
  if (target.docScan) {
    discoverChildFramesFromScan(target, mainFrame(target), target.docScan, budget);
    return;
  }
  if (!target.dom) return;
  discoverChildFramesFor(target, mainFrame(target), target.dom, budget);
}

function discoverChildFramesFromScan(
  target: TargetState,
  parentFrame: FrameState,
  scan: DocScan,
  budget: ChildFrameBudget,
): FrameState[] {
  const baseUrl = documentBaseUrl(frameBaseUrl(parentFrame, target.url), scan.baseHref);
  const registered: FrameState[] = [];
  for (const ifr of scan.iframes) {
    if (!admitChildFrame(budget, baseUrl)) break;
    const srcdoc = ifr.srcdoc ?? null;
    const resolvedUrl = childFrameUrl(ifr.src, srcdoc, baseUrl);
    const childFrameId = mintFrameId();
    const childLoaderId = mintLoaderId();
    const isCrossOrigin =
      !resolvesToEmbedderOrigin(resolvedUrl) && originOf(resolvedUrl) !== originOf(target.url);
    const childFrame = makeChildFrameState({
      frameId: childFrameId,
      parentFrameId: parentFrame.frameId,
      loaderId: childLoaderId,
      url: resolvedUrl,
      sandbox: childSandboxRestrictions(parentFrame.sandbox, ifr.sandbox ?? null),
      srcdoc,
      baseUrl: srcdoc !== null ? baseUrl : resolvedUrl,
      name: ifr.name ?? "",
      ownerElementId: ifr.id ?? "",
      ownerBackendNodeId: -1,
      isCrossOrigin,
      delaysLoadEvent: iframeDelaysLoadEvent(ifr.loading),
    });
    target.frames.set(childFrameId, childFrame);
    childFrame.domBudget = budget;
    registered.push(childFrame);
  }
  return registered;
}

async function backfillIframeOwnerNodeIds(target: TargetState): Promise<void> {
  const ps = target.pageScript;
  if (!ps) return;
  const frames = [...target.frames.values()]
    .filter((f) => f.parentFrameId === mainFrame(target).frameId)
    .filter((f) => f.ownerBackendNodeId === -1);
  if (frames.length === 0) return;
  try {
    const r = await stubQueryDom(ps, "querySelectorAll", {
      selector: "iframe",
    });
    const ids = Array.isArray(r?.nodeIds) ? r.nodeIds : [];
    for (let i = 0; i < frames.length && i < ids.length; i++) {
      const frame = frames[i];
      const id = ids[i];
      if (frame && typeof id === "number") frame.ownerBackendNodeId = id;
    }
  } catch {}
}

// One navigation may register this many child frames, and retain at most MAX_DOCUMENT_BYTES of
// their parse input, across every branch and depth.
const MAX_CHILD_FRAMES = 256;

const IFRAME_DOC_WALK_BUDGET_MS = 15_000;

const SHEET_WALK_BUDGET_MS = 15_000;

function isSameOriginPathChange(from: string, to: string): boolean {
  try {
    const f = new URL(from);
    const t = new URL(to);
    if (f.origin !== t.origin) return false;
    if (f.pathname !== t.pathname) return true;
    if (f.search !== t.search) return true;
    return false;
  } catch {
    return false;
  }
}

// HTML's "can have its URL rewritten". A document never moves to another origin, and a
// non-HTTP(S) one such as data: or about: changes only its fragment (file: also its query).
export function canRewriteDocumentUrl(documentUrl: string, targetUrl: string): boolean {
  let doc: URL;
  let next: URL;
  try {
    doc = new URL(documentUrl);
    next = new URL(targetUrl);
  } catch {
    return false;
  }
  if (
    doc.protocol !== next.protocol ||
    doc.username !== next.username ||
    doc.password !== next.password ||
    doc.host !== next.host
  ) {
    return false;
  }
  if (next.protocol === "http:" || next.protocol === "https:") return true;
  if (next.protocol === "file:") return doc.pathname === next.pathname;
  return doc.pathname === next.pathname && doc.search === next.search;
}

export function installUpstreamEventHandler(
  ctx: DispatchCtx,
  target: TargetState,
  stub: PageScriptStub,
  generation: number,
  url: string,
  // This document's copies of its origin's localStorage and sessionStorage: absent for an opaque
  // origin, whose storage stays in the page (state/local-storage.ts).
  shared: { local?: StorageCopy; session?: StorageCopy } = {},
): void {
  if (target.navigateGeneration === generation) {
    target.pageScriptUrl = url;
    target.pageScriptLoaderId = target.loaderId;
    target.pageScriptDocument = currentDocument(target);
    target.committedDocument = { url, referrerPolicy: target.docReferrerPolicy ?? null };
  }
  if (typeof stub.setUpstreamEventHandler !== "function") return;
  const workerOwner = ctx.browser.dedicatedWorkers.ownerFor(
    target,
    null,
    stub,
    url,
    target.loaderId,
    originOf(url),
  );
  const loaderId = target.loaderId;
  const document = currentDocument(target);
  stub.setUpstreamEventHandler((event, params) => {
    if (ctx.browser.wsClosing) return;
    // Before the generation check: a write the old document made just before a navigation still
    // happened, and this closure knows its origin.
    if (event === "kitesurf.localStorage" || event === "kitesurf.sessionStorage") {
      const copy = event === "kitesurf.localStorage" ? shared.local : shared.session;
      if (!copy) return;
      const ops = readLocalStorageOps(params);
      const seq = typeof params.seq === "number" ? params.seq : 0;
      const from = { source: copy, seq, url: copy.url };
      void changeLocalStorage(ctx, copy.storage, copy.origin, ops, from).catch(() => {});
      return;
    }
    if (target.navigateGeneration !== generation) return;
    if (event === "kitesurf.exceptionsPending") {
      // A document still loading has no published stub yet, and its load summary carries the
      // exceptions it raised.
      if (target.pageScript === stub) drainOnWake(ctx, target, stub);
      return;
    }
    if (event === "kitesurf.diag") {
      target.diagSpans?.handle(params);
      return;
    }
    if (event === "kitesurf.insertedScriptRan") {
      const p = params as { url?: unknown; bytes?: unknown; run?: unknown };
      if (typeof p.url === "string" && typeof p.bytes === "number") {
        const run = p.run === "baked" || p.run === "stale" ? p.run : "boa";
        // The isolate's own url, not target.url: during Page.navigate target.url already names
        // the next document while this isolate can still report.
        recordInsertedScript(
          ctx.browser.learnedInsertedScripts,
          url,
          p.url,
          p.bytes,
          run,
          target.browserContextId,
        );
      }
      return;
    }
    if (event === "kitesurf.earlyScene") {
      deliverEarlyScene(ctx, target, generation, params.reply);
      return;
    }
    if (event === "kitesurf.paintDirty") {
      wakeSceneStream(ctx.browser, target.targetId);
      const screencast = ctx.browser.screencasts.get(target.targetId);
      if (screencast) {
        screencast.paintDirty = true;
        screencast.wake?.();
      }
      return;
    }
    if (isWorkerUpstreamEvent(event)) {
      ctx.browser.dedicatedWorkers.handle(ctx, workerOwner, event, params);
      return;
    }
    // Before the loader check, so going back also works while a navigation is pending. Once that
    // one has moved the history, a second click must not count from there and go back twice.
    if (event === "kitesurf.traverseHistory") {
      applyReportedCookieWrites(ctx, target, params, url);
      if (currentDocument(target) === document) traverseFromScript(ctx, target, params.delta);
      return;
    }
    // Page.navigate mints the next loader id and resets target.frames before it bumps the
    // generation, while this isolate still runs. Its frame events then describe a document that
    // is being replaced and must not reach the next one's frames.
    if (target.loaderId !== loaderId) return;
    handleUpstreamFrameEvent(ctx, target, undefined, event, params, url);
  });
}

export function installIsolateLimitSurface(
  ctx: DispatchCtx,
  target: TargetState,
  generation: number,
  scriptName: string,
): void {
  // A replacement generation retires the previous one's listener; nothing else removes it.
  unregisterIsolateLimitListenersForTarget(ctx.connectionId, target.targetId);
  const caps = pageIsolateCaps(ctx.env, ctx.browser.isolateCapOverrides);
  const isLive = () =>
    !ctx.browser.wsClosing &&
    target.navigateGeneration === generation &&
    ctx.browser.targets.get(target.targetId) === target;
  const onLimit = (notice: IsolateLimitNotice) => {
    if (target.navigateGeneration !== generation) return;
    if (target.isolateLimitReportedGen === generation) return;
    target.isolateLimitReportedGen = generation;
    ctx.browser.dedicatedWorkers.terminateTarget(target.targetId, `page isolate ${notice.kind}`);
    const capMs = notice.kind === "cpu" ? caps.cpuMs : notice.capMs;
    const text =
      notice.kind === "gone"
        ? "Kitesurf: the page isolate was reclaimed by the platform and the page was terminated. Reload to continue."
        : notice.kind === "crashed"
          ? `Kitesurf: the page's engine crashed (${notice.detail ?? "unknown trap"}) and the page was terminated. Reload to continue.`
          : `Kitesurf: page exceeded its ${
              notice.kind === "cpu"
                ? `CPU time limit (${capMs} ms)`
                : notice.kind === "wall"
                  ? `wall-clock time limit (${capMs} ms)`
                  : "memory limit"
            } and was terminated.`;
    const events: CdpEvent[] = [];
    for (const s of targetSessions(target, undefined)) {
      events.push({
        method: "Runtime.consoleAPICalled",
        params: {
          type: "error",
          args: [{ type: "string", value: text } as Protocol.Runtime.RemoteObject],
          executionContextId: target.defaultContextId || 1,
          timestamp: Date.now(),
          stackTrace: { callFrames: [] },
        },
        sessionId: s,
      });
      events.push({
        method: "Target.targetCrashed",
        params: {
          targetId: target.targetId,
          status: "crashed",
          errorCode: 1,
        },
        sessionId: s,
      });
    }
    for (const s of target.sessions) {
      events.push({
        method: "Inspector.targetCrashed",
        params: {},
        sessionId: s,
      });
    }
    for (const ev of events) ctx.browser.networkEvents.queueRaw(ev);
    if (!notice.fromTail) ctx.browser.networkEvents.drain();
  };
  registerIsolateLimitListener(scriptName, onLimit, {
    owner: ctx.connectionId,
    targetId: target.targetId,
    isLive,
  });
}

function postMessageOriginAllowed(
  targetOrigin: string,
  senderOrigin: string,
  recipientOrigin: string,
): boolean {
  if (targetOrigin === "*") return true;
  // An opaque recipient has no serializable identity to match, and unrelated opaque origins
  // never compare equal, so only "*" can address it.
  if (recipientOrigin === "") return false;
  if (targetOrigin === "/") return recipientOrigin === senderOrigin;
  return originOf(targetOrigin) === recipientOrigin;
}

// The committed origin of a frame's document: opaque when its sandbox omits allow-same-origin. An
// installed isolate keeps the snapshot it was sealed with until teardown.
function committedFrameOrigin(frame: FrameState): string {
  const sandbox = frame.pageScriptSandbox ?? frame.sandbox;
  return sandbox.sameOrigin ? originOf(frame.pageScriptUrl ?? frame.url) : "";
}

// MessageEvent.origin comes from the url the engine committed for the sending frame, never from
// the isolate's claim. An about:blank or about:srcdoc frame has its embedder's origin. An isolate
// uses the url and sandbox it was sealed with (sealedUrl/sealedSandbox): a frame's url and
// restrictions move to the next document before the old one has run its unload handlers.
function frameMessageOrigin(
  target: TargetState,
  frame: FrameState,
  sealedUrl?: string,
  sealedSandbox?: SandboxRestrictions,
): string {
  // A sandboxed document without allow-same-origin serializes its origin as "null".
  if (!(sealedSandbox ?? frame.sandbox).sameOrigin) return "null";
  const about = /^about:(blank|srcdoc)([?#]|$)/;
  let f: FrameState | undefined = frame;
  let url = sealedUrl !== undefined && !about.test(sealedUrl) ? sealedUrl : null;
  while (url === null && f && f.parentFrameId !== null && about.test(f.url)) {
    f = target.frames.get(f.parentFrameId);
  }
  url ??= !f ? "" : f.parentFrameId === null ? (target.pageScriptUrl ?? f.url) : f.url;
  try {
    return new URL(url).origin;
  } catch {
    return "null";
  }
}

// A facade frame keeps its document in the parent realm (about:blank, javascript:, or a
// script-disabled same-origin document), so its own url may carry no tuple origin. Resolve the
// recipient origin from the nearest ancestor document that has one, as frameMessageOrigin does
// for a sender.
function facadeFrameOrigin(target: TargetState, frame: FrameState): string {
  const inherits = (url: string): boolean => {
    if (resolvesToEmbedderOrigin(url)) return true;
    try {
      switch (new URL(url).protocol) {
        case "javascript:":
          return true;
        case "data:":
        case "vbscript:":
        default:
          return false;
      }
    } catch {
      return false;
    }
  };
  if (!inherits(frame.url)) return committedFrameOrigin(frame);
  if (!(frame.pageScriptSandbox ?? frame.sandbox).sameOrigin) return "";
  let f: FrameState | undefined = frame;
  while (f && f.parentFrameId !== null && inherits(f.url)) {
    f = target.frames.get(f.parentFrameId);
  }
  if (!f) return "";
  const url = f.parentFrameId === null ? (target.pageScriptUrl ?? f.url) : f.url;
  try {
    const origin = new URL(url).origin;
    return origin === "null" ? "" : origin;
  } catch {
    return "";
  }
}

// A child frame's message goes to its parent only when it says so, or else to its own child.
export function routeChildFramePostMessage(
  target: TargetState,
  from: FrameState,
  params: ReceivedUpstreamParams,
  sealedUrl?: string,
  sealedSandbox?: SandboxRestrictions,
): void {
  if (params.toParent === true) {
    routePostMessageToParent(target, from.frameId, params, sealedUrl, sealedSandbox);
  } else {
    routePostMessageToChild(target, from, params, sealedUrl, sealedSandbox);
  }
}

// Owner ids are node ids in the sender's document, so match them only among its own children.
export function routePostMessageToChild(
  target: TargetState,
  from: FrameState,
  params: ReceivedUpstreamParams,
  sealedUrl?: string,
  sealedSandbox?: SandboxRestrictions,
): void {
  const ownerId = typeof params.toFrameOwnerId === "number" ? params.toFrameOwnerId : -1;
  if (ownerId <= 0) return;
  for (const f of target.frames.values()) {
    if (f.ownerBackendNodeId !== ownerId || f.parentFrameId !== from.frameId) continue;
    const message = {
      ...params,
      sourceOrigin: frameMessageOrigin(target, from, sealedUrl, sealedSandbox),
    };
    if (!f.pageScript) {
      if (!f.detached) {
        if (
          !frameNeedsIsolate(f) &&
          f.execContextId > 0 &&
          deliverPostMessageToFacade(target, f, message)
        ) {
          return;
        }
        const q = (f.pendingPostMessages ??= []);
        if (q.length < MAX_PENDING_CHILD_POST_MESSAGES) q.push(message);
      }
      return;
    }
    deliverPostMessageToChild(f, message);
    return;
  }
}

// A child that never gets an isolate (about:blank, javascript:, a script-disabled same-origin
// document) keeps a facade in its parent's realm, so its message must be dispatched there: no
// spawn will ever drain pendingPostMessages. Returns false when no parent realm owns the facade,
// leaving the caller to queue as before.
function deliverPostMessageToFacade(
  target: TargetState,
  f: FrameState,
  message: ReceivedUpstreamParams,
): boolean {
  const recipient =
    !f.parentFrameId || f.parentFrameId === target.frameId
      ? target.pageScript
      : (target.frames.get(f.parentFrameId)?.pageScript ?? null);
  if (!recipient) return false;
  const senderOrigin = String(message.sourceOrigin ?? "");
  if (
    !postMessageOriginAllowed(
      String(message.targetOrigin ?? "*"),
      senderOrigin,
      facadeFrameOrigin(target, f),
    )
  ) {
    return true;
  }
  void recipient
    .deliverMessage({
      dataJson: String(message.dataJson ?? "null"),
      origin: senderOrigin,
      fromParent: true,
      targetFrameId: f.frameId,
    })
    .catch(() => {});
  return true;
}

// Messages posted before the facade existed were queued; deliver them now that the frame's
// parent-realm window is registered. A message that still cannot be routed stays queued.
function drainPendingPostMessagesToFacade(target: TargetState, frame: FrameState): void {
  const queued = frame.pendingPostMessages;
  if (!queued || queued.length === 0) return;
  let index = 0;
  while (index < queued.length) {
    if (!deliverPostMessageToFacade(target, frame, queued[index]!)) break;
    index += 1;
  }
  if (index >= queued.length) {
    frame.pendingPostMessages = undefined;
    return;
  }
  frame.pendingPostMessages = queued.slice(index);
}

function deliverPostMessageToChild(f: FrameState, message: ReceivedUpstreamParams): void {
  if (!f.pageScript) return;
  const senderOrigin = String(message.sourceOrigin ?? "");
  if (
    !postMessageOriginAllowed(
      String(message.targetOrigin ?? "*"),
      senderOrigin,
      committedFrameOrigin(f),
    )
  ) {
    return;
  }
  void f.pageScript
    .deliverMessage({
      dataJson: String(message.dataJson ?? "null"),
      origin: senderOrigin,
      fromParent: true,
    })
    .catch(() => {});
}

export function routePostMessageToParent(
  target: TargetState,
  fromFrameId: string,
  params: ReceivedUpstreamParams,
  sealedUrl?: string,
  sealedSandbox?: SandboxRestrictions,
): void {
  const f = target.frames.get(fromFrameId);
  if (!f || f.detached) return;
  const senderOrigin = frameMessageOrigin(target, f, sealedUrl, sealedSandbox);
  let recipient: PageScriptStub | null = null;
  let recipientOrigin = "";
  if (!f.parentFrameId || f.parentFrameId === target.frameId) {
    recipient = target.pageScript;
    recipientOrigin = committedFrameOrigin(mainFrame(target));
  } else {
    const pf = target.frames.get(f.parentFrameId);
    recipient = pf?.pageScript ?? null;
    recipientOrigin = pf ? committedFrameOrigin(pf) : "";
  }
  if (!recipient) return;
  if (
    !postMessageOriginAllowed(String(params.targetOrigin ?? "*"), senderOrigin, recipientOrigin)
  ) {
    return;
  }
  void recipient
    .deliverMessage({
      dataJson: String(params.dataJson ?? "null"),
      origin: senderOrigin,
      sourceFrameOwnerId: f.ownerBackendNodeId,
    })
    .catch(() => {});
}

// The page supplies the reply or event that carries a form POST, so only the enctypes a real
// HTML form can produce may become a document navigation. Anything else would mint a
// credentialed POST with a content type a browser forces through a CORS preflight.
const FORM_POST_CONTENT_TYPES = new Set(["application/x-www-form-urlencoded", "text/plain"]);

// An RFC 2046 boundary token of at most 70 characters cannot break out of the header.
const MULTIPART_CONTENT_TYPE = /^multipart\/form-data; boundary=[0-9A-Za-z'()+_,\-./:=?]{1,70}$/;

export function formPostContentType(raw: unknown): string | null {
  if (raw === undefined) return "application/x-www-form-urlencoded";
  if (typeof raw !== "string") return null;
  const type = raw.trim();
  if (FORM_POST_CONTENT_TYPES.has(type)) return type;
  return MULTIPART_CONTENT_TYPE.test(type) ? type : null;
}

// Counts the times in a row that a page, or a frame, takes itself to one URL without staying
// there. Past the limit it stays where it is.
function isReloadLoop(
  page: Pick<FrameState, "autoReloadUrl" | "autoReloadCount" | "lastLoadAt">,
  url: string,
): boolean {
  const { autoReloadUrl, autoReloadCount = 0, lastLoadAt = 0 } = page;
  const settled = lastLoadAt > 0 && Date.now() - lastLoadAt > AUTO_RELOAD_SETTLED_MS;
  const count = autoReloadUrl === url && !settled ? autoReloadCount + 1 : 1;
  page.autoReloadCount = count;
  page.autoReloadUrl = url;
  if (count <= MAX_CONSECUTIVE_AUTO_RELOADS) return false;
  console.warn(
    `kitesurf: suppressing self-reload #${count} to ${url}; ` +
      `${MAX_CONSECUTIVE_AUTO_RELOADS} consecutive reloads ` +
      `fired within ${AUTO_RELOAD_SETTLED_MS}ms of load: reload loop`,
  );
  return true;
}

// A sandbox without allow-top-navigation keeps a frame from moving the tab through its history
// too. The frame may always navigate itself.
function handleFrameNavigationEvent(
  ctx: DispatchCtx,
  target: TargetState,
  frame: FrameState,
  event: UpstreamEventName,
  params: ReceivedUpstreamParams,
  from: { url: string; sandbox: SandboxRestrictions },
): void {
  if (event === "kitesurf.traverseHistory") {
    if (from.sandbox.topNavigation) traverseFromScript(ctx, target, params.delta);
  } else if (event === "kitesurf.navigatedWithinDocument" && params.kind === "navigate") {
    const navigation = navigateFrameFromScript(ctx, target, frame, params, from);
    ctx.ctx.waitUntil(navigation.catch(() => {}));
  }
}

function setFrameUrl(target: TargetState, frame: FrameState, url: string): void {
  frame.url = url;
  frame.securityOrigin = originOf(url);
  frame.isCrossOrigin = !resolvesToEmbedderOrigin(url) && originOf(url) !== originOf(target.url);
}

function detachFrame(
  ctx: DispatchCtx,
  target: TargetState,
  frame: FrameState,
  sessionId: string | undefined,
): void {
  removeFrame(ctx, target, frame);
  for (const s of targetSessions(target, sessionId)) {
    ctx.emit({
      method: "Page.frameDetached",
      params: { frameId: frame.frameId, reason: "remove" },
      sessionId: s,
    });
  }
}

// A frame that is gone takes its place in the tab with it, and what it holds elsewhere. A page can
// go through any number of frames before it navigates.
function removeFrame(ctx: DispatchCtx, target: TargetState, frame: FrameState): void {
  removeChildFrames(ctx, target, frame);
  frame.detached = true;
  teardownOopifStubForFrame(target, frame, "iframe removed from DOM", ctx);
  releaseFrameDom(frame);
  target.frames.delete(frame.frameId);
  target.isolatedWorlds = target.isolatedWorlds?.filter((w) => w.frameId !== frame.frameId);
}

// For a document that leaves a frame. The engine found the frames under it in its markup, and
// clients drop them with their parent, so no event names them.
function removeChildFrames(ctx: DispatchCtx, target: TargetState, parent: FrameState): void {
  for (const frame of [...target.frames.values()]) {
    if (frame.parentFrameId === parent.frameId) removeFrame(ctx, target, frame);
  }
}

// A frame's script set its location. The new document always gets an isolate: a document read by
// the embedder's page, as a new src can be, is requested with the embedder's cookies and origin.
async function navigateFrameFromScript(
  ctx: DispatchCtx,
  target: TargetState,
  frame: FrameState,
  params: ReceivedUpstreamParams,
  from: { url: string; sandbox: SandboxRestrictions },
): Promise<void> {
  const url = typeof params.url === "string" ? params.url : "";
  if (frame.parentFrameId !== target.frameId || !/^(https?|data):/i.test(url)) return;
  if (from.sandbox.sameOrigin) applyReportedCookieWrites(ctx, target, params, from.url);
  if (isReloadLoop(frame, url)) return;
  const origin = (from.sandbox.sameOrigin ? initiatorOriginOf(from.url) : null) ?? "null";
  const document = { url, origin };
  // The step that a redirecting document was to add is added by the one it goes to, under the
  // same key. A reload of a document that the embedder chose has no key, and needs none.
  let { key, adds } = frame.startedBy ?? {};
  if (params.historyHandling === "replace") key = keepFrameDocument(target, document, key);
  else if (params.historyHandling !== "reload") {
    key = keepFrameDocument(target, document);
    adds = true;
  }
  await loadFrameDocument(ctx, target, frame, url, { origin, key, adds });
}

async function loadFrameDocument(
  ctx: DispatchCtx,
  target: TargetState,
  frame: FrameState,
  url: string,
  startedBy: NonNullable<FrameState["startedBy"]>,
): Promise<void> {
  removeChildFrames(ctx, target, frame);
  teardownOopifStubForFrame(target, frame, "frame navigated itself", ctx);
  frame.startedBy = { ...startedBy, loading: true };
  frame.hasScript = true;
  frame.framePolicyBlocked = false;
  frame.lifecycle = "init";
  setFrameUrl(target, frame, url);
  emitFrameStartedLoading(ctx, target, frame, undefined);
  emitFrameNavigated(ctx, target, frame, undefined);
  emitFrameTarget(ctx, frame);
  // A spawn that still runs starts over once it finds that the frame has moved on, and reports
  // the load. One that could not start, as for a blocked URL, leaves that to this.
  await spawnOopifPipeline(ctx, target, frame);
  await reportFrameLoad(ctx, target, frame);
}

// Fires the iframe's load event for a document that the frame's own script went to. The page is
// not told its URL, which another origin's document keeps to itself.
async function reportFrameLoad(
  ctx: DispatchCtx,
  target: TargetState,
  frame: FrameState,
): Promise<void> {
  if (!frame.startedBy?.loading || frame.oopifSpawning) return;
  if (frame.detached || target.frames.get(frame.frameId) !== frame) return;
  frame.lastLoadAt = Date.now();
  const { key, adds = false } = frame.startedBy;
  // Before the page reports the step: from then on the tab's list has it, and a document that
  // this one goes to later must not add it again.
  Object.assign(frame.startedBy, { loading: false, adds: false });
  await target.pageScript?.installIframeContent({
    frameId: frame.frameId,
    ownerBackendNodeId: frame.ownerBackendNodeId,
    html: "",
    url: "",
    failed: false,
    crossOrigin: true,
    sandbox: frame.sandbox,
    ...(key ? { ownNavigation: { key, adds } } : {}),
  });
  tellFramesHistoryLength(target);
  emitChildFrameDclLoad(ctx, target, frame, undefined);
}

function handleUpstreamFrameEvent(
  ctx: DispatchCtx,
  target: TargetState,
  sessionId: string | undefined,
  event: UpstreamEventName,
  params: ReceivedUpstreamParams,
  isolateUrl: string,
): void {
  if (event === "kitesurf.bindingCalled") {
    const name = typeof params.name === "string" ? params.name : "";
    const payload = typeof params.payload === "string" ? params.payload : "";
    if (!name || !ctx.browser.pendingBindings.has(name)) return;
    const sessions = targetSessions(target, sessionId);
    for (const s of sessions) {
      ctx.emit({
        method: "Runtime.bindingCalled",
        params: {
          name,
          payload,
          executionContextId: target.defaultContextId || 1,
        },
        sessionId: s,
      });
    }
    return;
  }

  if (event === "kitesurf.postMessage") {
    routePostMessageToChild(target, mainFrame(target), params);
    return;
  }
  if (event === "kitesurf.formSubmitNavigate") {
    const url = typeof params.url === "string" ? params.url : null;
    if (!url) return;
    applyReportedCookieWrites(ctx, target, params, isolateUrl);
    const postData = typeof params.postData === "string" ? params.postData : null;
    const postContentType = formPostContentType(params.postContentType);
    if (postData !== null && postContentType === null) return;
    void navigateFromPage(ctx, target, "form-submit", {
      url,
      _kitesurfInitiatorOrigin: initiatorOriginOf(isolateUrl) ?? "null",
      _kitesurfStartedBy: "script",
      _kitesurfPostData: postData ?? undefined,
      _kitesurfPostContentType: postContentType ?? undefined,
    });
    return;
  }

  if (event === "kitesurf.modelContextToolsAdded") {
    if (Array.isArray(params.tools)) {
      emitToolsAdded(ctx, target, params.tools as Parameters<typeof emitToolsAdded>[2]);
    }
    return;
  }
  if (event === "kitesurf.modelContextToolsRemoved") {
    if (Array.isArray(params.names)) {
      emitToolsRemoved(ctx, target, params.names as string[]);
    }
    return;
  }

  if (event === "kitesurf.navigatedWithinDocument") {
    const url = typeof params.url === "string" ? params.url : null;
    const navigationType =
      typeof params.navigationType === "string" ? params.navigationType : "other";
    const kind = typeof params.kind === "string" ? params.kind : "";
    const previousUrl = typeof params.previousUrl === "string" ? params.previousUrl : "";
    if (!url) return;
    const t: "fragment" | "historyApi" | "other" =
      navigationType === "fragment" || navigationType === "historyApi" || navigationType === "other"
        ? (navigationType as "fragment" | "historyApi" | "other")
        : "other";

    const refetchOnHistoryApi =
      target.refetchOnPushState &&
      (kind === "pushState" || kind === "replaceState") &&
      previousUrl &&
      isSameOriginPathChange(previousUrl, url);

    const crossDocument = kind === "navigate";

    if (crossDocument) {
      applyReportedCookieWrites(ctx, target, params, isolateUrl);
      if (isReloadLoop(target, url)) return;
    }

    if (refetchOnHistoryApi || crossDocument) {
      void navigateFromPage(ctx, target, `escalated ${kind}`, {
        url,
        _kitesurfInitiatorOrigin: initiatorOriginOf(isolateUrl) ?? "null",
        _kitesurfStartedBy: "script",
        transitionType: params.historyHandling === "reload" ? "reload" : undefined,
        _kitesurfHistoryEntry: params.historyHandling === "replace" ? "replace" : undefined,
      });
      return;
    }

    // A step for a frame, or a move over one. The page has not navigated, so no event says so;
    // the frame's own events do.
    if (kind === "frameStep") {
      if (params.historyDelta === undefined) recordFrameStep(target);
      else traverseNavigationHistory(target, url, params.historyDelta);
      tellFramesHistoryLength(target);
      return;
    }
    // Checked against the isolate's url because target.url is what this event would overwrite.
    if (!canRewriteDocumentUrl(isolateUrl, url)) return;
    target.url = url;
    if (target.committedDocument) target.committedDocument.url = url;
    if (kind === "replaceState" || kind === "hashReplace") {
      const live = target.navigationHistory[target.navigationHistoryIndex];
      for (const entry of target.navigationHistory) {
        if (!live || !sharesEntry(entry, live)) continue;
        entry.url = url;
        entry.userTypedURL = url;
      }
    } else if (kind === "hash" || kind === "pushState") {
      recordDocumentEntry(target, url);
      tellFramesHistoryLength(target);
    } else if (kind === "traverse") {
      traverseNavigationHistory(target, url, params.historyDelta);
    }
    const sessions = targetSessions(target, sessionId);
    for (const s of sessions) {
      ctx.emit({
        method: "Page.navigatedWithinDocument",
        params: { frameId: target.frameId, url, navigationType: t },
        sessionId: s,
      });
    }
    return;
  }

  const frameId = typeof params.frameId === "string" ? params.frameId : null;
  if (!frameId) return;
  if (event === "kitesurf.frameAttached") {
    if (target.frames.has(frameId)) return;
    const url = typeof params.url === "string" && params.url ? params.url : "about:blank";
    const ownerBackendNodeId =
      typeof params.ownerBackendNodeId === "number" ? params.ownerBackendNodeId : -1;
    const isCrossOrigin = !resolvesToEmbedderOrigin(url) && originOf(url) !== originOf(target.url);
    const parentFrame = target.frames.get(target.frameId);
    const frame = makeChildFrameState({
      frameId,
      parentFrameId: target.frameId,
      loaderId: mintLoaderId(),
      url,
      sandbox: childSandboxRestrictions(
        parentFrame?.sandbox ?? SANDBOX_ALLOW_ALL,
        typeof params.sandbox === "string" ? params.sandbox : null,
      ),
      name: typeof params.name === "string" ? params.name : "",
      ownerElementId: typeof params.id === "string" ? params.id : "",
      ownerBackendNodeId,
      isCrossOrigin,
      delaysLoadEvent: iframeDelaysLoadEvent(
        typeof params.loading === "string" ? params.loading : null,
      ),
    });
    target.frames.set(frameId, frame);
    const sessions = targetSessions(target, sessionId);
    for (const s of sessions) {
      ctx.emit({
        method: "Page.frameAttached",
        params: { frameId, parentFrameId: target.frameId },
        sessionId: s,
      });
    }
    emitFrameTarget(ctx, frame);
    emitFrameStartedLoading(ctx, target, frame, sessionId);
    emitFrameNavigated(ctx, target, frame, sessionId);
    const ts = Date.now() / MILLISECONDS_PER_SECOND;
    for (const s of sessions) {
      ctx.emit({
        method: "Page.lifecycleEvent",
        params: { frameId, loaderId: frame.loaderId, name: "init", timestamp: ts },
        sessionId: s,
      });
    }
    return;
  }
  // Unknown when a load of the page ends after its iframe was removed. The frame does not come
  // back then: an iframe that is inserted again is another frame.
  const frame = target.frames.get(frameId);
  if (!frame || frame.parentFrameId === null) return;
  if (event === "kitesurf.frameRestored") {
    const document = keptFrameDocument(target, params.key);
    if (!document) return;
    const startedBy = { origin: document.origin, key: String(params.key) };
    const load = loadFrameDocument(ctx, target, frame, document.url, startedBy);
    ctx.ctx.waitUntil(load.catch(() => {}));
    return;
  }
  if (event === "kitesurf.frameNavigated") {
    const url = typeof params.url === "string" && params.url ? params.url : frame.url;
    const urlChanged = url !== frame.url;
    // A new document commits its own response policy; a refusal is never inherited by the next
    // navigation of the same frame.
    frame.framePolicyBlocked = false;
    // page-script snapshots the owner attribute when the navigation starts; a later attribute
    // change only affects the next navigation.
    if (Object.prototype.hasOwnProperty.call(params, "sandbox")) {
      const parentFrame = target.frames.get(frame.parentFrameId);
      frame.sandbox = childSandboxRestrictions(
        parentFrame?.sandbox ?? SANDBOX_ALLOW_ALL,
        typeof params.sandbox === "string" ? params.sandbox : null,
      );
    }
    frame.startedBy = undefined;
    if (urlChanged) setFrameUrl(target, frame, url);
    emitFrameNavigated(ctx, target, frame, sessionId);
    if (urlChanged) {
      removeChildFrames(ctx, target, frame);
      teardownOopifStubForFrame(target, frame, "iframe src changed", ctx);
      emitFrameTarget(ctx, frame);
    }
    if (!frame.pageScript && !frame.oopifSpawning) {
      if (frameNeedsIsolate(frame)) {
        ctx.ctx.waitUntil(spawnOopifPipeline(ctx, target, frame).catch(() => {}));
      } else {
        announceParentHostedFrameContext(ctx, target, frame);
      }
    }
    return;
  }
  if (event === "kitesurf.frameLifecycle") {
    const name = typeof params.name === "string" ? params.name : null;
    if (name !== "DOMContentLoaded" && name !== "load") return;
    const sessions = targetSessions(target, sessionId);
    const ts = Date.now() / MILLISECONDS_PER_SECOND;
    for (const s of sessions) {
      ctx.emit({
        method: "Page.lifecycleEvent",
        params: { frameId, loaderId: frame.loaderId, name, timestamp: ts },
        sessionId: s,
      });
    }
    if (name === "DOMContentLoaded") {
      frame.lifecycle = "dcl";
    } else if (name === "load") {
      frame.lifecycle = "load";
      for (const s of sessions) {
        ctx.emit({
          method: "Page.frameStoppedLoading",
          params: { frameId },
          sessionId: s,
        });
      }
    }
    return;
  }
  if (event === "kitesurf.frameStoppedLoading") {
    if (frame.lifecycle === "load") return;
    const sessions = targetSessions(target, sessionId);
    for (const s of sessions) {
      ctx.emit({
        method: "Page.frameStoppedLoading",
        params: { frameId },
        sessionId: s,
      });
    }
    return;
  }
  if (event === "kitesurf.frameDetached") {
    detachFrame(ctx, target, frame, sessionId);
    return;
  }
  console.warn(`[kitesurf-iframe] unknown upstream event: ${event}`);
}

function emitChildFrameDclLoad(
  ctx: DispatchCtx,
  target: TargetState,
  frame: FrameState,
  sessionId: string | undefined,
): void {
  if (frame.parentFrameId === null) return;
  if (frame.lifecycle === "load") return;
  const sessions = targetSessions(target, sessionId);
  const ts = Date.now() / MILLISECONDS_PER_SECOND;
  for (const name of ["DOMContentLoaded", "load"] as const) {
    const params: Protocol.Page.LifecycleEventEvent = {
      frameId: frame.frameId,
      loaderId: frame.loaderId,
      name,
      timestamp: ts,
    };
    for (const s of sessions) {
      ctx.emit({ method: "Page.lifecycleEvent", params, sessionId: s });
    }
  }
  for (const s of sessions) {
    ctx.emit({
      method: "Page.frameStoppedLoading",
      params: { frameId: frame.frameId },
      sessionId: s,
    });
  }
  frame.lifecycle = "load";
}

async function loadChildFrame(
  ctx: DispatchCtx,
  target: TargetState,
  frame: FrameState,
  sessionId: string | undefined,
  depth: number = 1,
  ancestorUrls: ReadonlySet<string> = new Set(),
  budget: ChildFrameBudget,
): Promise<void> {
  const docPageOrigin = originOf(frame.url);
  const entryUrl = frame.url;
  const ancestorOrigins = frameAncestorOrigins(frame, target.frames, target.url);
  const embedder =
    frame.parentFrameId && frame.parentFrameId !== target.frameId
      ? target.frames.get(frame.parentFrameId)
      : undefined;
  // Child requests inherit the embedding document's URL and referrer policy.
  const childDocProps: CallerOutboundProps = {
    pageOrigin: docPageOrigin,
    // The embedder decides whether the frame may reach a private address.
    cookieSiteOrigin: frameCookieSiteOrigin(target, frame),
    // The embedder's URL and policy give the Referer a browser sends;
    // page-script reports the same value as the frame's document.referrer.
    pageUrl: embedder ? embedder.url : target.url,
    referrerPolicy: (embedder ? embedder.referrerPolicy : target.docReferrerPolicy) ?? undefined,
    mainFrameId: frame.frameId,
    mainLoaderId: frame.loaderId,
    allowDocumentBypass: true,
    walksOwnRedirects: true,
  };
  let html: string;
  let docBytes: number;
  let defaultStyle: string | undefined;
  const srcdoc = frame.srcdoc;
  if (srcdoc !== null) {
    // srcdoc wins over src and has no network document; relative URLs use the embedder's base.
    frame.url = "about:srcdoc";
    frame.baseUrl ??= embedder ? frameBaseUrl(embedder, target.url) : target.url;
    frame.mimeType = "text/html";
    frame.isCrossOrigin = false;
    frame.securityOrigin = frame.sandbox.sameOrigin ? originOf(frame.baseUrl) : "";
    html = srcdoc;
    // The parse input is page-controlled and can be large; it is consumed here.
    frame.srcdoc = null;
    docBytes = new TextEncoder().encode(html).byteLength;
  } else {
    const docOutbound = ctx.browser.sandboxOutbound.parent(childDocProps);
    let resp: Response;
    let finalUrl: string;
    const walkAbort = new AbortController();
    const walkTimer = setTimeout(
      () => walkAbort.abort(new Error("kitesurf: iframe document walk timeout")),
      IFRAME_DOC_WALK_BUDGET_MS,
    );
    try {
      const walk = await walkRedirects({
        url: frame.url,
        signal: walkAbort.signal,
        fetchHop: (hopReq) => docOutbound.fetch(hopReq),
        headers: {
          "x-kitesurf-allow-cross-origin": "1",
          "x-kitesurf-resource-type": "Document",
          "x-kitesurf-frame-id": frame.frameId,
          "x-kitesurf-initiator": "parser",
          accept: "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
          "sec-fetch-dest": "iframe",
          "sec-fetch-mode": "navigate",
          "sec-fetch-site": "same-origin",
        },
      });
      if (!walk.ok) {
        console.warn(`[kitesurf-iframe] too many redirects for ${frame.url}`);
        frame.readyState = "complete";
        return;
      }
      resp = walk.response;
      finalUrl = walk.finalUrl;
    } catch (err) {
      console.warn(
        `[kitesurf-iframe] fetch failed for ${frame.url}:`,
        err instanceof Error ? err.message : String(err),
      );
      frame.readyState = "complete";
      return;
    } finally {
      clearTimeout(walkTimer);
    }
    if (!resp.ok) {
      console.warn(`[kitesurf-iframe] fetch ${resp.status} for ${frame.url}`);
      frame.readyState = "complete";
      return;
    }
    if (finalUrl !== frame.url) {
      frame.url = finalUrl;
      frame.securityOrigin = originOf(finalUrl);
      frame.isCrossOrigin = originOf(finalUrl) !== originOf(target.url);
      if (frame.isCrossOrigin) {
        try {
          await resp.body?.cancel();
        } catch {}
        frame.readyState = "complete";
        emitFrameNavigated(ctx, target, frame, sessionId);
        return;
      }
    }
    const contentType = resp.headers.get("content-type") ?? "";
    // Check the terminal response's embedding policy before decoding or parsing its body. A
    // refused document keeps the frame in the tree with a blank parent-side document.
    const csp = resp.headers.get("content-security-policy");
    const policy = embeddingPolicyVerdict({
      cspHeaders: [csp],
      xFrameOptions: [resp.headers.get("x-frame-options")],
      destinationOrigin: committedOriginOfUrl(finalUrl, `${frame.frameId}:${frame.loaderId}`),
      ancestorOrigins,
    });
    if (!policy.allowed) {
      try {
        await resp.body?.cancel();
      } catch {}
      console.warn(`[kitesurf-iframe] refused ${finalUrl} by ${policy.directive ?? policy.reason}`);
      frame.framePolicyBlocked = true;
      frame.dom = null;
      frame.mimeType = "text/html";
      frame.readyState = "complete";
      return;
    }
    {
      const ct = contentType.split(";")[0]?.trim();
      if (ct) frame.mimeType = ct;
    }
    // Read before the grandchildren below are discovered and fetched.
    frame.referrerPolicy = resp.headers.get("referrer-policy");
    defaultStyle = resp.headers.get("default-style") ?? undefined;
    try {
      // Cap the read at what this navigation's child-document budget still admits.
      const read = await readCappedBytes(
        resp,
        Math.max(0, MAX_DOCUMENT_BYTES - budget.bytes),
        ctx.connectionId,
      );
      if (!read.ok) {
        console.warn(`[kitesurf-iframe] body read refused (${read.failure}) for ${frame.url}`);
        frame.readyState = "complete";
        return;
      }
      docBytes = read.bytes.byteLength;
      html = decodeHtmlBytes(read.bytes, contentType).html;
    } catch (err) {
      console.warn(
        `[kitesurf-iframe] body read failed for ${frame.url}:`,
        err instanceof Error ? err.message : String(err),
      );
      frame.readyState = "complete";
      return;
    }
  }
  const docBaseUrl = srcdoc !== null ? (frame.baseUrl ?? target.url) : frame.url;
  childFrameDoctypes.set(frame, leadingDoctypeOf(html));
  const strip = stripIframeScripts(html, frame.url);
  html = strip.html;
  if (frame.mimeType) {
    const m = frame.mimeType.toLowerCase();
    if (
      m === "text/xml" ||
      m === "application/xml" ||
      m === "application/xhtml+xml" ||
      m === "image/svg+xml"
    ) {
      html = html.replace(/\s+$/, "");
      if (m === "application/xhtml+xml") {
        const sniffHead = html.replace(/^\uFEFF?\s*/, "");
        if (needsXhtmlXmlProlog(sniffHead)) {
          html = '<?xml version="1.0" encoding="UTF-8"?>\n' + sniffHead;
        }
      }
    }
  }
  if (frame.detached || target.frames.get(frame.frameId) !== frame) {
    frame.readyState = "complete";
    return;
  }
  // The response policy was checked against the ancestry when the fetch started. If a parent
  // committed another document meanwhile, this response must not commit.
  if (
    !sameAncestorOrigins(ancestorOrigins, frameAncestorOrigins(frame, target.frames, target.url))
  ) {
    console.warn(`[kitesurf-iframe] ancestry changed before ${frame.url} committed`);
    frame.readyState = "complete";
    return;
  }
  // Check and charge synchronously around the parse, so concurrent branches cannot both claim
  // the same remaining bytes.
  if (budget.bytes + docBytes > MAX_DOCUMENT_BYTES) {
    if (!budget.bytesWarned) {
      budget.bytesWarned = true;
      console.warn(
        `[kitesurf-iframe] child document budget spent at ${frame.url}; ` +
          `further child documents not parsed`,
      );
    }
    frame.readyState = "complete";
    return;
  }
  try {
    frame.dom = createDom(html, docBaseUrl, false, defaultStyle);
    budget.bytes += docBytes;
    frame.domBytes = docBytes;
    frame.domBudget = budget;
    frame.readyState = "interactive";
    frame.hasScript = strip.count > 0;
  } catch (err) {
    console.warn(
      `[kitesurf-iframe] parse failed for ${frame.url}:`,
      err instanceof Error ? err.message : String(err),
    );
    frame.dom = null;
    frame.hasScript = true;
  }

  if (frame.dom && depth < MAX_IFRAME_DEPTH) {
    const nextAncestors = new Set(ancestorUrls);
    nextAncestors.add(frame.url);
    nextAncestors.add(entryUrl);
    const grandchildren = discoverChildFramesFor(target, frame, frame.dom, budget);
    if (grandchildren.length > 0) {
      const attachableGrandchildren = grandchildren.filter(
        (frame) => frame.parentFrameId !== null && frame.lifecycle === "init",
      );
      emitChildFrameAttachAndStart(
        ctx,
        target.frames,
        attachableGrandchildren,
        targetSessions(target, sessionId),
        target.crossOriginIsolated === true,
      );
      const waits: Promise<void>[] = [];
      for (const gc of grandchildren) {
        const cycled = nextAncestors.has(gc.url);
        if (cycled) {
          console.warn(`[kitesurf-iframe] cycle detected, skipping fetch for ${gc.url}`);
        }
        // An opaque grandchild has no same-origin view for this document to install.
        if (
          gc.isCrossOrigin ||
          gc.url === "about:blank" ||
          gc.url === "" ||
          !gc.sandbox.sameOrigin ||
          cycled
        ) {
          gc.readyState = "complete";
          gc.pendingLoad = Promise.resolve();
          continue;
        }
        const p = loadChildFrame(ctx, target, gc, sessionId, depth + 1, nextAncestors, budget);
        gc.pendingLoad = p;
        waits.push(p);
      }
      if (waits.length > 0) await Promise.all(waits);
    } else if (depth + 1 >= MAX_IFRAME_DEPTH) {
      if (findIframes(frame.dom).length > 0) {
        console.warn(
          `[kitesurf-iframe] MAX_IFRAME_DEPTH=${MAX_IFRAME_DEPTH} reached at ${frame.url}; nested iframes not discovered`,
        );
      }
    }
  }

  frame.readyState = "complete";
}

// The raw child document's doctype, kept per frame: installIframeContent receives the child's DOM
// snapshot, which drops it, and a document type's identifiers cannot be recovered from the tree.
// A frame reused for a new document overwrites the entry, so a stale doctype never leaks.
const childFrameDoctypes = new WeakMap<FrameState, IframeDoctype | null>();

const DOCTYPE_OPEN = "<!doctype";

function isHtmlSpace(char: string | undefined): boolean {
  return char === " " || char === "\t" || char === "\n" || char === "\r" || char === "\f";
}

function skipHtmlSpace(html: string, at: number): number {
  let i = at;
  while (i < html.length && isHtmlSpace(html[i])) i++;
  return i;
}

// The leading trivia is whitespace, comments and XML declarations or processing instructions. A
// lazy regex can backtrack across many empty comments, so this scans forward once.
function skipLeadingDoctypeTrivia(html: string): number {
  let i = 0;
  for (;;) {
    i = skipHtmlSpace(html, i);
    if (html.startsWith("<!--", i)) {
      const end = html.indexOf("-->", i + 4);
      if (end < 0) return html.length;
      i = end + 3;
    } else if (html.startsWith("<?", i)) {
      const end = html.indexOf("?>", i + 2);
      if (end < 0) return html.length;
      i = end + 2;
    } else {
      return i;
    }
  }
}

function readDoctypeId(html: string, at: number): { value: string; end: number } | null {
  const quote = html[at];
  if (quote !== '"' && quote !== "'") return null;
  const close = html.indexOf(quote, at + 1);
  return close < 0 ? null : { value: html.slice(at + 1, close), end: close + 1 };
}

// Past an internal subset: `[` through its closing `]`, skipping quoted declarations. An XML
// internal subset does not nest.
function skipDoctypeSubset(html: string, at: number): number {
  let quote: string | null = null;
  for (let i = at + 1; i < html.length; i++) {
    const char = html[i];
    if (quote !== null) {
      if (char === quote) quote = null;
    } else if (char === '"' || char === "'") {
      quote = char;
    } else if (char === "]") {
      return i + 1;
    }
  }
  return html.length;
}

/** The leading doctype's identifiers, or null when the document opens with none. */
function leadingDoctypeOf(html: string): IframeDoctype | null {
  let i = skipLeadingDoctypeTrivia(html);
  if (html.slice(i, i + DOCTYPE_OPEN.length).toLowerCase() !== DOCTYPE_OPEN) return null;
  i += DOCTYPE_OPEN.length;
  if (!isHtmlSpace(html[i])) return null;
  i = skipHtmlSpace(html, i);

  let nameEnd = i;
  while (
    nameEnd < html.length &&
    !isHtmlSpace(html[nameEnd]) &&
    html[nameEnd] !== ">" &&
    html[nameEnd] !== "["
  ) {
    nameEnd++;
  }
  const name = html.slice(i, nameEnd);
  if (!name) return null;
  i = skipHtmlSpace(html, nameEnd);

  let publicId = "";
  let systemId = "";
  const keyword = html.slice(i, i + 6).toLowerCase();
  if (keyword === "public" || keyword === "system") {
    if (!isHtmlSpace(html[i + 6])) return null;
    i = skipHtmlSpace(html, i + 6);
    const first = readDoctypeId(html, i);
    if (!first) return null;
    i = skipHtmlSpace(html, first.end);
    if (keyword === "system") {
      systemId = first.value;
    } else {
      publicId = first.value;
      const second = readDoctypeId(html, i);
      if (second) {
        systemId = second.value;
        i = skipHtmlSpace(html, second.end);
      }
    }
  }
  if (html[i] === "[") i = skipDoctypeSubset(html, i);
  i = skipHtmlSpace(html, i);
  return html[i] === ">" ? { name, publicId, systemId } : null;
}

function stripIframeScripts(html: string, url: string): { html: string; count: number } {
  const spans = htmlTagSpans(html, "script", true);
  const count = spans.length;
  const stripped = removeHtmlTagSpans(html, spans);
  if (count > 0) {
    console.warn(
      `[kitesurf-iframe] stripped ${count} <script> tag(s) from ${url} ` +
        `(parent-side contentDocument stays script-free; OOPIF handles frame scripts)`,
    );
  }
  return { html: stripped, count };
}

function findBaseHref(dom: DomHandle): string | null {
  let ids: Int32Array;
  try {
    ids = dom.querySelectorAll("base[href]");
  } catch {
    return null;
  }
  for (const id of ids) {
    if (id < 0) continue;
    const info = safeNodeInfo(dom, id);
    const href = readAttr(info?.attributes, "href");
    if (href) return href;
  }
  return null;
}

function safeNodeInfo(dom: DomHandle, id: number): ParsedNodeInfo | null {
  try {
    return dom.nodeInfo(id) as ParsedNodeInfo;
  } catch {
    return null;
  }
}

function resolveBaseUrl(dom: DomHandle, pageUrl: string): string {
  const base = findBaseHref(dom);
  if (base) {
    try {
      return new URL(base, pageUrl).toString();
    } catch {}
  }
  return pageUrl;
}

async function inlineStylesheets(
  dom: DomHandle,
  pageUrl: string,
  sandboxOutbound: SandboxOutboundOverride,
  connectionId: string,
  {
    cache,
    tracker,
    loaderId,
    frameId,
  }: {
    cache?: StyleCache;
    tracker?: NetworkEventTracker;
    loaderId?: string;
    frameId?: string;
  } = {},
): Promise<void> {
  const links = findStylesheetLinks(dom);
  if (links.length === 0) return;

  const baseUrl = resolveBaseUrl(dom, pageUrl);

  let pageOrigin = "";
  try {
    pageOrigin = new URL(pageUrl).origin;
  } catch {}
  const outbound = sandboxOutbound.parent({
    pageOrigin,
    mainFrameId: frameId ?? "",
    mainLoaderId: loaderId ?? "",
  });

  type Task = {
    nodeId: number;
    href: string;
    resolved: string;
    css?: string;
  };
  const tasks: Task[] = [];

  for (const { nodeId, href } of links) {
    let resolved: string;
    try {
      resolved = new URL(href, baseUrl).toString();
    } catch {
      continue;
    }
    tasks.push({ nodeId, href, resolved });
  }

  if (tasks.length === 0) return;

  const now = Date.now();
  const fetchTasks: Task[] = [];
  // Aggregate inlining budget for this capture, in UTF-16 bytes (two per code unit, a
  // conservative DOM cost). Refused sheets are dropped like a failed load, never partially
  // copied, so repeated links to one cached sheet cannot multiply it into shared engine memory.
  let remaining = MAX_STYLESHEET_BYTES;
  const admit = (css: string, url: string): boolean => {
    const cost = 2 * css.length;
    if (!Number.isSafeInteger(cost) || cost > remaining) {
      console.warn(`[kitesurf-css] inline budget exhausted (${cost} bytes): ${url}`);
      return false;
    }
    remaining -= cost;
    return true;
  };
  for (const t of tasks) {
    const hit = cache?.get(t.resolved);
    if (hit && now - hit.fetchedAt < STYLE_CACHE_TTL_MS) {
      if (admit(hit.css, t.resolved)) t.css = hit.css;
      if (tracker && loaderId && frameId) {
        const reqId = tracker.beginRequest({
          url: t.resolved,
          method: "GET",
          headers: { accept: "text/css,*/*;q=0.1" },
          type: "Stylesheet",
          initiator: { type: "parser", url: pageUrl },
          loaderId,
          frameId,
        });
        tracker.completeRequest(reqId, {
          url: t.resolved,
          status: 200,
          statusText: "OK",
          headers: { "content-type": "text/css" },
          mimeType: "text/css",
          bodyLength: hit.css.length,
          body: hit.css,
          bodyBase64Encoded: false,
          fromDiskCache: true,
        });
      }
    } else {
      fetchTasks.push(t);
    }
  }

  await Promise.all(
    fetchTasks.map(async (t) => {
      const reqHeaders = {
        accept: "text/css,*/*;q=0.1",
        "x-kitesurf-page-origin": pageOrigin,
        "user-agent":
          "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/145.0.0.0 Safari/537.36",
      };
      const reqId =
        tracker && loaderId && frameId
          ? tracker.beginRequest({
              url: t.resolved,
              method: "GET",
              headers: reqHeaders,
              type: "Stylesheet",
              initiator: { type: "parser", url: pageUrl },
              loaderId,
              frameId,
            })
          : null;

      try {
        const walk = await walkRedirects({
          url: t.resolved,
          headers: reqHeaders,
          signal: AbortSignal.timeout(SHEET_WALK_BUDGET_MS),
          fetchHop: (hopReq) => outbound.fetch(hopReq),
        });
        if (!walk.ok) {
          if (reqId && tracker) {
            tracker.failRequest(reqId, "net::ERR_TOO_MANY_REDIRECTS");
          }
          return;
        }
        const resp = walk.response;
        if (resp.status >= 200 && resp.status < 300) {
          const read = await readCappedText(resp, MAX_STYLESHEET_BYTES, connectionId);
          if (!read.ok) {
            console.warn(`[kitesurf-css] stylesheet read refused (${read.failure}): ${t.resolved}`);
            if (reqId && tracker) {
              tracker.failRequest(reqId, cappedErrorText(read.failure));
            }
            return;
          }
          const css = read.text;
          if (admit(css, t.resolved)) t.css = css;
          if (cache) cache.set(t.resolved, { css, fetchedAt: now });
          if (reqId && tracker) {
            tracker.completeRequest(reqId, {
              url: t.resolved,
              status: resp.status,
              statusText: resp.statusText,
              headers: headersToRecord(resp.headers),
              mimeType: resp.headers.get("content-type") ?? "text/css",
              bodyLength: css.length,
              body: css,
              bodyBase64Encoded: false,
            });
          }
        } else if (reqId && tracker) {
          tracker.completeRequest(reqId, {
            url: t.resolved,
            status: resp.status,
            statusText: resp.statusText,
            headers: headersToRecord(resp.headers),
            mimeType: resp.headers.get("content-type") ?? "text/css",
            bodyLength: 0,
          });
        }
      } catch (err) {
        if (reqId && tracker) {
          tracker.failRequest(reqId, err instanceof Error ? err.message : String(err));
        }
      }
    }),
  );

  for (const t of tasks) {
    try {
      if (t.css !== undefined) {
        const styleId = dom.createElement("style");
        dom.applyOps(
          JSON.stringify([
            {
              kind: "setAttribute",
              node: styleId,
              name: "data-cs-inlined-from",
              value: t.href,
            },
          ]),
        );
        const textId = dom.createTextNode(t.css);
        dom.appendChildNode(styleId, textId);
        dom.replaceChildNode(styleId, t.nodeId);
      } else {
        dom.removeNode(t.nodeId);
      }
    } catch (err) {
      console.warn(
        "kitesurf: inlineStylesheets mutation failed for",
        t.href,
        err instanceof Error ? err.message : String(err),
      );
    }
  }
}

function clampInt(v: unknown, min: number, max: number, fallback: number): number {
  if (typeof v !== "number" || !Number.isFinite(v)) return fallback;
  const n = Math.floor(v);
  if (n < min) return min;
  if (n > max) return max;
  return n;
}

const POLL_INTERVAL_MS = 33;
const IDLE_SCREENCAST_WAKE_MS = 1000;
const RENDER_FAILURE_LIMIT = 20;
const NO_DOCUMENT_YET = "no document loaded";
const NO_DOCUMENT_BACKOFF_MS = 1_000;
const ACK_TIMEOUT_MS = 30_000;

async function screencastLoop(
  ctx: DispatchCtx,
  target: TargetState,
  state: ScreencastState,
): Promise<void> {
  let skipCounter = 0;
  let placeholderConfigurationVersion = -1;
  let noDocPlaceholderSent = false;

  console.log(
    `[kitesurf-screencast] loop start target=${target.targetId} ` +
      `format=${state.format} quality=${state.quality} ` +
      `maxWidth=${state.maxWidth} maxHeight=${state.maxHeight} ` +
      `everyNthFrame=${state.everyNthFrame}`,
  );
  const now = makeWallClock(ctx.env);
  const loopStartedAt = now();
  let exitReason = "unknown";
  type InFlightRender = {
    promise: ReturnType<typeof renderViaPageRenderer>;
    isCurrent: () => boolean;
    seq: number;
    settled: boolean;
  };
  let inFlight: InFlightRender | null = null;
  let seqGeneration = target.navigateGeneration;
  const renderedOrInFlightSeq = (): number =>
    Math.max(state.lastRenderedMutationSeq, inFlight?.isCurrent() ? inFlight.seq : -1);
  const autoStopForAck = (why: string): void => {
    console.warn(`kitesurf: screencast auto-stop ${why}`);
    state.stopped = true;
    ctx.browser.screencasts.delete(target.targetId);
    stopAndRemoveWheelQueue(ctx.browser, target.targetId, state.ownerSessionId, state.wheelQueue);
  };
  try {
    const sendPlaceholder = async (): Promise<boolean> => {
      try {
        const { renderHtmlToImage } = await import("../wasm.ts");
        const bytes = renderHtmlToImage(
          PLACEHOLDER_HTML,
          "https://kitesurf.local/",
          state.maxWidth,
          state.maxHeight,
          state.format,
          state.quality,
        );
        if (
          bytes.length === 0 ||
          state.stopped ||
          ctx.browser.wsClosing ||
          ctx.browser.screencasts.get(target.targetId) !== state ||
          state.configurationVersion !== state.appliedConfigurationVersion
        ) {
          return false;
        }
        emitFrame(bytes, -1);
        return true;
      } catch (err) {
        console.warn("kitesurf: placeholder frame render threw", err);
        return false;
      }
    };

    const sendPlaceholderIfNeeded = async (): Promise<void> => {
      if (
        placeholderConfigurationVersion === state.appliedConfigurationVersion ||
        state.frameSeq - state.lastAckedSeq >= state.maxInFlight
      ) {
        return;
      }
      if (await sendPlaceholder()) {
        placeholderConfigurationVersion = state.appliedConfigurationVersion;
      }
    };

    const emitFrame = (bytes: Uint8Array, mutationSeq: number, scrollX = 0, scrollY = 0) => {
      state.lastRenderedMutationSeq = mutationSeq;
      state.frameSeq += 1;
      const sid = state.frameSeq;
      if (state.pendingAckSessionId === null) {
        state.pendingAckSessionId = sid;
        state.pendingAckSetAt = now();
      }

      const recipient = state.ownerSessionId;

      const data = bytesToBase64(bytes);
      ctx.emit({
        method: "Page.screencastFrame",
        params: {
          data,
          metadata: {
            offsetTop: 0,
            pageScaleFactor: 1,
            deviceWidth: state.maxWidth,
            deviceHeight: state.maxHeight,
            scrollOffsetX: scrollX,
            scrollOffsetY: scrollY,
            timestamp: now() / MILLISECONDS_PER_SECOND,
          },
          sessionId: sid,
        },
        sessionId: recipient,
      });
    };

    let targetPeriod = state.pollIntervalMs;
    let ackPollCap = Math.max(
      MIN_ACK_POLL_INTERVAL_MS,
      Math.min(MAX_ACK_POLL_INTERVAL_MS, targetPeriod),
    );
    let pacingConfigurationVersion = state.appliedConfigurationVersion;
    let nextFrameDue = 0;
    let idleUntil = 0;

    const nap = (ms: number): Promise<void> =>
      new Promise((resolve) => {
        const done = (): void => {
          if (state.wake === wake) state.wake = undefined;
          resolve();
        };
        let timer = setTimeout(done, ms);
        const wake = (): void => {
          clearTimeout(timer);
          timer = setTimeout(done, 0);
        };
        state.wake = wake;
      });

    async function settle(pending: InFlightRender): Promise<void> {
      const viaRenderer = await pending.promise;
      if (!pending.isCurrent()) return;
      if ("failed" in viaRenderer) {
        state.lastRenderError = viaRenderer.failed;
        state.framesDropped += 1;
        if (viaRenderer.stage !== "record") return;
        if (viaRenderer.failed.includes(NO_DOCUMENT_YET)) {
          if (!noDocPlaceholderSent && (await sendPlaceholder())) {
            noDocPlaceholderSent = true;
          }
          await new Promise<void>((resolve) => setTimeout(resolve, NO_DOCUMENT_BACKOFF_MS));
          return;
        }
        state.consecutiveRenderFailures += 1;
        if (state.consecutiveRenderFailures >= RENDER_FAILURE_LIMIT) {
          console.warn(
            "kitesurf: screencast record failed " +
              `${state.consecutiveRenderFailures}x (${viaRenderer.failed})` +
              " — placeholder until next navigate.",
          );
          ctx.browser.dedicatedWorkers.terminateTarget(target.targetId, "render failure");
          void retireStub(target, "renderFailure", "screencast: persistent record failure", {
            budget: ctx.browser.workerBudget,
          });
          placeholderConfigurationVersion = -1;
          state.consecutiveRenderFailures = 0;
        }
        return;
      }
      state.consecutiveRenderFailures = 0;
      state.lastRenderError = null;
      noDocPlaceholderSent = false;
      if (viaRenderer.unchanged) {
        if (viaRenderer.seq > state.lastRenderedMutationSeq) {
          state.lastRenderedMutationSeq = viaRenderer.seq;
        }
        return;
      }
      if (viaRenderer.bytes && viaRenderer.bytes.length > 0) {
        while (state.frameSeq - state.lastAckedSeq >= state.maxInFlight) {
          if (!pending.isCurrent()) break;
          if (
            state.pendingAckSessionId !== null &&
            now() - state.pendingAckSetAt > ACK_TIMEOUT_MS
          ) {
            autoStopForAck("waiting for ack before emit");
            break;
          }
          await nap(ackPollCap);
        }
        if (!pending.isCurrent()) return;
        emitFrame(viaRenderer.bytes, viaRenderer.seq, viaRenderer.scrollX, viaRenderer.scrollY);
      }
    }

    while (!state.stopped) {
      const now0 = now();
      const until = nextFrameDue - now0;
      await nap(idleUntil > now0 ? idleUntil - now0 : until > 0 ? Math.min(until, ackPollCap) : 1);
      idleUntil = 0;
      if (state.stopped) break;
      if (
        state.configurationVersion === state.appliedConfigurationVersion &&
        state.appliedConfigurationVersion !== pacingConfigurationVersion
      ) {
        pacingConfigurationVersion = state.appliedConfigurationVersion;
        targetPeriod = state.pollIntervalMs;
        ackPollCap = Math.max(
          MIN_ACK_POLL_INTERVAL_MS,
          Math.min(MAX_ACK_POLL_INTERVAL_MS, targetPeriod),
        );
        nextFrameDue = 0;
      }

      ctx.browser.networkEvents.drain();

      if (state.pendingAckSessionId !== null) {
        const elapsed = now() - state.pendingAckSetAt;
        if (elapsed > ACK_TIMEOUT_MS) {
          autoStopForAck(`after ${elapsed} ms with no ack`);
          break;
        }
      }
      if (inFlight?.settled && state.frameSeq - state.lastAckedSeq < state.maxInFlight) {
        const done = inFlight;
        inFlight = null;
        await settle(done);
        if (state.stopped) break;
        if (now() < nextFrameDue) continue;
      }

      const nowGate = now();
      if (nowGate < nextFrameDue) continue;
      nextFrameDue =
        nextFrameDue === 0 || nowGate - nextFrameDue > targetPeriod
          ? nowGate + targetPeriod
          : nextFrameDue + targetPeriod;

      if (state.configurationVersion !== state.appliedConfigurationVersion) {
        continue;
      }

      if (!target.pageScript) {
        await sendPlaceholderIfNeeded();
        if (inFlight) {
          const stale = inFlight.promise;
          inFlight = null;
          await stale.catch(() => {});
        }
        continue;
      }

      placeholderConfigurationVersion = -1;

      pumpOopifFrames(ctx, target);

      const canIdle =
        seqGeneration === target.navigateGeneration &&
        !inFlight &&
        ![...target.frames.values()].some((f) => f.pageScript);
      state.paintDirty = false;
      const pump = await pumpPageTasks(
        ctx,
        target,
        PUMP_TASKS_TIMEOUT_MS,
        canIdle ? state.lastRenderedMutationSeq : undefined,
        targetPeriod,
      );
      if (state.stopped) break;
      if (pump?.nextRafDelayMs !== undefined && pump.nextRafDelayMs > 0) {
        nextFrameDue = Math.min(nextFrameDue, now() + pump.nextRafDelayMs);
      }
      if (pump?.idle && !inFlight && !state.paintDirty) {
        idleUntil = now() + IDLE_SCREENCAST_WAKE_MS;
      }

      if (seqGeneration !== target.navigateGeneration) {
        seqGeneration = target.navigateGeneration;
        state.lastRenderedMutationSeq = -1;
      }

      let next: InFlightRender | null = null;
      dispatch: {
        if (state.maxInFlight <= 1) {
          if (!pump) break dispatch;
          if (pump.seq <= renderedOrInFlightSeq() && !pump.animating) {
            break dispatch;
          }
        }

        if (state.everyNthFrame > 1) {
          skipCounter++;
          if (skipCounter < state.everyNthFrame) break dispatch;
          skipCounter = 0;
        }

        const renderGeneration = target.navigateGeneration;
        const renderPageScript = target.pageScript;
        if (!renderPageScript) break dispatch;
        const renderConfigurationVersion = state.configurationVersion;
        const renderIsCurrent = () =>
          !state.stopped &&
          !ctx.browser.wsClosing &&
          ctx.browser.screencasts.get(target.targetId) === state &&
          target.navigateGeneration === renderGeneration &&
          target.pageScript === renderPageScript &&
          state.configurationVersion === renderConfigurationVersion &&
          state.appliedConfigurationVersion === renderConfigurationVersion;
        if (!renderIsCurrent()) break dispatch;
        const render: InFlightRender = {
          seq: pump?.seq ?? -1,
          settled: false,
          promise: renderViaPageRenderer(ctx, target, {
            format: state.format,
            quality: state.quality,
            omitBackground: false,
            sinceSeq: state.lastRenderedMutationSeq,
            partialKey: partialKeyFor(ctx, target),
          }),
          isCurrent: renderIsCurrent,
        };
        const markSettled = (): void => {
          render.settled = true;
          state.wake?.();
        };
        render.promise.then(markSettled, markSettled);
        next = render;
      }

      const pending = inFlight;
      inFlight = next;
      if (!pending) {
        // Nothing is pipelined behind the initial frame; emit it as soon as it resolves.
        if (inFlight && state.frameSeq === 0) {
          const first = inFlight;
          inFlight = null;
          await settle(first);
        }
        continue;
      }
      await settle(pending);
    }
  } finally {
    if (inFlight) {
      await inFlight.promise.catch(() => {});
    }
    exitReason = state.stopped ? "state.stopped" : exitReason;
    const elapsed = now() - loopStartedAt;
    console.log(
      `[kitesurf-screencast] loop end target=${target.targetId} ` +
        `reason=${exitReason} elapsedMs=${elapsed} ` +
        `frameSeq=${state.frameSeq} ` +
        `pendingAck=${state.pendingAckSessionId}`,
    );
  }
}

const PLACEHOLDER_HTML = `<!doctype html>
<html><head><meta charset="utf-8"><title>kitesurf</title>
<style>
  html,body{margin:0;padding:0;background:#1e1e1e;color:#bbb;font:14px sans-serif;height:100%}
  body{display:flex;align-items:center;justify-content:center;height:100vh}
  .panel{text-align:center}
  .panel .title{color:#eee;font-size:18px;margin-bottom:8px}
  .panel .sub{font-size:13px;color:#888}
</style></head>
<body><div class="panel">
  <div class="title">kitesurf</div>
  <div class="sub">waiting for navigation…</div>
</div></body></html>`;

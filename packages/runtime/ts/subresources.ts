// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Subresource, font, module-script, image, and frame loading helpers.

import {
  IMAGE_FETCH_CONCURRENCY,
  MAX_MODULE_BYTES,
  MAX_MODULE_DEPTH,
  MAX_MODULE_SCRIPTS,
  textDecoder,
  textEncoder,
} from "./constants.ts";
import { gateRequest, gateUrl, nextGateRequestId } from "./gate.ts";
import {
  decodeDataUrl,
  followRedirects,
  isCrossOriginUrl,
  packEngineImageRef,
  sendOutbound,
} from "./http.ts";
import {
  absolutizeCssUrls,
  applyFontMetaToContentType,
  cleanCssCdata,
  decodeHtmlAttr,
  decodeHtmlResponseBytes,
  firstSrcsetUrl,
  insertScriptBeforeBodyClose,
  normalizeImageContentType,
  scanCssUrls,
  stripXhtmlStyleCdata,
} from "./html-css-scan.ts";
import {
  buildModuleBundle,
  extractModulePreloads,
  extractModuleScripts,
  moduleSourceSpecs,
  resolveModuleSpecifier,
} from "./js-modules.ts";
import type { GateRequest } from "@kitesurf/jsrpc-types/page-script";
import type {
  FollowRedirectsResult,
  HeaderPair,
  JsonRecord,
  ModuleEntry,
  SessionHost,
  SubresourceSpec,
} from "./types.ts";

interface ModuleQueueItem {
  url: string;
  depth: number;
}

interface ModuleDefsState {
  defs: Map<string, string>;
  queued: Set<string>;
  queue: ModuleQueueItem[];
  bytes: number;
  failed: Set<string>;
}

interface ImageAttributes {
  src: string;
  srcset: string;
  loading: string;
}

interface PreparedPreloadBody {
  body: Uint8Array;
  contentType: string;
  cssText: string;
}

interface PictureScanResult {
  sourceUrl: string;
  imgIds: number[];
}

interface AttachedFrameDocument {
  html: string;
  finalUrl: string;
  crossOrigin: boolean;
}

function asRecord(value: unknown): JsonRecord | null {
  if (!value || typeof value !== "object") return null;
  return value as JsonRecord;
}

function numberArrayOrEmpty(value: unknown): number[] {
  return Array.isArray(value) ? (value as number[]) : [];
}

function unknownArrayOrEmpty(value: unknown): unknown[] {
  return Array.isArray(value) ? value : [];
}

function cdpCall(session: SessionHost, method: string, params?: JsonRecord): JsonRecord | null {
  const response: unknown = session.wasm.cdp(method, params);
  return asRecord(response);
}

function cdpResultField(
  session: SessionHost,
  method: string,
  params?: JsonRecord,
): JsonRecord | null {
  return asRecord(cdpCall(session, method, params)?.result);
}

export async function cancelResponseBody(response: Response | null | undefined): Promise<void> {
  try {
    await response?.body?.cancel?.();
  } catch {}
}

export async function raceClosed<T>(
  session: SessionHost,
  promise: Promise<T>,
  fallback?: T,
): Promise<T | null> {
  const resolvedFallback: T | null = fallback === undefined ? null : fallback;
  if (session.closed) return resolvedFallback;
  try {
    return await Promise.race([
      Promise.resolve(promise),
      session.closedPromise.then(() => resolvedFallback),
    ]);
  } catch {
    return resolvedFallback;
  }
}

export async function readResponseBytes(
  session: SessionHost,
  response: Response,
): Promise<Uint8Array | null> {
  const buffer = await raceClosed(session, response.arrayBuffer(), null);
  if (!buffer) return null;
  return new Uint8Array(buffer);
}

export async function readResponseText(
  session: SessionHost,
  response: Response,
): Promise<string | null> {
  const text = await raceClosed(session, response.text(), null);
  return typeof text === "string" ? text : null;
}

export async function fetchOutboundResource(
  session: SessionHost,
  url: string,
  headers?: HeaderPair[],
  redirectMode = "follow",
): Promise<FollowRedirectsResult | null> {
  if (session.closed) return null;
  const requestHeaders = headers ?? [];
  try {
    const initial = await raceClosed(
      session,
      sendOutbound(session, url, "GET", requestHeaders, null),
      null,
    );
    if (!initial) return null;
    return await raceClosed(
      session,
      followRedirects(session, initial, url, "GET", requestHeaders, null, redirectMode),
      null,
    );
  } catch {
    return null;
  }
}

function preloadDataSubresource(session: SessionHost, sub: SubresourceSpec): boolean {
  const decoded = decodeDataUrl(sub.url);
  if (!decoded || decoded.bytes.byteLength === 0) return false;
  const dataType =
    sub.kind === "Font"
      ? applyFontMetaToContentType(decoded.contentType, sub.fontMeta)
      : decoded.contentType;
  session.wasm.preload(sub.url, 200, dataType, decoded.bytes);
  session.preloaded.add(sub.url);
  return true;
}

function buildPreloadHeaders(sub: SubresourceSpec): HeaderPair[] {
  const cors = sub.cors || "no-cors";
  const headers: HeaderPair[] = [
    ["x-kitesurf-resource-type", sub.kind],
    ["x-kitesurf-initiator", "parser"],
    ["x-kitesurf-credentials", "same-origin"],
  ];
  if (sub.kind === "Stylesheet") {
    headers.push(["x-kitesurf-stylesheet-cors", cors]);
  } else if (sub.kind === "Script") {
    headers.push(["x-kitesurf-script-cors", cors]);
  } else {
    headers.push(["x-kitesurf-allow-cross-origin", "1"]);
    headers.push([sub.kind === "Font" ? "x-kitesurf-font-cors" : "x-kitesurf-image-cors", cors]);
  }
  return headers;
}

function subresourceFallbackType(kind: string): string {
  const fallbackTypes: Record<string, string> = {
    Stylesheet: "text/css",
    Script: "text/javascript",
    Image: "application/octet-stream",
    Font: "font/woff2",
  };
  return fallbackTypes[kind] || "application/octet-stream";
}

async function storeEngineImageRef(
  session: SessionHost,
  url: string,
  response: Response,
  engineRef: Uint8Array,
): Promise<boolean> {
  await cancelResponseBody(response);
  const type = "application/x-kitesurf-engine-image; ks-origin=tainted";
  session.wasm.preload(url, 200, type, engineRef);
  session.preloaded.add(url);
  if (session.pageLoaded) session.markPaintDirty();
  return true;
}

function isGzipStylesheet(kind: string, body: Uint8Array): boolean {
  return (
    kind === "Stylesheet" &&
    body.byteLength >= 2 &&
    body[0] === 0x1f &&
    body[1] === 0x8b &&
    typeof DecompressionStream === "function"
  );
}

async function gunzipBody(body: Uint8Array): Promise<Uint8Array> {
  try {
    const ds = new DecompressionStream("gzip");
    const blob = new Blob([new Uint8Array(body).buffer]);
    const stream = blob.stream().pipeThrough(ds);
    return new Uint8Array(await new Response(stream).arrayBuffer());
  } catch {
    return body;
  }
}

async function preparePreloadBody(
  sub: SubresourceSpec,
  contentType: string,
  body: Uint8Array,
): Promise<PreparedPreloadBody | null> {
  let nextType = contentType;
  let nextBody = body;
  let cssText = "";
  if (sub.kind === "Image") {
    nextType = normalizeImageContentType(sub.url, nextType, nextBody);
    if (nextBody.byteLength === 0) return null;
  }
  if (sub.kind === "Font") {
    nextType = applyFontMetaToContentType(nextType, sub.fontMeta);
  }
  if (isGzipStylesheet(sub.kind, nextBody)) nextBody = await gunzipBody(nextBody);
  if (sub.kind === "Stylesheet" && nextBody.byteLength > 0) {
    cssText = absolutizeCssUrls(cleanCssCdata(textDecoder.decode(nextBody)), sub.url);
    nextBody = textEncoder.encode(cssText);
  }
  return { body: nextBody, contentType: nextType, cssText };
}

function fontMetaKey(meta: SubresourceSpec["fontMeta"]): string {
  if (!meta) return "";
  return `${meta.weight}\u0000${meta.style}`;
}

function cssSpecKind(kind: string): "Stylesheet" | "Font" | "Image" {
  if (kind === "stylesheet") return "Stylesheet";
  if (kind === "font") return "Font";
  return "Image";
}

function resolveCssUrl(value: string, baseUrl: string): string {
  if (/^data:/i.test(value)) {
    try {
      return new URL(value).href;
    } catch {
      return value;
    }
  }
  try {
    return new URL(value, baseUrl).href;
  } catch {
    return "";
  }
}

function scanCssSubresources(baseUrl: string, cssText: string): SubresourceSpec[] {
  const extra: SubresourceSpec[] = [];
  const seen = new Set<string>();
  scanCssUrls(cssText, (kind, rawUrl, fontMeta) => {
    const value = String(rawUrl ?? "").trim();
    if (!value) return;
    const url = resolveCssUrl(value, baseUrl);
    if (!url) return;
    if (!/^https?:/i.test(url) && !/^data:/i.test(url)) return;
    const wireKind = cssSpecKind(kind);
    const key = `${wireKind}:${url}:${fontMetaKey(fontMeta)}`;
    if (seen.has(key)) return;
    seen.add(key);
    const child: SubresourceSpec = { url, kind: wireKind };
    if (fontMeta && (fontMeta.weight || fontMeta.style)) child.fontMeta = fontMeta;
    if (wireKind === "Stylesheet") child.import = true;
    extra.push(child);
  });
  return extra;
}

function injectStyleElementFallback(session: SessionHost, cssText: string): void {
  try {
    session.wasm.cdp("Runtime.evaluate", {
      expression:
        `(function(c){var s=document.createElement('style');` +
        `s.textContent=c;(document.head||document.documentElement)` +
        `.appendChild(s);})(${JSON.stringify(cssText)})`,
      returnByValue: true,
      awaitPromise: false,
    });
  } catch {}
}

function injectStyleSheet(session: SessionHost, url: string, cssText: string): void {
  try {
    session.ksCall("__ks.addStyleSheet", { css: cssText, href: url });
  } catch {
    injectStyleElementFallback(session, cssText);
  }
}

async function applyStylesheetSideEffects(
  session: SessionHost,
  url: string,
  cssText: string,
): Promise<void> {
  if (session.pageLoaded) {
    injectStyleSheet(session, url, cssText);
    session.markPaintDirty();
  }
  const extra = scanCssSubresources(url, cssText);
  if (extra.length > 0) {
    await Promise.all(extra.map((child) => preloadSubresource(session, child)));
  }
}

async function preloadResponseBody(
  session: SessionHost,
  sub: SubresourceSpec,
  response: Response,
  finalUrl: string,
): Promise<boolean> {
  const fallbackType = subresourceFallbackType(sub.kind);
  const contentType = response.headers?.get?.("content-type") || fallbackType;
  const body = await readResponseBytes(session, response);
  if (!body) return false;
  const prepared = await preparePreloadBody(sub, contentType, body);
  if (!prepared) return false;
  let type = prepared.contentType;
  if (sub.kind === "Image") {
    type += imageOriginMarker(session, finalUrl, response, sub.cors || "no-cors");
  }
  session.wasm.preload(sub.url, response.status || 200, type, prepared.body);
  session.preloaded.add(sub.url);
  if (session.pageLoaded && prepared.body.byteLength > 0 && sub.kind !== "Stylesheet") {
    session.markPaintDirty();
  }
  if (sub.kind === "Stylesheet" && prepared.cssText) {
    await applyStylesheetSideEffects(session, sub.url, prepared.cssText);
  }
  return true;
}

async function preloadStylesheetViaGate(
  session: SessionHost,
  sub: SubresourceSpec,
): Promise<boolean> {
  const target = gateUrl(session, sub.url);
  if (!target) return false;
  const request: GateRequest = sub.import
    ? { requestId: nextGateRequestId(session), kind: "style-import", url: target }
    : {
        requestId: nextGateRequestId(session),
        kind: "style-link",
        url: target,
        corsMode: sub.cors === "cors" ? "cors" : "no-cors",
        nonce: sub.nonce ?? null,
        integrity: sub.integrity ?? null,
      };
  const reply = await gateRequest(session, request);
  if (!reply.allowed) return false;
  const bytes = textEncoder.encode(reply.body ?? "");
  const prepared = await preparePreloadBody(sub, "text/css", bytes);
  if (!prepared) return false;
  session.wasm.preload(sub.url, 200, prepared.contentType, prepared.body);
  session.preloaded.add(sub.url);
  if (prepared.cssText) await applyStylesheetSideEffects(session, target, prepared.cssText);
  return true;
}

async function preloadSubresourceInner(
  session: SessionHost,
  sub: SubresourceSpec,
): Promise<boolean> {
  if (sub.kind === "Script") return false;
  if (sub.kind === "Stylesheet") return preloadStylesheetViaGate(session, sub);
  if (/^data:/i.test(sub.url)) return preloadDataSubresource(session, sub);
  try {
    const headers = buildPreloadHeaders(sub);
    const followed = await fetchOutboundResource(session, sub.url, headers, "follow");
    const response = followed?.response;
    if (!response) return false;
    if (response.ok === false) {
      await cancelResponseBody(response);
      return false;
    }
    const engineRef = sub.kind === "Image" ? packEngineImageRef(response.headers) : null;
    if (engineRef) return storeEngineImageRef(session, sub.url, response, engineRef);
    return await preloadResponseBody(session, sub, response, followed.finalUrl || sub.url);
  } catch {
    return false;
  }
}

export async function preloadSubresource(
  session: SessionHost,
  sub: SubresourceSpec,
): Promise<unknown> {
  if (!sub || !sub.url) return false;
  if (session.preloaded.has(sub.url)) return true;
  const existing = session.preloadTasks.get(sub.url);
  if (existing) return existing;
  const task = preloadSubresourceInner(session, sub);
  session.preloadTasks.set(sub.url, task);
  try {
    return await task;
  } finally {
    if (session.preloadTasks.get(sub.url) === task) session.preloadTasks.delete(sub.url);
  }
}

export async function fetchFontBytes(
  session: SessionHost,
  url: string,
): Promise<{ bytes: Uint8Array; contentType: string } | null> {
  try {
    const headers: HeaderPair[] = [
      ["x-kitesurf-resource-type", "Font"],
      ["x-kitesurf-initiator", "parser"],
      ["x-kitesurf-allow-cross-origin", "1"],
    ];
    const followed = await fetchOutboundResource(session, url, headers, "follow");
    const response = followed?.response;
    if (!response || response.ok === false) {
      await cancelResponseBody(response);
      return null;
    }
    const contentType = response.headers?.get?.("content-type") || "font/woff2";
    const bytes = await readResponseBytes(session, response);
    if (!bytes || bytes.byteLength === 0) return null;
    // A font URL can redirect to an image of another site, which a canvas must not read.
    session.wasm.preload(url, response.status || 200, `${contentType}; ks-origin=tainted`, bytes);
    return { bytes, contentType };
  } catch {
    return null;
  }
}

export async function fetchModuleSource(
  session: SessionHost,
  url: string,
  runtimeInserted = false,
): Promise<string | null> {
  const target = gateUrl(session, url);
  if (!target) return null;
  const request: GateRequest = {
    requestId: nextGateRequestId(session),
    kind: "script",
    url: target,
    integrity: null,
    nonce: null,
    body: null,
    module: true,
    corsMode: "cors",
    runtimeInserted,
  };
  const reply = await gateRequest(session, request);
  if (!reply.allowed) return null;
  return reply.body ?? "";
}

function enqueueModuleDependencies(
  specs: ReturnType<typeof moduleSourceSpecs>,
  url: string,
  depth: number,
  state: ModuleDefsState,
): void {
  for (const spec of specs) {
    const dep = resolveModuleSpecifier(spec, url) ?? spec;
    if (state.defs.has(dep) || state.queued.has(dep)) continue;
    state.queued.add(dep);
    state.queue.push({ url: dep, depth: depth + 1 });
  }
}

function addModuleSource(
  state: ModuleDefsState,
  url: string,
  source: string | null,
  depth: number,
): void {
  if (!url || state.defs.has(url)) return;
  if (state.defs.size >= MAX_MODULE_SCRIPTS || depth > MAX_MODULE_DEPTH) return;
  const text = String(source ?? "");
  if (text.length > MAX_MODULE_BYTES || state.bytes + text.length > MAX_MODULE_BYTES) {
    state.defs.set(url, "");
    return;
  }
  state.bytes += text.length;
  state.defs.set(url, text);
  enqueueModuleDependencies(moduleSourceSpecs(text, url), url, depth, state);
}

function applyLoadedModuleSource(
  state: ModuleDefsState,
  url: string,
  depth: number,
  source: string | null,
): void {
  if (state.defs.has(url)) return;
  if (source === null) {
    state.failed.add(url);
    return;
  }
  addModuleSource(state, url, source, depth);
}

function entryReachesFailedModule(state: ModuleDefsState, entry: ModuleEntry): boolean {
  const seen = new Set<string>();
  const stack: Array<{ url: string; source: string }> = [
    { url: entry.url, source: entry.source ?? state.defs.get(entry.url) ?? "" },
  ];
  while (stack.length > 0) {
    const item = stack.pop();
    if (!item || seen.has(item.url)) continue;
    seen.add(item.url);
    for (const spec of moduleSourceSpecs(item.source, item.url)) {
      const dep = resolveModuleSpecifier(spec, item.url) ?? spec;
      if (state.failed.has(dep)) return true;
      const source = state.defs.get(dep);
      if (source !== undefined) stack.push({ url: dep, source });
    }
  }
  return false;
}

async function collectModuleDefs(
  session: SessionHost,
  entries: ModuleEntry[],
  extraRoots: string[],
): Promise<ModuleDefsState> {
  const state: ModuleDefsState = {
    defs: new Map<string, string>(),
    queued: new Set<string>(),
    queue: [],
    bytes: 0,
    failed: new Set<string>(),
  };
  for (const entry of entries) addModuleSource(state, entry.url, entry.source, 0);
  for (const root of extraRoots) {
    if (!root || state.defs.has(root) || state.queued.has(root)) continue;
    state.queued.add(root);
    state.queue.push({ url: root, depth: 0 });
  }
  while (state.queue.length > 0 && state.defs.size < MAX_MODULE_SCRIPTS) {
    const wave = state.queue.splice(0, 16);
    const loaded = await Promise.all(
      wave.map(async (item) => ({
        url: item.url,
        depth: item.depth,
        // Chrome lets a trusted module's static imports inherit strict-dynamic trust.
        source: await fetchModuleSource(session, item.url, true),
      })),
    );
    for (const item of loaded) {
      applyLoadedModuleSource(state, item.url, item.depth, item.source);
    }
  }
  return state;
}

export async function buildModuleBundleForEntry(
  session: SessionHost,
  url: string,
  source: string,
): Promise<string | null> {
  const entry: ModuleEntry = { url, source, isExternal: true };
  const state = await collectModuleDefs(session, [entry], []);
  if (entryReachesFailedModule(state, entry)) return null;
  return buildModuleBundle([entry], state.defs);
}

async function resolveModuleScriptEntry(
  session: SessionHost,
  entry: ModuleEntry,
  index: number,
  docUrl: string,
): Promise<ModuleEntry | null> {
  const src = typeof entry.url === "string" ? entry.url : "";
  if (!src) {
    return {
      url: docUrl.split("#")[0] + "#ks-module-" + index,
      source: entry.source ?? "",
      isExternal: false,
    };
  }
  let url: string;
  try {
    url = new URL(src, docUrl).href;
  } catch {
    return null;
  }
  const source = await fetchModuleSource(session, url);
  if (source === null) return null;
  return { url, source, isExternal: true };
}

export async function prepareModuleScripts(
  session: SessionHost,
  html: string,
  docUrl: string,
): Promise<string> {
  if (!html || !/type\s*=\s*["']?module/i.test(html)) return html;
  const extracted = extractModuleScripts(html);
  if (!extracted || extracted.entries.length === 0) return html;
  const fetched = await Promise.all(
    extracted.entries.map((entry, index) =>
      resolveModuleScriptEntry(session, entry, index, docUrl),
    ),
  );
  const entries = fetched.filter((entry): entry is ModuleEntry => Boolean(entry));
  if (entries.length === 0) return extracted.html;
  const preloadUrls = extractModulePreloads(extracted.html, docUrl);
  const state = await collectModuleDefs(session, entries, preloadUrls);
  const runnable = entries.filter((entry) => !entryReachesFailedModule(state, entry));
  if (runnable.length === 0) return extracted.html;
  const bundle = buildModuleBundle(runnable, state.defs);
  const safe = bundle.replace(/<\/script/gi, "<\\/script");
  return insertScriptBeforeBodyClose(extracted.html, `<script>${safe}</script>`);
}

async function fetchPendingImage(session: SessionHost, url: string): Promise<boolean> {
  try {
    const headers: HeaderPair[] = [
      ["x-kitesurf-resource-type", "Image"],
      ["x-kitesurf-initiator", "parser"],
      ["x-kitesurf-allow-cross-origin", "1"],
      ["x-kitesurf-image-cors", "no-cors"],
    ];
    const followed = await fetchOutboundResource(session, url, headers, "follow");
    const response = followed?.response;
    if (!response) return false;
    if (response.ok === false) {
      await cancelResponseBody(response);
      return false;
    }
    const engineRef = packEngineImageRef(response.headers);
    if (engineRef) {
      await cancelResponseBody(response);
      const type = "application/x-kitesurf-engine-image; ks-origin=tainted";
      session.wasm.preload(url, 200, type, engineRef);
      session.preloaded.add(url);
      return true;
    }
    const rawType = response.headers?.get?.("content-type") || "";
    const bytes = await readResponseBytes(session, response);
    if (!bytes || bytes.byteLength === 0) return false;
    const marker = imageOriginMarker(session, followed.finalUrl || url, response, "no-cors");
    const contentType = normalizeImageContentType(url, rawType, bytes) + marker;
    session.wasm.preload(url, response.status || 200, contentType, bytes);
    session.preloaded.add(url);
    return true;
  } catch {
    return false;
  }
}

export async function loadPendingImageUrl(session: SessionHost, url: string): Promise<boolean> {
  if (session.preloaded.has(url)) return true;
  const existing = session.preloadTasks.get(url);
  if (existing) {
    try {
      if (await existing) return true;
    } catch {}
    if (session.preloaded.has(url)) return true;
  }
  const task = fetchPendingImage(session, url);
  session.preloadTasks.set(url, task);
  try {
    return await task;
  } finally {
    if (session.preloadTasks.get(url) === task) session.preloadTasks.delete(url);
  }
}

function imageStatesMap(session: SessionHost): Map<number, string> {
  return session.imageStates;
}

function imageStateUrl(session: SessionHost, nodeId: number): string | undefined {
  return imageStatesMap(session).get(nodeId);
}

function setImageStateUrl(session: SessionHost, nodeId: number, url: string): void {
  imageStatesMap(session).set(nodeId, url);
}

function nodeAttributes(node: JsonRecord): Map<string, string> {
  const attrs = new Map<string, string>();
  const list = unknownArrayOrEmpty(node.attributes);
  for (let i = 0; i + 1 < list.length; i += 2) {
    attrs.set(String(list[i]).toLowerCase(), decodeHtmlAttr(String(list[i + 1])));
  }
  return attrs;
}

function pickPictureSourceUrl(attrs: Map<string, string>): string {
  const type = (attrs.get("type") || "").trim().toLowerCase();
  const media = (attrs.get("media") || "").trim();
  const typeOk = !type || type.startsWith("image/");
  const mediaOk = !media || media === "all" || media === "screen";
  if (!typeOk || !mediaOk) return "";
  const raw = attrs.get("srcset") || attrs.get("src") || "";
  return firstSrcsetUrl(raw);
}

function collectPictureSourcesFromNode(node: JsonRecord): PictureScanResult {
  let sourceUrl = "";
  const imgIds: number[] = [];
  const walk = (current: unknown): void => {
    if (!current || typeof current !== "object") return;
    const record = current as JsonRecord;
    const local = String(record.localName || "").toLowerCase();
    const attrs = nodeAttributes(record);
    if (local === "source" && !sourceUrl) {
      const picked = pickPictureSourceUrl(attrs);
      if (picked) sourceUrl = picked;
    } else if (local === "img" && typeof record.nodeId === "number") {
      imgIds.push(record.nodeId);
    }
    const children = unknownArrayOrEmpty(record.children);
    for (const child of children) walk(child);
  };
  walk(node);
  return { sourceUrl, imgIds };
}

function describePictureNode(session: SessionHost, pictureId: number): JsonRecord | null {
  try {
    const result = cdpResultField(session, "DOM.describeNode", { nodeId: pictureId, depth: -1 });
    return asRecord(result?.node);
  } catch {
    return null;
  }
}

function collectPictureImageSources(session: SessionHost, rootId: number): Map<number, string> {
  const map = new Map<number, string>();
  let pictureIds: number[] = [];
  try {
    const result = cdpResultField(session, "DOM.querySelectorAll", {
      nodeId: rootId,
      selector: "picture",
    });
    pictureIds = numberArrayOrEmpty(result?.nodeIds);
  } catch {
    return map;
  }
  for (const pictureId of pictureIds) {
    const node = describePictureNode(session, pictureId);
    if (!node) continue;
    const found = collectPictureSourcesFromNode(node);
    if (!found.sourceUrl) continue;
    for (const id of found.imgIds) map.set(id, found.sourceUrl);
  }
  return map;
}

function documentRootId(session: SessionHost): number {
  try {
    const result = cdpResultField(session, "DOM.getDocument", { depth: 0 });
    const root = asRecord(result?.root);
    const nodeId = root?.nodeId;
    return typeof nodeId === "number" ? nodeId : 0;
  } catch {
    return 0;
  }
}

function queryNodeIds(session: SessionHost, rootId: number, selector: string): number[] {
  const result = cdpResultField(session, "DOM.querySelectorAll", { nodeId: rootId, selector });
  return numberArrayOrEmpty(result?.nodeIds);
}

function readImageAttributes(session: SessionHost, nodeId: number): ImageAttributes | null {
  let attrs: unknown[] = [];
  try {
    const result = cdpResultField(session, "DOM.getAttributes", { nodeId });
    attrs = unknownArrayOrEmpty(result?.attributes);
  } catch {
    return null;
  }
  const out: ImageAttributes = { src: "", srcset: "", loading: "" };
  for (let i = 0; i + 1 < attrs.length; i += 2) {
    const name = String(attrs[i]).toLowerCase();
    const value = decodeHtmlAttr(String(attrs[i + 1]));
    if (name === "src") out.src = value;
    else if (name === "srcset") out.srcset = value;
    else if (name === "loading") out.loading = value;
  }
  return out;
}

function chooseImageSource(attrs: ImageAttributes, pictureSrc: string): string {
  let chosen = pictureSrc || attrs.src;
  if (!chosen.trim()) chosen = firstSrcsetUrl(attrs.srcset);
  return chosen;
}

function setNodeSrcAttribute(session: SessionHost, nodeId: number, value: string): void {
  try {
    cdpCall(session, "DOM.setAttributeValue", { nodeId, name: "src", value });
  } catch {}
}

function resolveImageUrl(value: string, baseUrl: string): string | null {
  try {
    return new URL(value, baseUrl).href;
  } catch {
    return null;
  }
}

function imageOriginMarker(
  session: SessionHost,
  finalUrl: string,
  response: Response | null | undefined,
  corsMode: string,
): string {
  const verdict = response?.headers?.get?.("x-kitesurf-cors");
  if (verdict) return verdict === "clean" ? "; ks-origin=clean" : "; ks-origin=tainted";
  try {
    const page = new URL(session.url || "about:blank");
    const final = new URL(finalUrl, page.href);
    const allow = response?.headers?.get?.("access-control-allow-origin") || "";
    const same = ["data:", "blob:"].includes(final.protocol) || final.origin === page.origin;
    if (same || (corsMode === "cors" && (allow === "*" || allow === page.origin)))
      return "; ks-origin=clean";
  } catch {}
  return "; ks-origin=tainted";
}

function addNodeToUrlGroup(groups: Map<string, number[]>, url: string, nodeId: number): void {
  const nodes = groups.get(url);
  if (nodes) nodes.push(nodeId);
  else groups.set(url, [nodeId]);
}

function applyDataImage(session: SessionHost, url: string): void {
  const decoded = decodeDataUrl(url);
  if (decoded) session.wasm.preload(url, 200, decoded.contentType, decoded.bytes);
  session.preloaded.add(url);
}

function applyImageOutcome(
  session: SessionHost,
  url: string,
  ok: boolean,
  nodes: number[],
  loaded: number[],
): void {
  if (ok) {
    for (const nodeId of nodes) {
      setImageStateUrl(session, nodeId, url);
      loaded.push(nodeId);
    }
    return;
  }
  for (const nodeId of nodes) session.dispatchLoadEventForNode(nodeId, "error");
}

async function processImageUrl(
  session: SessionHost,
  url: string,
  nodesByUrl: Map<string, number[]>,
  loaded: number[],
): Promise<void> {
  const ok = await loadPendingImageUrl(session, url);
  const nodes = nodesByUrl.get(url) || [];
  applyImageOutcome(session, url, ok, nodes, loaded);
}

async function processPendingImageBatches(
  session: SessionHost,
  nodesByUrl: Map<string, number[]>,
  loaded: number[],
): Promise<boolean> {
  let changed = false;
  const urls = Array.from(nodesByUrl.keys());
  for (let i = 0; i < urls.length; i += IMAGE_FETCH_CONCURRENCY) {
    const batch = urls.slice(i, i + IMAGE_FETCH_CONCURRENCY);
    await Promise.all(batch.map((url) => processImageUrl(session, url, nodesByUrl, loaded)));
    changed = true;
  }
  return changed;
}

function collectPendingImages(
  session: SessionHost,
  ids: number[],
  pictureSources: Map<number, string>,
  baseUrl: string,
  skipLazy: boolean,
): {
  nodesByUrl: Map<string, number[]>;
  loaded: number[];
  changed: boolean;
} {
  let changed = false;
  const loaded: number[] = [];
  const nodesByUrl = new Map<string, number[]>();
  for (const nodeId of ids) {
    const attrs = readImageAttributes(session, nodeId);
    if (!attrs) continue;
    if (skipLazy && ids.length > 16 && attrs.loading.trim().toLowerCase() === "lazy") continue;
    const chosen = chooseImageSource(attrs, pictureSources.get(nodeId) || "");
    if (!chosen.trim()) continue;
    if (chosen.trim() !== attrs.src.trim()) setNodeSrcAttribute(session, nodeId, chosen.trim());
    const url = resolveImageUrl(chosen.trim(), baseUrl);
    if (!url) continue;
    if (!/^(https?|data):/i.test(url)) continue;
    if (imageStateUrl(session, nodeId) === url) continue;
    if (/^data:/i.test(url)) {
      applyDataImage(session, url);
      setImageStateUrl(session, nodeId, url);
      loaded.push(nodeId);
      changed = true;
      continue;
    }
    addNodeToUrlGroup(nodesByUrl, url, nodeId);
  }
  return { nodesByUrl, loaded, changed };
}

export async function loadPendingImages(
  session: SessionHost,
  opts?: { skipLazy?: boolean },
): Promise<boolean> {
  if (session.closed) return false;
  const rootId = documentRootId(session);
  if (!rootId) return false;
  let ids: number[];
  try {
    ids = queryNodeIds(session, rootId, "img");
  } catch {
    return false;
  }
  const pictureSources = collectPictureImageSources(session, rootId);
  const baseUrl =
    session.url && session.url !== "about:blank"
      ? session.url
      : session.readLocationHref() || session.url;
  const skipLazy = opts?.skipLazy || false;
  const collected = collectPendingImages(session, ids, pictureSources, baseUrl, skipLazy);
  const batchesChanged = await processPendingImageBatches(
    session,
    collected.nodesByUrl,
    collected.loaded,
  );
  const changed = collected.changed || batchesChanged;
  if (session.closed) return changed;
  if (changed) {
    session.markPaintDirty();
    for (const nodeId of collected.loaded) {
      session.dispatchLoadEventForNode(nodeId, "load");
    }
  }
  return changed;
}

async function preloadUaFont(
  session: SessionHost,
  shapingPath: string,
  rasterPath: string,
): Promise<void> {
  try {
    const resp = await fetch(`http://kitesurf-fonts${shapingPath}`);
    if (!resp || resp.ok === false) {
      await cancelResponseBody(resp);
      return;
    }
    const bytes = new Uint8Array(await resp.arrayBuffer());
    if (bytes.byteLength > 0) {
      session.wasm.preload(`https://kitesurf-fonts${rasterPath}`, 200, "font/otf", bytes);
    }
  } catch {}
}

export async function ensureUaFonts(session: SessionHost): Promise<void> {
  if (session.uaFontsLoaded) return;
  session.uaFontsLoaded = true;
  const faces: Array<[string, string]> = [
    ["/fonts/NotoSans.shaping.otf", "/fonts/NotoSans.ttf"],
    ["/fonts/NotoSans-Italic.shaping.otf", "/fonts/NotoSans-Italic.ttf"],
    ["/fonts/NotoSerif.shaping.otf", "/fonts/NotoSerif.ttf"],
    ["/fonts/NotoSansMono.shaping.otf", "/fonts/NotoSansMono.ttf"],
    ["/fonts/NotoSansSymbols.shaping.otf", "/fonts/NotoSansSymbols.ttf"],
    ["/fonts/NotoSansSymbols2.shaping.otf", "/fonts/NotoSansSymbols2.ttf"],
  ];
  await Promise.all(
    faces.map(([shapingPath, rasterPath]) => preloadUaFont(session, shapingPath, rasterPath)),
  );
}

export async function installIframeContent(
  session: SessionHost,
  params: JsonRecord,
): Promise<JsonRecord> {
  const p = params || {};
  const install: JsonRecord =
    typeof p.html === "string" ? { ...p, html: stripXhtmlStyleCdata(p.html) } : p;
  const out = session.ksCall("__ks.installIframeContent", install);
  const didInstall = Boolean(out && out.ok !== false);
  if (out && out.ok !== false) {
    const ownerId = typeof p.ownerBackendNodeId === "number" ? p.ownerBackendNodeId : 0;
    session.dispatchLoadEventForNode(ownerId);
  }
  await session.flushHostEvents({ pumpAsync: false });
  return { ok: didInstall };
}

export async function iframeInstallsSettled(session: SessionHost): Promise<JsonRecord> {
  await releaseDeferredLoadInner(session);
  return { ok: true };
}

export async function releaseDeferredLoadInner(session: SessionHost): Promise<boolean> {
  if (!session.loadGatePending) return false;
  session.loadGatePending = false;
  const expression =
    "(function(){var f=globalThis.__ksDeferredLoadFlush;" +
    "if(typeof f!=='function')return false;" +
    "try{return f()===true;}catch(e){return false;}})()";
  try {
    session.wasm.cdp("Runtime.evaluate", {
      expression,
      returnByValue: true,
      awaitPromise: false,
    });
  } catch {}
  try {
    await session.flushHostEvents({ pumpAsync: false });
  } catch {}
  return true;
}

export async function fetchFrameDocument(
  session: SessionHost,
  url: string,
): Promise<{ html: string; finalUrl: string; status: number } | null> {
  try {
    const headers: HeaderPair[] = [
      ["x-kitesurf-resource-type", "Document"],
      ["x-kitesurf-initiator", "parser"],
      ["x-kitesurf-allow-cross-origin", "1"],
      ["sec-fetch-dest", "iframe"],
      ["sec-fetch-mode", "navigate"],
      ["sec-fetch-site", "same-origin"],
    ];
    const response = session.outbound
      ? await session.outbound({ url, method: "GET", headers, body: null })
      : await fetch(url, { headers });
    if (!response || response.ok === false) {
      await cancelResponseBody(response);
      return null;
    }
    const finalUrl = typeof response.url === "string" && response.url ? response.url : url;
    const contentType = response.headers?.get?.("content-type") || "";
    const bytes = await readResponseBytes(session, response);
    const decoded = bytes ? decodeHtmlResponseBytes(bytes, contentType) : null;
    const html = decoded ? decoded.text : "";
    const status = Number(response.status) || 0;
    return { html: stripXhtmlStyleCdata(html), finalUrl, status };
  } catch {
    return null;
  }
}

async function loadFrameHtml(
  session: SessionHost,
  srcdoc: string | null,
  initialUrl: string,
  documentUrl: string,
): Promise<AttachedFrameDocument> {
  if (srcdoc !== null || initialUrl === "about:srcdoc") {
    return { html: srcdoc ?? "", finalUrl: "about:srcdoc", crossOrigin: false };
  }
  if (!initialUrl || initialUrl === "about:blank") {
    return { html: "", finalUrl: initialUrl, crossOrigin: false };
  }
  const crossOrigin = isCrossOriginUrl(initialUrl, documentUrl);
  if (crossOrigin) return { html: "", finalUrl: initialUrl, crossOrigin: true };
  try {
    const fetched = await fetchFrameDocument(session, initialUrl);
    if (fetched) {
      return { html: fetched.html, finalUrl: fetched.finalUrl, crossOrigin: false };
    }
  } catch {}
  return { html: "", finalUrl: initialUrl, crossOrigin: false };
}

function frameGone(session: SessionHost, frameId: string): boolean {
  return session.closed || session.detachedFrames.has(frameId);
}

export async function installAttachedFrame(session: SessionHost, frame: JsonRecord): Promise<void> {
  const frameId = typeof frame.frameId === "string" ? frame.frameId : "";
  const ownerBackendNodeId =
    typeof frame.ownerBackendNodeId === "number" ? frame.ownerBackendNodeId : -1;
  if (!frameId || ownerBackendNodeId <= 0) return;
  if (frameGone(session, frameId)) return;
  const initialUrl = typeof frame.url === "string" && frame.url ? frame.url : "about:blank";
  const srcdoc = typeof frame.srcdoc === "string" ? frame.srcdoc : null;
  const documentUrl =
    typeof frame.documentUrl === "string" && frame.documentUrl ? frame.documentUrl : session.url;
  const sandbox = typeof frame.sandbox === "string" ? frame.sandbox : null;
  const loaded = await loadFrameHtml(session, srcdoc, initialUrl, documentUrl);
  if (frameGone(session, frameId)) return;
  const baseUrl = loaded.finalUrl === "about:srcdoc" ? documentUrl : loaded.finalUrl;
  const out = session.ksCall("__ks.installIframeContent", {
    frameId,
    ownerBackendNodeId,
    html: stripXhtmlStyleCdata(loaded.html),
    url: loaded.finalUrl,
    baseUrl,
    crossOrigin: loaded.crossOrigin,
    failed: false,
    sandbox,
  });
  if (!out || out.ok === false) return;
  if (frameGone(session, frameId)) return;
  session.emitUpstream("kitesurf.frameNavigated", {
    frameId,
    url: loaded.finalUrl,
    sandbox,
  });
  session.emitUpstream("kitesurf.frameLifecycle", { frameId, name: "DOMContentLoaded" });
  session.emitUpstream("kitesurf.frameLifecycle", { frameId, name: "load" });
  session.emitUpstream("kitesurf.frameStoppedLoading", { frameId });
  await session.sendUpstreamQueue();
  if (frameGone(session, frameId)) return;
  session.dispatchLoadEventForNode(ownerBackendNodeId);
}

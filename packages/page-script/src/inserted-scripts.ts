// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Gates and runs scripts inserted after parsing.
// Every inline insert and external fetch passes the shared script gate before it runs.

import { isJavaScriptMime, scriptSourceDigest, type ModuleType } from "@kitesurf/script-gate";
import type { ModulePreloadPin } from "@kitesurf/jsrpc-types/page-script";
import { ks_eval_page, ks_eval_page_at, ks_import } from "./wasm-glue.js";
import { globalizeForBoa } from "./boa-classic.ts";
import { getInternalState, sendUpstreamEvent } from "./internal-state.js";
import { importModule, startupInsertedBaked } from "./startup-probe.ts";
import { nativeSetTimeout } from "./native-scheduling.ts";
import {
  decodeClassicScriptSource,
  fetchInsertedScript,
  resourceInflight,
} from "./resource-fetch.ts";
import {
  clearEntryModuleGateAttributes,
  dispatchLifecycle,
  entryModuleGateAttributes,
  setEntryModuleGateAttributes,
  takeInlineModuleSource,
} from "./scripts.ts";
import {
  importHitFailedFetch,
  inlineInsertDecisionSync,
  insertedRedirectGate,
  insertedResponseAllowed,
  insertedScriptAllowed,
  markModuleFetchFailed,
  parserRedirectGate,
  parserResponseAllowed,
  parserScriptAllowed,
  reportBlocked,
  reportOnly,
} from "./script-policy.ts";
import { state } from "./state.ts";
import { getActiveImportMapIntegrity, registerRuntimeImportMap } from "./runtime-import-map.ts";

export {
  recordResolvedModuleSpecifier,
  resetRuntimeImportMap,
  resolveActiveRuntimeImportMap,
} from "./runtime-import-map.ts";

// Bound Boa parse input by bytes, and fetches by a count far past any chunk graph (large
// apps insert ~70): the byte budget only applies after a fetch, and every element gets its
// own fetch. One script is capped at 8 MiB; the page's total is higher, so a page with
// several large bundles (an embedded agent plus its chunks) is not cut off partway.
const MAX_INSERTED_SCRIPT_BYTES = 8 * 1024 * 1024;
const MAX_INSERTED_TOTAL_BYTES = 32 * 1024 * 1024;
const MAX_INSERTED_SCRIPTS = 1024;
let insertedBytes = 0;
let insertedCount = 0;
// HTML's "already started" flag belongs to the script element, not its URL: a second
// element for a URL that already ran still fetches and runs, while re-inserting the same
// element does nothing. https://html.spec.whatwg.org/#already-started
const startedScriptIds = new Set<number>();
const bakedByUrl = new Map(startupInsertedBaked.map((e) => [e.url, e]));
export function evalInsertedOnBoa(source: string, url?: string): void {
  if (url) ks_eval_page_at(globalizeForBoa(source), url);
  else ks_eval_page(globalizeForBoa(source));
}

async function runBaked(module: string): Promise<void> {
  const mod = (await importModule("./" + module)) as
    | { default?: { run?: () => unknown }; run?: () => unknown }
    | undefined;
  const run = mod?.default?.run ?? mod?.run;
  if (typeof run !== "function") throw new Error("baked insert has no run()");
  await run.call(globalThis);
}

function resolveUrl(src: string): string | null {
  try {
    return new URL(src, state.documentUrl || state.pageUrl || undefined).toString();
  } catch {
    return null;
  }
}

// HTML §4.12.1.1 step 7: document.currentScript is set unless the script's root at execution time
// is a shadow root. A script removed from a shadow tree before it runs has itself as its root, so
// it is no longer in a shadow tree and does set currentScript.
export function isInShadowTree(nodeId: number): boolean {
  return nodeId >= 0 && (state.dom?.containingShadowRootId(nodeId) ?? -1) >= 0;
}

function fireLifecycle(nodeId: number, success: boolean): void {
  let resolvedNode: unknown = null;
  try {
    resolvedNode = state.resolveNodeId ? state.resolveNodeId(nodeId) : null;
  } catch {
    resolvedNode = null;
  }
  if (!resolvedNode) return;
  dispatchLifecycle(
    resolvedNode as { dispatchEvent?: (event: unknown) => boolean },
    success ? "load" : "error",
    { bubbles: false, cancelable: false },
  );
}

function fireLifecycleLater(nodeId: number, success: boolean): void {
  nativeSetTimeout(() => {
    try {
      fireLifecycle(nodeId, success);
    } catch {}
  }, 0);
}

export interface InsertedScriptInfo {
  id: number;
  src: string;
  type: string;
  integrity?: string;
  nonce?: string;
  crossOrigin?: string | null;
  written?: boolean;
}

export type ScriptKind = "classic" | "module" | "importmap" | "ignore";

// The ASCII whitespace code units only. `String.prototype.trim` also strips \u00A0 and \u3000,
// which HTML does not treat as whitespace here.
const ASCII_WHITESPACE_EDGES = /^[\t\n\f\r ]+|[\t\n\f\r ]+$/g;

export function stripAsciiWhitespace(value: string): string {
  return value.replace(ASCII_WHITESPACE_EDGES, "");
}

// ASCII-only lowercasing: `toLowerCase` folds non-ASCII code points, so "MODULE" and "module"
// must compare while a Turkish dotless i or a Kelvin sign must not.
const ASCII_UPPER = /[A-Z]/g;

function asciiLower(value: string): string {
  return value.replace(ASCII_UPPER, (char) => String.fromCharCode(char.charCodeAt(0) + 0x20));
}

function isJavaScriptType(lower: string): boolean {
  // isJavaScriptMime parses Content-Type syntax; a script type is one bare essence, so header
  // parameters and comma-separated values must not match it.
  return !lower.includes(";") && !lower.includes(",") && isJavaScriptMime(lower);
}

// HTML §4.12.1.1 "prepare the script element", plus the import maps type rules. A `type` with
// surrounding whitespace is stripped and may run; `importmap` is matched before stripping, so
// `type="importmap "` is ignored as an unknown type.
export function classifyScriptElement(attrs: {
  readonly type: string | null | undefined;
}): ScriptKind {
  const type = attrs.type ?? null;
  if (type === "" || type === null) return "classic";
  if (asciiLower(type) === "importmap") return "importmap";
  const lower = asciiLower(stripAsciiWhitespace(type));
  if (lower === "module") return "module";
  return isJavaScriptType(lower) ? "classic" : "ignore";
}

export function resetInsertedScriptTracking(): void {
  startedScriptIds.clear();
  insertedBytes = 0;
  insertedCount = 0;
}

// A document.write'd script is parser-inserted, so it runs in write order,
// not fetch-completion order, and DOMContentLoaded waits for it. Pre-ES6
// loaders such as tdl.js depend on both. Gap: a parser-inserted script after
// the writing one does not wait; only DOMContentLoaded does.
type WrittenTask = () => Promise<void> | undefined;
const writtenQueue: WrittenTask[] = [];
let writtenCurrent = false;
// Set while the current written script's code runs. Its writes go in at
// writtenInsertAt, after what it wrote before and ahead of its later
// siblings, as at the parser insertion point.
let writtenExecuting = 0;
let writtenInsertAt = 0;
let writtenIdleWaiters: Array<() => void> = [];

const pumpWritten = async (): Promise<void> => {
  if (writtenCurrent) return;
  writtenCurrent = true;
  for (let task = writtenQueue.shift(); task; task = writtenQueue.shift()) {
    writtenInsertAt = 0;
    await new Promise<void>((resolve) => {
      nativeSetTimeout(resolve, 0);
    });
    try {
      await task();
    } catch {}
  }
  writtenCurrent = false;
  const waiters = writtenIdleWaiters;
  writtenIdleWaiters = [];
  for (const wake of waiters) wake();
};

// An external script's body counts its own code. An inline task counts here.
const runAsWritten =
  (task: WrittenTask): WrittenTask =>
  () => {
    writtenExecuting++;
    let run: Promise<void> | undefined;
    try {
      run = task();
    } catch (err) {
      writtenExecuting--;
      throw err;
    }
    if (!run) {
      writtenExecuting--;
      return undefined;
    }
    return run.finally(() => {
      writtenExecuting--;
    });
  };

// Queues a written script's task in write order. An inline script with nothing
// waiting ahead of it runs now, inside the document.write that wrote it.
export function queueWrittenScript(task: WrittenTask, inline: boolean): void {
  const inWriter = writtenExecuting > 0;
  const nothingAhead = inWriter
    ? writtenInsertAt === 0
    : writtenQueue.length === 0 && !writtenCurrent;
  let queued: WrittenTask = inline ? runAsWritten(task) : task;
  if (inline && nothingAhead) {
    const run = task();
    if (!run) return;
    // An async gate holds the scripts written after this one until it settles.
    queued = () => run;
  }
  if (inWriter) writtenQueue.splice(writtenInsertAt++, 0, queued);
  else writtenQueue.push(queued);
  void pumpWritten();
}

const writtenIdle = (): Promise<void> =>
  !writtenCurrent && writtenQueue.length === 0
    ? Promise.resolve()
    : new Promise<void>((resolve) => {
        writtenIdleWaiters.push(resolve);
      });

// A written script can write more, so the drain re-checks instead of awaiting
// a snapshot. On timeout DCL goes ahead without the stragglers.
export async function drainWrittenScripts(timeoutMs: number): Promise<boolean> {
  const deadline = Date.now() + (timeoutMs > 0 ? timeoutMs : 0);
  while (writtenCurrent || writtenQueue.length > 0) {
    if (Date.now() > deadline) return false;
    const expired = new Promise<"t">((r) => {
      nativeSetTimeout(() => r("t"), Math.max(1, deadline - Date.now()));
    });
    const idle = writtenIdle().then(() => "d" as const);
    if ((await Promise.race([idle, expired])) === "t") return false;
    // A finished script queues its own writes synchronously, so one turn
    // makes them visible.
    await new Promise<void>((r) => {
      nativeSetTimeout(r, 0);
    });
  }
  return true;
}

// The nonce each module was fetched with. An import inherits its referrer's nonce, as HTML's
// descendant script fetch options do, but not its integrity; a preload can supply its own pin.
const moduleFetchNonces = new Map<string, string | null>();
let modulePreloadIntegrity = new Map<string, string | null>();
export function setModulePreloadPins(pins: readonly ModulePreloadPin[]): void {
  modulePreloadIntegrity = new Map(pins.map(({ url, integrity }) => [url, integrity]));
}

function moduleGateAttributes(
  url: string,
  referrer: string | undefined,
): { nonce: string | null; integrity: string | null; parser: boolean } {
  const entry = entryModuleGateAttributes(url);
  const nonce = entry
    ? entry.nonce
    : referrer === undefined
      ? null
      : (moduleFetchNonces.get(referrer) ?? null);
  return {
    nonce,
    integrity:
      entry?.integrity ||
      modulePreloadIntegrity.get(url) ||
      getActiveImportMapIntegrity(url) ||
      null,
    parser: entry?.parser === true,
  };
}

// A gate-approved module body, and the type the gate selected from its MIME or request.
interface GatedModuleBody {
  source: string;
  moduleType: ModuleType;
}

export function fetchGatedModuleSource(url: string, referrer?: string): Promise<string> {
  return fetchGatedModuleBody(url, referrer, undefined).then(moduleSourceForBoa);
}

// Namespaces the page realm built for a typed module, keyed by type and URL. Boa keys its module
// map the same way; this cache keeps the page-realm object identical across sequential imports
// and skips a refetch when the same typed import arrives again.
const moduleNamespaces = new Map<string, object>();

function moduleNamespaceKey(moduleType: ModuleType, url: string): string {
  return `${moduleType}\0${url}`;
}

// The namespace of the JSON module at `url`, parsed in the page realm. Boa wraps the object as a
// synthetic module, so the data never becomes an object graph in the wasm heap: 5 MB of JSON
// held 29 MB parsed as a module. Boa's module map runs a URL once, as it does for source, so
// every import of `url` shares one namespace.
export function fetchGatedJsonModule(url: string, referrer?: string): Promise<object> {
  const key = moduleNamespaceKey("json", url);
  const cached = moduleNamespaces.get(key);
  if (cached) return Promise.resolve(cached);
  return fetchGatedModuleBody(url, referrer, "json").then(({ source }) => {
    const namespace = { default: JSON.parse(source) };
    moduleNamespaces.set(key, namespace);
    return namespace;
  });
}

// A text module's namespace is its UTF-8 decoded body as the default export. The type ignores
// the response's Content-Type and the URL's extension.
export function fetchGatedTextModule(url: string, referrer?: string): Promise<object> {
  const key = moduleNamespaceKey("text", url);
  const cached = moduleNamespaces.get(key);
  if (cached) return Promise.resolve(cached);
  return fetchGatedModuleBody(url, referrer, "text").then(({ source }) => {
    const namespace = { default: source };
    moduleNamespaces.set(key, namespace);
    return namespace;
  });
}

// An untyped import of a JSON-MIME body still reaches boa as an `export default` literal; a
// `with: { type: "json" }` request takes the namespace path instead.
function moduleSourceForBoa({ source, moduleType }: GatedModuleBody): string {
  if (moduleType !== "json") return source;
  return "export default " + JSON.stringify(JSON.parse(source)) + ";";
}

function moduleGateMeta(
  url: string,
  attributes: { nonce: string | null; integrity: string | null },
  expectedModuleType: ModuleType | undefined,
): {
  url: string;
  module: true;
  nonce: string | null;
  integrity: string | null;
  expectedModuleType?: ModuleType;
} {
  return {
    url,
    module: true,
    nonce: attributes.nonce,
    integrity: attributes.integrity,
    ...(expectedModuleType === undefined ? {} : { expectedModuleType }),
  };
}

function fetchGatedModuleBody(
  url: string,
  referrer: string | undefined,
  expectedModuleType: ModuleType | undefined,
): Promise<GatedModuleBody> {
  if (url.startsWith("blob:")) {
    // A blob: body never reaches the network, but it is still page-authored script: the same
    // CSP gate that admits the module's fetch must admit it before its bytes are read. A parser
    // entry keeps the parser rules, so 'strict-dynamic' cannot admit it through this path.
    const attributes = moduleGateAttributes(url, referrer);
    const meta = moduleGateMeta(url, attributes, expectedModuleType);
    const gate = attributes.parser ? parserScriptAllowed : insertedScriptAllowed;
    return gate(meta)
      .then((pre) => {
        reportOnly(pre);
        if (!pre.allowed) {
          reportBlocked(pre);
          throw new Error(pre.message ?? "module blocked by policy");
        }
        return fetchBlobModuleBody(url, expectedModuleType);
      })
      .catch((err: unknown) => {
        markModuleFetchFailed(url, expectedModuleType ?? "javascript");
        throw err;
      })
      .finally(() => releaseBlobModule(url));
  }
  const attributes = moduleGateAttributes(url, referrer);
  moduleFetchNonces.set(url, attributes.nonce);
  const inline = takeInlineModuleSource(url);
  if (inline !== undefined) return Promise.resolve({ source: inline, moduleType: "javascript" });
  // A parser entry and a runtime insert at one URL are authorized by different rules, so they
  // never share an in-flight fetch: an insert must not lend 'strict-dynamic' to a parser entry.
  // A typed request is a different load too: the gate checks the requested type.
  const key =
    (attributes.parser ? "parser:" : "inserted:") +
    (expectedModuleType === undefined ? "" : `${expectedModuleType}:`) +
    url;
  let pending = moduleBodyInflight.get(key);
  if (!pending) {
    pending = fetchGatedModuleBodyOnce(url, attributes, expectedModuleType)
      .catch((err: unknown) => {
        markModuleFetchFailed(url, expectedModuleType ?? "javascript");
        throw err;
      })
      .finally(() => moduleBodyInflight.delete(key));
    moduleBodyInflight.set(key, pending);
  }
  return pending;
}

// A blob: module URL names a Blob the page created with URL.createObjectURL. It is not fetched:
// its bytes are in the page's blob table. A revoked URL is gone from that table, so the import
// rejects with a TypeError, while a URL already in boa's module map never reaches here again.
const pendingBlobModules = new Map<string, Blob>();

// Capture a blob URL's Blob when the import is called. The page may revoke the URL before the
// loader runs, and a browser's import still resolves the bytes it started with.
export function retainBlobModule(url: string): void {
  const blob = state.blobUrls.get(url);
  if (blob && !pendingBlobModules.has(url)) pendingBlobModules.set(url, blob);
}

// Drop a retained Blob once its import settles. A URL already in boa's module map never reaches
// the loader, and a refused gate never reads the bytes, so the import releases it on settle.
export function releaseBlobModule(url: string): void {
  pendingBlobModules.delete(url);
}

async function fetchBlobModuleBody(
  url: string,
  expectedModuleType: ModuleType | undefined,
): Promise<GatedModuleBody> {
  const blob = pendingBlobModules.get(url) ?? state.blobUrls.get(url);
  pendingBlobModules.delete(url);
  if (!blob) throw new TypeError(`Failed to fetch dynamically imported module: ${url}`);
  return { source: await blob.text(), moduleType: expectedModuleType ?? "javascript" };
}

const moduleBodyInflight = new Map<string, Promise<GatedModuleBody>>();

async function fetchGatedModuleBodyOnce(
  url: string,
  attributes: { nonce: string | null; integrity: string | null; parser: boolean },
  expectedModuleType: ModuleType | undefined,
): Promise<GatedModuleBody> {
  const meta = moduleGateMeta(url, attributes, expectedModuleType);
  const pre = await (attributes.parser ? parserScriptAllowed(meta) : insertedScriptAllowed(meta));
  // A parser entry was already gated by runModulePhase; this fetch repeats the decision so the
  // source cannot slip past the gate, but reporting it again would duplicate the violation.
  if (!attributes.parser) reportOnly(pre);
  if (!pre.allowed) {
    reportBlocked(pre);
    throw new Error(pre.message ?? "module blocked by policy");
  }
  const redirects = attributes.parser ? parserRedirectGate(meta) : insertedRedirectGate(meta);
  const response = await fetchInsertedScript(
    pre.upgradeTo ?? url,
    "",
    redirects.check,
    attributes.parser ? "parser" : "script",
  );
  if (redirects.refusal) {
    reportBlocked(redirects.refusal);
    throw new Error(redirects.refusal.message ?? "module blocked by policy");
  }
  if (response.status === 0) throw new Error(`fetch(${url}) failed`);
  if (response.status >= 400) throw new Error(`fetch(${url}) HTTP ${response.status}`);
  const responseAllowed = attributes.parser ? parserResponseAllowed : insertedResponseAllowed;
  const post = await responseAllowed(
    meta,
    {
      contentType: response.contentType,
      contentTypeOptions: response.nosniff,
      bytes: response.bytes,
      opaque: response.opaque,
      ...(response.finalUrl ? { finalUrl: response.finalUrl } : {}),
    },
    pre.upgradeTo ?? url,
  );
  if (!post.allowed) {
    reportBlocked(post);
    throw new Error(post.message ?? "module blocked by policy");
  }
  // A module body costs the isolate what inserted classic source does, so it shares the budget.
  // A refused fetch fails the graph, so the element gets error.
  if (
    response.bytes.length > MAX_INSERTED_SCRIPT_BYTES ||
    insertedBytes + response.bytes.length > MAX_INSERTED_TOTAL_BYTES
  ) {
    throw new Error(`fetch(${url}) refused: byte budget exceeded (${response.bytes.length} bytes)`);
  }
  insertedBytes += response.bytes.length;
  return { source: response.source, moduleType: post.moduleType ?? "javascript" };
}

// An inserted module runs on boa through the parser modules' loader, which gates every fetch
// in its graph. A failed fetch fires error; a module that throws while evaluating still fires
// load, as in browsers. The module map runs a URL once, but each element gets its event.
function runInsertedModuleScript(info: InsertedScriptInfo): void {
  const url = resolveUrl(info.src);
  if (!url) return;
  if (insertedCount >= MAX_INSERTED_SCRIPTS) {
    console.warn(
      `[ks-inserted-script] budget: skipping ${url} (cap ${MAX_INSERTED_SCRIPTS} per navigate)`,
    );
    return;
  }
  insertedCount++;
  const inflightKey =
    (state.loadEventFired ? "postload-module:" : "inserted-module:") + info.id + ":" + url;
  resourceInflight.add(inflightKey);
  const body = async (): Promise<void> => {
    let ok = false;
    let holdsAttributes = false;
    try {
      // Off the inserting call stack: the insert can come from code running on boa.
      await new Promise<void>((resolve) => {
        nativeSetTimeout(resolve, 0);
      });
      setEntryModuleGateAttributes(url, {
        nonce: info.nonce || null,
        integrity: info.integrity || null,
        parser: false,
      });
      holdsAttributes = true;
      await ks_import(url, state.pageUrl || "about:blank");
      ok = true;
    } catch (err) {
      const reason = err instanceof Error ? err.message : String(err);
      ok = !importHitFailedFetch(reason);
      try {
        console.error(
          "[ks-inserted-script] module " + url + (ok ? " threw: " : " failed: "),
          reason,
        );
      } catch {}
    } finally {
      if (holdsAttributes) clearEntryModuleGateAttributes(url);
      resourceInflight.delete(inflightKey);
      try {
        fireLifecycle(info.id, ok);
      } catch {}
    }
  };
  void body();
}

export function runInsertedExternalScript(info: InsertedScriptInfo): void {
  const rawSrc = info.src;
  const kind = classifyScriptElement({ type: info.type });
  // An unknown type returns before the element is marked: it never runs and never fetches.
  if (kind === "ignore" || (info.id >= 0 && startedScriptIds.has(info.id))) return;
  if (kind === "module") {
    // The flag is set before the import starts, so a re-insert is inert.
    if (info.id >= 0) startedScriptIds.add(info.id);
    runInsertedModuleScript(info);
    return;
  }
  if (kind !== "classic") return;
  const url = resolveUrl(rawSrc);
  if (!url) return;
  if (insertedCount >= MAX_INSERTED_SCRIPTS) {
    console.warn(
      `[ks-inserted-script] budget: skipping ${url} (cap ${MAX_INSERTED_SCRIPTS} per navigate)`,
    );
    return;
  }
  if (info.id >= 0) startedScriptIds.add(info.id);
  insertedCount++;

  const meta = {
    url,
    integrity: info.integrity || null,
    nonce: info.nonce || null,
  };

  const inflightKey =
    (state.loadEventFired ? "postload-script:" : "inserted-script:") + info.id + ":" + url;
  resourceInflight.add(inflightKey);

  const body = async () => {
    let outcome: "load" | "error" | "silent" = "error";
    try {
      const pre = await insertedScriptAllowed(meta);
      reportOnly(pre);
      if (!pre.allowed) {
        reportBlocked(pre);
        throw new Error(pre.reason ?? "blocked by policy");
      }
      const redirects = insertedRedirectGate(meta);
      const response = await fetchInsertedScript(
        pre.upgradeTo ?? url,
        info.crossOrigin ?? null,
        redirects.check,
      );
      if (redirects.refusal) {
        reportBlocked(redirects.refusal);
        throw new Error(redirects.refusal.reason ?? "blocked by policy");
      }
      if (response.status === 0) {
        // Suppress the script error event for no-response fetches: Next's chunk loader
        // can turn it into a fatal ChunkLoadError and discard usable SSR markup.
        // Real HTTP failures still take the normal error-event path.
        outcome = "silent";
        throw new Error("fetch failed (no response)");
      }
      if (response.status >= 400) throw new Error("HTTP " + response.status);
      const post = await insertedResponseAllowed(
        meta,
        {
          contentType: response.contentType,
          contentTypeOptions: response.nosniff,
          bytes: response.bytes,
          opaque: response.opaque,
          ...(response.finalUrl ? { finalUrl: response.finalUrl } : {}),
        },
        pre.upgradeTo ?? url,
      );
      if (!post.allowed) {
        reportBlocked(post);
        throw new Error(post.reason ?? "blocked by policy");
      }
      const source = decodeClassicScriptSource(response.bytes, response.contentType);
      if (
        source.length > MAX_INSERTED_SCRIPT_BYTES ||
        insertedBytes + source.length > MAX_INSERTED_TOTAL_BYTES
      ) {
        outcome = "silent";
        throw new Error("byte budget exceeded (" + source.length + " bytes)");
      }
      insertedBytes += source.length;
      const baked = bakedByUrl.get(url);
      const bakedModule =
        baked && baked.digest === (await scriptSourceDigest(source)) ? baked.module : null;

      // A fresh task prevents fetched code from re-entering frames left by the fetch continuation.
      await new Promise<void>((resolve) => {
        nativeSetTimeout(resolve, 0);
      });

      const cs = getInternalState();
      // HTML §4.12.1.1 step 7: a shadow-tree script leaves currentScript null, and a nested insert
      // restores the enclosing script's frame when it finishes instead of clearing it.
      const prevSrc = cs.currentScriptSrc;
      const prevDomIndex = cs.currentScriptDomIndex;
      const prevBodyKey = cs.currentScriptBodyKey;
      const prevRawSrc = cs.currentScriptRawSrc;
      const prevNodeId = cs.currentScriptNodeId;
      if (info.written) writtenExecuting++;
      try {
        if (isInShadowTree(info.id)) cs.setCurrentScript?.(null);
        else cs.setCurrentScript?.(url, -1, "", rawSrc, info.id);
        if (bakedModule) {
          await runBaked(bakedModule);
          sendUpstreamEvent({
            event: "kitesurf.insertedScriptRan",
            params: { url, bytes: source.length, run: "baked" },
          });
        } else {
          // A redirected script is named by the URL that served it, and its relative imports
          // resolve against that URL, not the one the page asked for.
          evalInsertedOnBoa(source, response.finalUrl ?? pre.upgradeTo ?? url);
          sendUpstreamEvent({
            event: "kitesurf.insertedScriptRan",
            params: { url, bytes: source.length, run: baked ? "stale" : "boa" },
          });
        }
        outcome = "load";
      } finally {
        try {
          if (prevSrc !== undefined) {
            cs.setCurrentScript?.(prevSrc, prevDomIndex, prevBodyKey, prevRawSrc, prevNodeId);
          } else if (cs.endClassicScript) await cs.endClassicScript();
          else cs.setCurrentScript?.(null);
        } catch {}
        if (info.written) writtenExecuting--;
      }
    } catch (err) {
      if (outcome !== "silent") outcome = "error";
      try {
        console.warn(
          "[ks-inserted-script] " +
            url +
            " failed: " +
            (err instanceof Error ? err.message : String(err)) +
            (outcome === "silent" ? " (no event fired)" : ""),
        );
      } catch {}
    } finally {
      resourceInflight.delete(inflightKey);
      if (outcome !== "silent") {
        try {
          fireLifecycle(info.id, outcome === "load");
        } catch {}
      }
    }
  };

  if (info.written) queueWrittenScript(body, false);
  else void body();
}

export interface InsertedImportMapInfo extends InsertedScriptInfo {
  readonly source?: string;
}

// Registers an inline `<script type="importmap">` for the rest of the document, or fires error
// for an external or unparseable one. The element is marked started either way, so changing its
// type later cannot run it as a classic script.
export function processInsertedImportMap(info: InsertedImportMapInfo): void {
  if (classifyScriptElement({ type: info.type }) !== "importmap") return;
  if (info.id >= 0) startedScriptIds.add(info.id);
  const warn = (message: string): void => {
    try {
      console.warn(message);
    } catch {}
  };
  const fail = (reason: string): void => {
    warn("[ks-inserted-script] import map rejected: " + reason);
    fireLifecycleLater(info.id, false);
  };
  if (info.src !== "") {
    fail("an import map cannot have a src attribute");
    return;
  }
  const source = info.source ?? "";
  // An import map is an inline script: the CSP and nonce gate and the inserted-script budget
  // apply to it as they do to any other inline insert.
  const meta = { url: null, nonce: info.nonce ?? null, body: source };
  const register = (): void => {
    const overBytes =
      source.length > MAX_INSERTED_SCRIPT_BYTES ||
      insertedBytes + source.length > MAX_INSERTED_TOTAL_BYTES;
    if (insertedCount >= MAX_INSERTED_SCRIPTS || overBytes) {
      fail(
        overBytes
          ? "byte budget exceeded (" + source.length + " bytes)"
          : "budget exceeded (cap " + MAX_INSERTED_SCRIPTS + " per navigate)",
      );
      return;
    }
    insertedCount++;
    insertedBytes += source.length;
    try {
      const { warnings } = registerRuntimeImportMap(
        source,
        state.documentUrl || state.pageUrl || "about:blank",
      );
      for (const warning of warnings) warn("[ks-inserted-script] import map: " + warning);
    } catch (err) {
      fail(err instanceof Error ? err.message : String(err));
      return;
    }
    fireLifecycleLater(info.id, true);
  };
  const decide = (verdict: Parameters<typeof reportOnly>[0]): void => {
    reportOnly(verdict);
    if (verdict.allowed) {
      register();
      return;
    }
    reportBlocked(verdict);
    fail(verdict.reason ?? "blocked by policy");
  };
  const sync = inlineInsertDecisionSync(meta);
  if (sync) decide(sync);
  else void insertedScriptAllowed(meta).then(decide);
}

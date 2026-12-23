// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Gates and runs scripts inserted after parsing.
// Every inline insert and external fetch passes the shared script gate before it runs.

import { scriptSourceDigest, type ModuleType } from "@kitesurf/script-gate";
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

export interface InsertedScriptInfo {
  id: number;
  src: string;
  type: string;
  // Classification inputs from the element's attributes. `type` alone is not enough: the legacy
  // `language` attribute decides a script with no type, and SVG ignores it entirely.
  language?: string | null;
  noModule?: boolean;
  isSvg?: boolean;
  integrity?: string;
  nonce?: string;
  crossOrigin?: string | null;
  written?: boolean;
}

// The WHATWG JavaScript MIME type table. A `type` matches one of these after ASCII-only
// whitespace stripping; `text/javascript1.6` and every non-ASCII space are not in it.
export const JS_MIME_ESSENCES: ReadonlySet<string> = new Set([
  "application/ecmascript",
  "application/javascript",
  "application/x-ecmascript",
  "application/x-javascript",
  "text/ecmascript",
  "text/javascript",
  "text/javascript1.0",
  "text/javascript1.1",
  "text/javascript1.2",
  "text/javascript1.3",
  "text/javascript1.4",
  "text/javascript1.5",
  "text/jscript",
  "text/livescript",
  "text/x-ecmascript",
  "text/x-javascript",
]);

export type ScriptKind = "classic" | "module" | "importmap" | "ignore";

// HTMLScriptElement.supports() answers only these, case-sensitively and without trimming.
export const SUPPORTED_SCRIPT_TYPES: ReadonlySet<string> = new Set([
  "classic",
  "module",
  "importmap",
]);

// The ASCII whitespace code units only. `String.prototype.trim` also strips \u00A0 and \u3000,
// which HTML does not treat as whitespace here.
const ASCII_WHITESPACE = new Set([0x09, 0x0a, 0x0c, 0x0d, 0x20]);

export function stripAsciiWhitespace(value: string): string {
  let start = 0;
  let end = value.length;
  while (start < end && ASCII_WHITESPACE.has(value.charCodeAt(start))) start++;
  while (end > start && ASCII_WHITESPACE.has(value.charCodeAt(end - 1))) end--;
  if (start === 0 && end === value.length) return value;
  return value.slice(start, end);
}

// ASCII-only lowercasing: `toLowerCase` folds non-ASCII code points, so "MODULE" and "module"
// must compare while a Turkish dotless i or a Kelvin sign must not.
function asciiLower(value: string): string {
  let hasUpper = false;
  for (let i = 0; i < value.length; i++) {
    const code = value.charCodeAt(i);
    if (code >= 0x41 && code <= 0x5a) {
      hasUpper = true;
      break;
    }
  }
  if (!hasUpper) return value;
  let out = "";
  for (let i = 0; i < value.length; i++) {
    const code = value.charCodeAt(i);
    out += code >= 0x41 && code <= 0x5a ? String.fromCharCode(code + 0x20) : value[i];
  }
  return out;
}

export function isJavaScriptMimeEssence(value: string): boolean {
  return JS_MIME_ESSENCES.has(asciiLower(stripAsciiWhitespace(value)));
}

export function scriptSupportsType(type: unknown): boolean {
  if (typeof type === "symbol") throw new TypeError("Cannot convert a Symbol value to a string");
  return SUPPORTED_SCRIPT_TYPES.has(String(type));
}

// HTML §4.12.1.1 "prepare the script element", plus the import maps type rules. A `type` with
// surrounding whitespace is stripped and may run; `importmap` is matched before stripping, so
// `type="importmap "` is ignored as an unknown type.
export function classifyScriptElement(attrs: {
  readonly type: string | null | undefined;
  readonly language?: string | null;
  readonly isSvg?: boolean;
}): ScriptKind {
  const rawType = attrs.type ?? null;
  const rawLanguage = attrs.language ?? null;
  if (rawType === "") return "classic";
  if (rawType === null) {
    if (attrs.isSvg === true || rawLanguage === null || rawLanguage === "") return "classic";
    // The legacy language attribute is not trimmed: " javascript" is an unknown type.
    return JS_MIME_ESSENCES.has("text/" + asciiLower(rawLanguage)) ? "classic" : "ignore";
  }
  if (asciiLower(rawType) === "importmap") return "importmap";
  const stripped = stripAsciiWhitespace(rawType);
  if (stripped === "") return "ignore";
  const lower = asciiLower(stripped);
  if (lower === "module") return "module";
  if (JS_MIME_ESSENCES.has(lower)) return "classic";
  return "ignore";
}

// HTML's "already started" flag lives on the element, so a re-insert is inert while a second
// element for the same URL still runs. A clone copies the flag from its source element.
export function isScriptAlreadyStarted(nodeId: number): boolean {
  return nodeId >= 0 && startedScriptIds.has(nodeId);
}

export function markScriptAlreadyStarted(nodeId: number): void {
  if (nodeId >= 0) startedScriptIds.add(nodeId);
}

export function copyScriptAlreadyStarted(sourceId: number, cloneId: number): void {
  if (sourceId >= 0 && cloneId >= 0 && startedScriptIds.has(sourceId)) {
    startedScriptIds.add(cloneId);
  }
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
// The document's runtime import maps, merged in registration order. moduleGateAttributes reads
// its integrity table, so a `<script type="importmap">` hash applies to every module fetch.
let activeImportMap: RuntimeImportMap = createEmptyImportMap();
let activeImportMapCount = 0;
// HTML §8.1.6.5: resolved (referrer, normalizedSpecifier) pairs stay immutable across later maps.
const resolvedImportRecords: Array<{ readonly referrer: string; readonly specifier: string }> = [];
const resolvedImportKeys = new Set<string>();
const resolvedImportSpecifiers = new Set<string>();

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
      activeImportMap.integrity.get(url) ||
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
  const kind = classifyScriptElement({
    type: info.type,
    language: info.language ?? null,
    isSvg: info.isSvg,
  });
  // An unknown type returns before the element is marked: it never runs and never fetches.
  if (kind === "ignore") return;
  if (isScriptAlreadyStarted(info.id)) return;
  if (kind === "importmap") {
    markScriptAlreadyStarted(info.id);
    if (rawSrc !== "") {
      // HTML §4.12.1.1: an external import map is not allowed. The element fires error and its
      // body is never run as a classic script.
      nativeSetTimeout(() => {
        try {
          fireLifecycle(info.id, false);
        } catch {}
      }, 0);
    }
    return;
  }
  if (kind === "module") {
    // A module script ignores nomodule, and the element's flag is set before the import starts.
    markScriptAlreadyStarted(info.id);
    runInsertedModuleScript(info);
    return;
  }
  if (info.noModule === true) {
    // A classic script with nomodule never runs: no fetch, no load or error event.
    markScriptAlreadyStarted(info.id);
    return;
  }
  const url = resolveUrl(rawSrc);
  if (!url) return;
  if (insertedCount >= MAX_INSERTED_SCRIPTS) {
    console.warn(
      `[ks-inserted-script] budget: skipping ${url} (cap ${MAX_INSERTED_SCRIPTS} per navigate)`,
    );
    return;
  }
  markScriptAlreadyStarted(info.id);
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

// Runtime import maps. HTML §8.1.6.5: a `<script type="importmap">` registered after parsing
// merges with the maps the bake already resolved. The first rule for a key persists, and a rule
// that would cover a module already resolved is dropped.
export interface RuntimeImportMap {
  readonly imports: Map<string, string | null>;
  readonly scopes: Map<string, Map<string, string | null>>;
  readonly integrity: Map<string, string>;
}

export interface ImportMapParseResult {
  readonly map: RuntimeImportMap;
  readonly warnings: string[];
}

// One document's runtime import maps share this budget: pathological JSON cannot make resolution
// super-linear in the document's lifetime.
const MAX_IMPORT_MAP_ENTRIES = 10_000;
// A prefix rule only applies to a bare specifier or one of these schemes, as in the bake's
// resolver.
const SPECIAL_SCHEMES = new Set(["ftp:", "file:", "http:", "https:", "ws:", "wss:"]);

export function createEmptyImportMap(): RuntimeImportMap {
  return { imports: new Map(), scopes: new Map(), integrity: new Map() };
}

interface ImportMapBudget {
  entries: number;
}

function isPlainObject(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function tryParseUrl(value: string, baseUrl?: string): URL | null {
  try {
    return baseUrl === undefined ? new URL(value) : new URL(value, baseUrl);
  } catch {
    return null;
  }
}

function isUrlLike(value: string): boolean {
  return value.startsWith("/") || value.startsWith("./") || value.startsWith("../");
}

// A URL-like value parses against the document base; anything else must parse as an absolute
// URL. A bare specifier does not parse, so it stays verbatim and is never percent-normalized.
function parseUrlLike(value: string, baseUrl: string): URL | null {
  return isUrlLike(value) ? tryParseUrl(value, baseUrl) : tryParseUrl(value);
}

function normalizeUrlLike(value: string, baseUrl: string): string | null {
  return parseUrlLike(value, baseUrl)?.href ?? null;
}

function byDescendingCodeUnits(a: string, b: string): number {
  if (a === b) return 0;
  return a < b ? 1 : -1;
}

// Most-specific prefix first, so the first matching key is the longest one.
function sortKeysDescending<V>(map: Map<string, V>): Map<string, V> {
  if (map.size < 2) return map;
  const sorted = [...map.entries()].sort((a, b) => byDescendingCodeUnits(a[0], b[0]));
  map.clear();
  for (const [key, value] of sorted) map.set(key, value);
  return map;
}

function parseSpecifierMap(
  raw: unknown,
  baseUrl: string,
  budget: ImportMapBudget,
  warnings: string[],
): Map<string, string | null> {
  const out = new Map<string, string | null>();
  if (raw === undefined) return out;
  if (!isPlainObject(raw)) throw new TypeError("Import map specifier map must be an object.");
  const entries: Array<[string, string | null]> = [];
  for (const [rawKey, rawValue] of Object.entries(raw)) {
    if (rawKey === "") {
      warnings.push("An import map specifier key must not be empty.");
      continue;
    }
    if (budget.entries >= MAX_IMPORT_MAP_ENTRIES) {
      warnings.push("Import map entry limit reached; the remaining entries are ignored.");
      break;
    }
    budget.entries++;
    const key = normalizeUrlLike(rawKey, baseUrl) ?? rawKey;
    let address: string | null = null;
    if (typeof rawValue !== "string") {
      warnings.push(`The import map value for "${rawKey}" is not a string.`);
    } else {
      address = normalizeUrlLike(rawValue, baseUrl);
      if (address === null) warnings.push(`The import map address for "${rawKey}" is not a URL.`);
    }
    if (address !== null && key.endsWith("/") && !address.endsWith("/")) {
      warnings.push(`The import map prefix "${rawKey}" must map to a URL ending in "/".`);
      address = null;
    }
    entries.push([key, address]);
  }
  entries.sort((a, b) => byDescendingCodeUnits(a[0], b[0]));
  for (const [key, address] of entries) {
    // Two raw keys can normalize to one key; the first wins, as in HTML's normalize step.
    if (!out.has(key)) out.set(key, address);
  }
  return out;
}

function parseScopes(
  raw: unknown,
  baseUrl: string,
  budget: ImportMapBudget,
  warnings: string[],
): Map<string, Map<string, string | null>> {
  const out = new Map<string, Map<string, string | null>>();
  if (raw === undefined) return out;
  if (!isPlainObject(raw)) throw new TypeError("Import map scopes must be an object.");
  for (const [rawScope, rawMappings] of Object.entries(raw)) {
    if (!isPlainObject(rawMappings)) {
      throw new TypeError(`The import map scope "${rawScope}" must be an object.`);
    }
    const scope = tryParseUrl(rawScope, baseUrl)?.href ?? null;
    if (scope === null) {
      warnings.push(`The import map scope "${rawScope}" is not a URL.`);
      continue;
    }
    out.set(scope, parseSpecifierMap(rawMappings, baseUrl, budget, warnings));
  }
  return sortKeysDescending(out);
}

function parseIntegrityMap(raw: unknown, baseUrl: string, warnings: string[]): Map<string, string> {
  const out = new Map<string, string>();
  if (raw === undefined) return out;
  if (!isPlainObject(raw)) throw new TypeError("Import map integrity must be an object.");
  for (const [rawUrl, rawIntegrity] of Object.entries(raw)) {
    const url = normalizeUrlLike(rawUrl, baseUrl);
    if (url === null) {
      warnings.push(`The import map integrity key "${rawUrl}" is not a URL.`);
      continue;
    }
    if (typeof rawIntegrity !== "string") {
      warnings.push(`The import map integrity value for "${rawUrl}" is not a string.`);
      continue;
    }
    out.set(url, rawIntegrity);
  }
  return out;
}

export function parseImportMapJson(source: string, baseUrl: string): ImportMapParseResult {
  let parsed: unknown;
  try {
    parsed = JSON.parse(source);
  } catch {
    throw new TypeError("Import map JSON must be a JSON object.");
  }
  if (!isPlainObject(parsed)) throw new TypeError("Import map JSON must be a JSON object.");
  const warnings: string[] = [];
  for (const key of Object.keys(parsed)) {
    if (key !== "imports" && key !== "scopes" && key !== "integrity") {
      warnings.push(`The import map key "${key}" is not recognized.`);
    }
  }
  const budget: ImportMapBudget = { entries: 0 };
  const map: RuntimeImportMap = {
    imports: parseSpecifierMap(parsed.imports, baseUrl, budget, warnings),
    scopes: parseScopes(parsed.scopes, baseUrl, budget, warnings),
    integrity: parseIntegrityMap(parsed.integrity, baseUrl, warnings),
  };
  return { map, warnings };
}

// A rule covers a specifier when it matches exactly or as a trailing-slash prefix.
function claimedByResolvedRule(key: string, resolved: ReadonlySet<string> | undefined): boolean {
  if (!resolved || resolved.size === 0) return false;
  if (resolved.has(key)) return true;
  if (!key.endsWith("/")) return false;
  for (const specifier of resolved) {
    if (specifier.startsWith(key)) return true;
  }
  return false;
}

function scopeMatchesReferrer(scope: string, referrer: string): boolean {
  return scope === referrer || (scope.endsWith("/") && referrer.startsWith(scope));
}

function keyMatchesSpecifier(key: string, specifier: string): boolean {
  return key === specifier || (key.endsWith("/") && specifier.startsWith(key));
}

function claimedByResolvedScopeRecord(
  scope: string,
  key: string,
  records: readonly { readonly referrer: string; readonly specifier: string }[] | undefined,
): boolean {
  if (!records || records.length === 0) return false;
  for (const record of records) {
    if (
      scopeMatchesReferrer(scope, record.referrer) &&
      keyMatchesSpecifier(key, record.specifier)
    ) {
      return true;
    }
  }
  return false;
}

export function recordResolvedModuleSpecifier(specifier: string, referrerUrl: string): void {
  const asUrl = parseUrlLike(specifier, referrerUrl);
  const normalized = asUrl ? asUrl.href : specifier;
  resolvedImportSpecifiers.add(normalized);
  const pairKey = `${referrerUrl}\0${normalized}`;
  if (resolvedImportKeys.has(pairKey) || resolvedImportRecords.length >= MAX_IMPORT_MAP_ENTRIES) {
    return;
  }
  resolvedImportKeys.add(pairKey);
  resolvedImportRecords.push({ referrer: referrerUrl, specifier: normalized });
}

export function mergeRuntimeImportMaps(
  target: RuntimeImportMap,
  incoming: RuntimeImportMap,
  resolvedModuleSet?: ReadonlySet<string>,
  resolvedRecords?: readonly { readonly referrer: string; readonly specifier: string }[],
): void {
  for (const [key, address] of incoming.imports) {
    if (target.imports.has(key)) continue;
    if (claimedByResolvedRule(key, resolvedModuleSet)) continue;
    target.imports.set(key, address);
  }
  sortKeysDescending(target.imports);
  for (const [scope, mappings] of incoming.scopes) {
    let existing = target.scopes.get(scope);
    if (!existing) {
      existing = new Map();
      target.scopes.set(scope, existing);
    }
    for (const [key, address] of mappings) {
      if (existing.has(key)) continue;
      if (claimedByResolvedRule(key, resolvedModuleSet)) continue;
      if (claimedByResolvedScopeRecord(scope, key, resolvedRecords)) continue;
      existing.set(key, address);
    }
    sortKeysDescending(existing);
  }
  sortKeysDescending(target.scopes);
  for (const [url, integrity] of incoming.integrity) {
    if (!target.integrity.has(url)) target.integrity.set(url, integrity);
  }
}

function resolveInSpecifierMap(
  normalized: string,
  asUrl: URL | null,
  mappings: ReadonlyMap<string, string | null>,
): string | null | undefined {
  // A key present with a null address blocks the specifier.
  if (mappings.has(normalized)) return mappings.get(normalized) ?? null;
  if (asUrl !== null && !SPECIAL_SCHEMES.has(asUrl.protocol)) return undefined;
  for (const [key, address] of mappings) {
    if (!key.endsWith("/") || !normalized.startsWith(key)) continue;
    if (address === null) return null;
    try {
      const resolved = new URL(normalized.slice(key.length), address).href;
      // A relative address must not backtrack past its mapped prefix: "safe/../secret.js" is
      // blocked rather than resolved outside the prefix.
      return resolved.startsWith(address) ? resolved : null;
    } catch {
      return null;
    }
  }
  return undefined;
}

export function resolveRuntimeImportMapSpecifier(
  specifier: string,
  referrerUrl: string,
  map: RuntimeImportMap,
): string {
  const asUrl = parseUrlLike(specifier, referrerUrl);
  const normalized = asUrl ? asUrl.href : specifier;
  for (const [scope, mappings] of map.scopes) {
    if (scope !== referrerUrl && !(scope.endsWith("/") && referrerUrl.startsWith(scope))) continue;
    const resolved = resolveInSpecifierMap(normalized, asUrl, mappings);
    if (resolved === undefined) continue;
    if (resolved === null) throw new TypeError("Import map blocked module specifier: " + specifier);
    return resolved;
  }
  const mapped = resolveInSpecifierMap(normalized, asUrl, map.imports);
  if (mapped !== undefined) {
    if (mapped === null) throw new TypeError("Import map blocked module specifier: " + specifier);
    return mapped;
  }
  if (asUrl !== null) return asUrl.href;
  throw new TypeError("Bare module specifier requires an import map: " + specifier);
}

export function lookupImportMapIntegrity(url: string, map: RuntimeImportMap): string | null {
  return map.integrity.get(url) ?? null;
}

function documentBaseUrl(): string {
  return state.documentUrl || state.pageUrl || "about:blank";
}

export function registerRuntimeImportMap(source: string, baseUrl: string): ImportMapParseResult {
  const result = parseImportMapJson(source, baseUrl);
  mergeRuntimeImportMaps(
    activeImportMap,
    result.map,
    resolvedImportSpecifiers,
    resolvedImportRecords,
  );
  activeImportMapCount++;
  return result;
}

// null means no runtime import map was registered, so the caller falls back to the bake-time map.
export function resolveActiveRuntimeImportMap(
  specifier: string,
  referrerUrl: string,
): string | null {
  if (activeImportMapCount === 0) return null;
  const asUrl = parseUrlLike(specifier, referrerUrl);
  const normalized = asUrl ? asUrl.href : specifier;
  for (const [scope, mappings] of activeImportMap.scopes) {
    if (!scopeMatchesReferrer(scope, referrerUrl)) continue;
    const resolved = resolveInSpecifierMap(normalized, asUrl, mappings);
    if (resolved === undefined) continue;
    if (resolved === null) throw new TypeError("Import map blocked module specifier: " + specifier);
    return resolved;
  }
  const mapped = resolveInSpecifierMap(normalized, asUrl, activeImportMap.imports);
  if (mapped !== undefined) {
    if (mapped === null) throw new TypeError("Import map blocked module specifier: " + specifier);
    return mapped;
  }
  return null;
}

export function getActiveImportMapIntegrity(url: string): string | null {
  return lookupImportMapIntegrity(url, activeImportMap);
}

export function resetRuntimeImportMap(): void {
  activeImportMap = createEmptyImportMap();
  activeImportMapCount = 0;
  resolvedImportRecords.length = 0;
  resolvedImportKeys.clear();
  resolvedImportSpecifiers.clear();
}

export interface InsertedImportMapInfo extends InsertedScriptInfo {
  readonly source?: string;
}

// Registers an inline `<script type="importmap">` for the rest of the document, or fires error
// for an external or unparseable one. The element is marked started either way, so changing its
// type later cannot run it as a classic script.
export function processInsertedImportMap(info: InsertedImportMapInfo): void {
  const kind = classifyScriptElement({
    type: info.type,
    language: info.language ?? null,
    isSvg: info.isSvg,
  });
  if (kind !== "importmap") return;
  markScriptAlreadyStarted(info.id);
  const fail = (reason: string): void => {
    try {
      console.warn("[ks-inserted-script] import map rejected: " + reason);
    } catch {}
    nativeSetTimeout(() => {
      try {
        fireLifecycle(info.id, false);
      } catch {}
    }, 0);
  };
  if (info.src !== "") {
    fail("an import map cannot have a src attribute");
    return;
  }
  let result: ImportMapParseResult;
  try {
    result = registerRuntimeImportMap(info.source ?? "", documentBaseUrl());
  } catch (err) {
    fail(err instanceof Error ? err.message : String(err));
    return;
  }
  for (const warning of result.warnings) {
    try {
      console.warn("[ks-inserted-script] import map: " + warning);
    } catch {}
  }
  nativeSetTimeout(() => {
    try {
      fireLifecycle(info.id, true);
    } catch {}
  }, 0);
}

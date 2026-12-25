// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { existsSync, mkdirSync, readFileSync, readdirSync, statSync, writeFileSync } from "node:fs";
import { dirname, extname, isAbsolute, join, relative, resolve, sep } from "node:path";
import { createContext, runInContext } from "node:vm";

const KIND_BY_NAME = new Map([
  ["test_computed_value", "computed"],
  ["test_valid_value", "valid"],
  ["test_invalid_value", "invalid"],
  ["test_valid_selector", "valid-selector"],
  ["test_invalid_selector", "invalid-selector"],
]);
const KINDS = [...KIND_BY_NAME.values()];
const CALL_RE = new RegExp(`\\b(?:${[...KIND_BY_NAME.keys()].join("|")})\\s*\\(`);
const TIMEOUT_MS = 1000;
const JS_TYPES = new Set(["", "text/javascript", "application/javascript"]);

function collectHtmlFiles(dir) {
  const files = [];
  const walk = (current) => {
    const entries = readdirSync(current, { withFileTypes: true }).sort((a, b) =>
      a.name.localeCompare(b.name),
    );
    for (const entry of entries) {
      const full = join(current, entry.name);
      if (entry.isDirectory()) walk(full);
      else if (entry.isFile() && entry.name.endsWith(".html")) files.push(full);
    }
  };
  walk(dir);
  return files;
}

function extractCss(html) {
  const parts = [...html.matchAll(/<style\b[^>]*>([\s\S]*?)<\/style\s*>/gi)];
  return parts.map((match) => match[1]).join("\n");
}

function extractBody(html) {
  const match = /<body\b[^>]*>([\s\S]*?)<\/body\s*>/i.exec(html);
  if (!match) return "";
  return match[1].replace(/<script\b[^>]*>[\s\S]*?<\/script\s*>/gi, "").trim();
}

function attrValue(attrs, pattern) {
  const match = pattern.exec(attrs);
  if (!match) return undefined;
  return match[1] ?? match[2] ?? match[3];
}

function resolveLocalScript(cssDir, htmlFile, src) {
  const clean = src.split(/[?#]/)[0];
  let target;
  if (clean.startsWith("/css/")) target = resolve(cssDir, clean.slice("/css/".length));
  else if (clean.startsWith("/")) return null;
  else target = resolve(dirname(htmlFile), clean);
  const rel = relative(cssDir, target);
  if (isAbsolute(rel) || rel === ".." || rel.startsWith(".." + sep)) return null;
  if (extname(target).toLowerCase() !== ".js") return null;
  if (!existsSync(target) || !statSync(target).isFile()) return null;
  return target;
}

function makeStub() {
  const target = function stub() {};
  const stub = new Proxy(target, {
    get(_target, prop) {
      if (prop === Symbol.toPrimitive) return (hint) => (hint === "string" ? "" : Number.NaN);
      if (prop === "then") {
        return (onFulfilled) => {
          if (typeof onFulfilled === "function") onFulfilled(undefined);
          return stub;
        };
      }
      return stub;
    },
    set: () => true,
    has: () => true,
    deleteProperty: () => true,
    apply: () => stub,
    construct: () => stub,
    ownKeys: () => [],
    getOwnPropertyDescriptor: () => ({ configurable: true, enumerable: true, value: stub }),
  });
  return stub;
}

function wrapCallable(target, stub, onCall) {
  return new Proxy(target, {
    get(object, prop) {
      if (prop === "prototype" || prop === "name" || prop === "length") {
        return Reflect.get(object, prop);
      }
      return stub;
    },
    set: () => true,
    apply(_target, _thisArg, args) {
      return onCall(args);
    },
    construct: () => stub,
  });
}

function makeRunner(stub, pending) {
  const target = function runner() {};
  return wrapCallable(target, stub, (args) => {
    const fn = args.find((arg) => typeof arg === "function");
    if (!fn) return stub;
    const result = fn(stub);
    if (result && result !== stub && typeof result.then === "function") {
      pending.push(Promise.resolve(result).catch(() => {}));
    }
    return result;
  });
}

function makeContext(name, record, pending) {
  const stub = makeStub();
  const stubs = new Map();
  const sandbox = {
    console: stub,
    document: stub,
    CSS: stub,
    getComputedStyle: stub,
    test: makeRunner(stub, pending),
    promise_test: makeRunner(stub, pending),
    async_test: makeRunner(stub, pending),
    setup: makeRunner(stub, pending),
    promise_setup: makeRunner(stub, pending),
  };
  for (const [fnName, kind] of KIND_BY_NAME) {
    const target = (...args) => record(kind, args);
    const recorder = wrapCallable(target, stub, (args) => target(...args));
    stubs.set(fnName, recorder);
    sandbox[fnName] = recorder;
  }
  const context = createContext(sandbox, { name });
  const global = runInContext("globalThis", context);
  Object.setPrototypeOf(global, makeFallbackProxy(Object.prototype, stub, false));
  const windowProxy = makeFallbackProxy(global, stub, true);
  sandbox.window = windowProxy;
  sandbox.self = windowProxy;
  return { context, global, stubs };
}

function makeFallbackProxy(target, stub, forwardSet) {
  return new Proxy(target, {
    get(object, prop, receiver) {
      if (Reflect.has(object, prop)) return Reflect.get(object, prop, receiver);
      return stub;
    },
    set(object, prop, value) {
      return forwardSet ? Reflect.set(object, prop, value) : true;
    },
    has: () => true,
    apply: () => stub,
    construct: () => stub,
  });
}

function restoreStubs(global, stubs) {
  for (const [name, recorder] of stubs) global[name] = recorder;
}

function buildCase(file, kind, args, css, body) {
  const caseObj = { file, kind };
  let value;
  let expected;
  if (kind === "computed") {
    caseObj.property = args[0];
    value = args[1];
    expected = args[2] || value;
  } else if (kind === "valid") {
    caseObj.property = args[0];
    value = args[1];
    expected = args.length < 3 ? value : args[2];
    if (expected === undefined) expected = value;
  } else if (kind === "invalid") {
    caseObj.property = args[0];
    value = args[1];
    expected = "";
  } else if (kind === "valid-selector") {
    value = args[0];
    expected = args.length < 2 ? value : args[1];
    if (expected === undefined) expected = value;
  } else {
    value = args[0];
    expected = [];
  }
  caseObj.value = value;
  caseObj.expected = Array.isArray(expected) ? expected : [expected];
  caseObj.css = css;
  caseObj.body = body;
  return caseObj;
}

async function settlePending(pending, deadline) {
  while (pending.length > 0) {
    const remaining = deadline - Date.now();
    if (remaining <= 0) return;
    const batch = pending.splice(0);
    let timer;
    try {
      await Promise.race([
        Promise.allSettled(batch),
        new Promise((resolve) => {
          timer = setTimeout(resolve, remaining);
        }),
      ]);
    } finally {
      clearTimeout(timer);
    }
  }
}

async function processHtml(cssDir, htmlFile, html, addCase, onError) {
  const file = relative(cssDir, htmlFile).split(sep).join("/");
  const css = extractCss(html);
  const body = extractBody(html);
  const record = (kind, args) => addCase(buildCase(file, kind, args, css, body));
  const pending = [];
  const { context, global, stubs } = makeContext(htmlFile, record, pending);
  const started = Date.now();
  const deadline = started + TIMEOUT_MS;
  let threw = false;
  for (const match of html.matchAll(/<script\b([^>]*)>([\s\S]*?)<\/script\s*>/gi)) {
    const attrs = match[1];
    const src = attrValue(attrs, /\bsrc\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+))/i);
    let source;
    if (src !== undefined) {
      const target = resolveLocalScript(cssDir, htmlFile, src);
      if (!target) continue;
      source = readFileSync(target, "utf8");
    } else {
      const type = attrValue(attrs, /\btype\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+))/i);
      if (type !== undefined && !JS_TYPES.has(type.trim().toLowerCase())) continue;
      source = match[2];
    }
    const remaining = deadline - Date.now();
    if (remaining <= 0) {
      threw = true;
      onError(`${file}: script timeout after ${TIMEOUT_MS} ms`);
      break;
    }
    try {
      runInContext(source, context, { timeout: remaining, filename: file });
    } catch (error) {
      threw = true;
      onError(`${file}: ${error && error.message ? error.message : error}`);
      break;
    }
    restoreStubs(global, stubs);
    await settlePending(pending, deadline);
  }
  return threw;
}

async function main() {
  const [cssDirArg, outArg] = process.argv.slice(2);
  if (!cssDirArg || !outArg) {
    console.error("usage: node extract-cases.mjs <wpt css dir> <out.jsonl>");
    process.exit(2);
  }
  const cssDir = resolve(cssDirArg);
  const outPath = resolve(outArg);
  const seen = new Set();
  const lines = [];
  const counts = Object.fromEntries(KINDS.map((kind) => [kind, 0]));
  const properties = new Set();
  let files = 0;
  let threwCount = 0;
  const addCase = (caseObj) => {
    const line = JSON.stringify(caseObj);
    if (seen.has(line)) return;
    seen.add(line);
    lines.push(line);
    counts[caseObj.kind] += 1;
    if (caseObj.property !== undefined) properties.add(caseObj.property);
  };
  const logError = (message) => console.error(message);
  for (const htmlFile of collectHtmlFiles(cssDir)) {
    const html = readFileSync(htmlFile, "utf8");
    if (!CALL_RE.test(html)) continue;
    files += 1;
    if (await processHtml(cssDir, htmlFile, html, addCase, logError)) threwCount += 1;
  }
  mkdirSync(dirname(outPath), { recursive: true });
  writeFileSync(outPath, lines.length ? lines.join("\n") + "\n" : "");
  console.log(`files: ${files}`);
  console.log(`files that threw: ${threwCount}`);
  for (const kind of KINDS) console.log(`${kind}: ${counts[kind]}`);
  console.log(`distinct properties: ${properties.size}`);
}

await main();

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Parses CSP policies and evaluates the directives that govern script execution.

import {
  arrayIncludes,
  arrayJoin,
  arrayMap,
  arrayPush,
  arraySome,
  arrayTail,
  mapGet,
  mapHas,
  mapSet,
  mapSize,
  NativeMap,
  NativeSet,
  NativeURL,
  nativeDecodeURIComponent,
  regExpExec,
  setAdd,
  setToArray,
  stringCharAt,
  stringEndsWith,
  stringIndexOf,
  stringLastIndexOf,
  stringSlice,
  stringSplit,
  stringStartsWith,
  stringToLowerCase,
  stringTrim,
  urlHostname,
  urlPathname,
  urlPort,
  urlProtocol,
} from "./intrinsics.ts";
import type { SriAlgorithm } from "./sri.ts";

const SCHEME_SOURCE_RE = /^[a-z][a-z0-9+.-]*:$/i;
const WHITESPACE_CHAR = /\s/;

function isWhitespaceAt(value: string, index: number): boolean {
  return regExpExec(WHITESPACE_CHAR, stringCharAt(value, index)) !== null;
}

// Splits on runs of whitespace like `split(/\s+/).filter(Boolean)` without the replaceable
// RegExp and Array hooks that call reaches.
function splitWhitespace(value: string): string[] {
  const tokens: string[] = [];
  let index = 0;
  while (index < value.length) {
    while (index < value.length && isWhitespaceAt(value, index)) index += 1;
    const start = index;
    while (index < value.length && !isWhitespaceAt(value, index)) index += 1;
    if (index > start) arrayPush(tokens, stringSlice(value, start, index));
  }
  return tokens;
}

export interface CspPolicy {
  directives: Map<string, string[]>;
  text: string;
}

export function parseCspPolicies(
  values: readonly (string | null | undefined)[],
  splitOnComma = true,
): CspPolicy[] {
  const policies: CspPolicy[] = [];
  for (let valueIndex = 0; valueIndex < values.length; valueIndex++) {
    const value = values[valueIndex];
    if (!value) continue;
    const parts = splitOnComma ? stringSplit(value, ",") : [value];
    for (let partIndex = 0; partIndex < parts.length; partIndex++) {
      const text = stringTrim(parts[partIndex]!);
      if (!text) continue;
      const directives = new NativeMap<string, string[]>();
      const chunks = stringSplit(text, ";");
      for (let chunkIndex = 0; chunkIndex < chunks.length; chunkIndex++) {
        const tokens = splitWhitespace(stringTrim(chunks[chunkIndex]!));
        const first = tokens[0];
        if (first === undefined) continue;
        const name = stringToLowerCase(first);
        if (mapHas(directives, name)) continue;
        mapSet(directives, name, arrayTail(tokens));
      }
      if (mapSize(directives) > 0) arrayPush(policies, { directives, text });
    }
  }
  return policies;
}

export function scriptSourceList(policy: CspPolicy): string[] | null {
  return (
    mapGet(policy.directives, "script-src-elem") ??
    mapGet(policy.directives, "script-src") ??
    mapGet(policy.directives, "default-src") ??
    null
  );
}

function effectiveDirectiveName(policy: CspPolicy): string {
  if (mapHas(policy.directives, "script-src-elem")) return "script-src-elem";
  if (mapHas(policy.directives, "script-src")) return "script-src";
  return "default-src";
}
function directiveOf(policy: CspPolicy, names: readonly string[]): { name: string; list: string[] } | null {
  for (let index = 0; index < names.length; index++) {
    const name = names[index]!; const list = mapGet(policy.directives, name);
    if (list) return { name, list };
  }
  return null;
}
const STYLE_SOURCES = ["style-src-elem", "style-src", "default-src"] as const;
const STYLE_ATTRIBUTE_SOURCES = ["style-src-attr", "style-src", "default-src"] as const;
export function styleSourceList(policy: CspPolicy): string[] | null {
  return directiveOf(policy, STYLE_SOURCES)?.list ?? null;
}
function effectiveStyleDirectiveName(policy: CspPolicy): string {
  return directiveOf(policy, STYLE_SOURCES)?.name ?? "default-src";
}
export function defaultPortForScheme(scheme: string): string {
  switch (scheme) {
    case "http:":
      return "80";
    case "https:":
      return "443";
    case "ws:":
      return "80";
    case "wss:":
      return "443";
    case "ftp:":
      return "21";
    default:
      return "";
  }
}

function portOf(url: URL): string {
  return urlPort(url) || defaultPortForScheme(urlProtocol(url));
}

export function schemeMatches(sourceScheme: string, urlScheme: string): boolean {
  if (sourceScheme === urlScheme) return true;
  if (sourceScheme === "http:" && urlScheme === "https:") return true;
  if (sourceScheme === "ws:" && urlScheme === "wss:") return true;
  if (sourceScheme === "ws:" && urlScheme === "http:") return true;
  if (sourceScheme === "ws:" && urlScheme === "https:") return true;
  if (sourceScheme === "wss:" && urlScheme === "https:") return true;
  return false;
}

function hostMatches(sourceHost: string, urlHost: string): boolean {
  const normalizedSourceHost = stringToLowerCase(sourceHost);
  const normalizedUrlHost = stringToLowerCase(urlHost);
  if (normalizedSourceHost === "*") return true;
  if (stringStartsWith(normalizedSourceHost, "*.")) {
    const suffix = stringSlice(normalizedSourceHost, 1);
    return stringEndsWith(normalizedUrlHost, suffix) && normalizedUrlHost.length > suffix.length;
  }
  return normalizedSourceHost === normalizedUrlHost;
}

function pathMatches(sourcePath: string, urlPath: string): boolean {
  if (sourcePath === "" || sourcePath === "/") return true;
  const decodedSource = safeDecode(sourcePath);
  const decodedUrl = safeDecode(urlPath);
  if (stringEndsWith(decodedSource, "/")) return stringStartsWith(decodedUrl, decodedSource);
  return decodedUrl === decodedSource;
}

function safeDecode(value: string): string {
  try {
    return nativeDecodeURIComponent(value);
  } catch {
    return value;
  }
}

// After a redirect the path part of a source is not matched (CSP3 §6.7.2.5), so a
// policy does not reveal where a cross-origin redirect led.
function sourceExpressionMatches(source: string, url: URL, redirected = false): boolean {
  if (regExpExec(SCHEME_SOURCE_RE, source) !== null) {
    return schemeMatches(stringToLowerCase(source), urlProtocol(url));
  }
  const protocol = urlProtocol(url);
  if (source === "*") {
    return (
      protocol === "http:" ||
      protocol === "https:" ||
      protocol === "ws:" ||
      protocol === "wss:" ||
      protocol === "ftp:"
    );
  }

  let remainingSource = source;
  let sourceScheme = "";
  const schemeSeparator = stringIndexOf(remainingSource, "://");
  if (schemeSeparator >= 0) {
    sourceScheme = stringToLowerCase(stringSlice(remainingSource, 0, schemeSeparator + 1));
    remainingSource = stringSlice(remainingSource, schemeSeparator + 3);
  }
  let path = "";
  const pathStart = stringIndexOf(remainingSource, "/");
  if (pathStart >= 0) {
    path = stringSlice(remainingSource, pathStart);
    remainingSource = stringSlice(remainingSource, 0, pathStart);
  }
  if (stringStartsWith(remainingSource, "[")) return false;
  let sourcePort = "";
  const portSeparator = stringLastIndexOf(remainingSource, ":");
  if (portSeparator >= 0) {
    sourcePort = stringSlice(remainingSource, portSeparator + 1);
    remainingSource = stringSlice(remainingSource, 0, portSeparator);
  }
  const sourceHost = remainingSource;
  if (!sourceHost) return false;

  if (sourceScheme) {
    if (!schemeMatches(sourceScheme, protocol)) return false;
  } else if (protocol !== "http:" && protocol !== "https:") {
    return false;
  }
  if (!hostMatches(sourceHost, urlHostname(url))) return false;
  if (sourcePort === "*") return redirected || pathMatches(path, urlPathname(url));
  if (sourcePort) {
    if (sourcePort !== portOf(url)) return false;
  } else if (!sourceScheme) {
    if (portOf(url) !== defaultPortForScheme(protocol)) return false;
  } else if (portOf(url) !== defaultPortForScheme(sourceScheme)) {
    if (!(sourceScheme === "http:" && protocol === "https:" && portOf(url) === "443")) {
      return false;
    }
  }
  return redirected || pathMatches(path, urlPathname(url));
}

export interface CspScriptRequest {
  url: string | null;
  documentUrl: string;
  nonce?: string | null;
  /** The element is not there to show its nonce yet: a policy that names one is taken as met. */
  nonceAssumed?: boolean;
  runtimeInserted?: boolean;
  /** A javascript: URL: no nonce applies and a hash needs 'unsafe-hashes'. */
  inlineKind?: "javascript-url";
  /** The URL is a redirect target, so source paths are not matched. */
  redirected?: boolean;
}

export interface CspVerdict {
  allowed: boolean;
  policyText?: string;
  directive?: string;
}

const NONCE_PREFIX = "'nonce-";
const HASH_RE = /^'(sha256|sha384|sha512)-([A-Za-z0-9+/\-_=]+)'$/;

type SourceKind = "script" | "style" | "worker";

function sourceListAllows(
  sourceList: readonly string[],
  request: CspScriptRequest,
  inlineHashes: readonly string[],
  kind: SourceKind = "script",
): boolean {
  const lowercaseSources = arrayMap(sourceList, (source) => stringToLowerCase(source));
  if (lowercaseSources.length === 1 && lowercaseSources[0] === "'none'") return false;

  const nonces: string[] = [];
  const hashes: string[] = [];
  for (let sourceIndex = 0; sourceIndex < sourceList.length; sourceIndex++) {
    const source = sourceList[sourceIndex]!;
    const lowercaseSource = stringToLowerCase(source);
    if (stringStartsWith(lowercaseSource, NONCE_PREFIX) && stringEndsWith(source, "'")) {
      arrayPush(nonces, stringSlice(source, NONCE_PREFIX.length, -1));
    } else if (regExpExec(HASH_RE, source) !== null) {
      arrayPush(hashes, stringSlice(source, 1, -1));
    }
  }

  const nonce = request.nonce ?? "";
  if (kind !== "worker" && request.inlineKind !== "javascript-url" && nonce && arrayIncludes(nonces, nonce))
    return true;
  if (kind !== "worker" && request.nonceAssumed === true && request.url !== null && nonces.length > 0)
    return true;

  if (request.url === null) {
    // A nonce, a hash or 'strict-dynamic' turns 'unsafe-inline' off:
    // https://w3c.github.io/webappsec-csp/#allow-all-inline
    if (nonces.length === 0 && hashes.length === 0) {
      if (kind === "script" && arrayIncludes(lowercaseSources, "'strict-dynamic'")) return false;
      return arrayIncludes(lowercaseSources, "'unsafe-inline'");
    }
    const hashAllowed =
      request.inlineKind !== "javascript-url" || arrayIncludes(lowercaseSources, "'unsafe-hashes'");
    if (hashAllowed) {
      for (let hashIndex = 0; hashIndex < inlineHashes.length; hashIndex++) {
        if (arrayIncludes(hashes, inlineHashes[hashIndex]!)) return true;
      }
    }
    return false;
  }

  if (kind === "script" && arrayIncludes(lowercaseSources, "'strict-dynamic'")) {
    return request.runtimeInserted === true;
  }

  let url: URL;
  try {
    url = new NativeURL(request.url);
  } catch {
    return false;
  }
  for (let sourceIndex = 0; sourceIndex < sourceList.length; sourceIndex++) {
    const source = sourceList[sourceIndex]!;
    const lowercaseSource = stringToLowerCase(source);
    if (lowercaseSource === "'self'") {
      let documentUrl: URL;
      try {
        documentUrl = new NativeURL(request.documentUrl);
      } catch {
        continue;
      }
      if (
        stringToLowerCase(urlHostname(url)) === stringToLowerCase(urlHostname(documentUrl)) &&
        portOf(url) === portOf(documentUrl) &&
        schemeMatches(urlProtocol(documentUrl), urlProtocol(url))
      ) {
        return true;
      }
      continue;
    }
    if (stringStartsWith(lowercaseSource, "'")) continue;
    if (sourceExpressionMatches(source, url, request.redirected === true)) return true;
  }
  return false;
}

function verdictForList(
  policies: readonly CspPolicy[], sourceListOf: (policy: CspPolicy) => string[] | null,
  directiveNameOf: (policy: CspPolicy) => string, request: CspScriptRequest,
  inlineHashes: readonly string[], kind: SourceKind,
): CspVerdict {
  for (let i = 0; i < policies.length; i++) {
    const policy = policies[i]!;
    const sourceList = sourceListOf(policy);
    if (sourceList === null) continue;
    if (!sourceListAllows(sourceList, request, inlineHashes, kind)) {
      return { allowed: false, policyText: policy.text,
        directive: stringTrim(`${directiveNameOf(policy)} ${arrayJoin(sourceList, " ")}`) };
    }
  }
  return { allowed: true };
}
export function cspAllowsScript(
  policies: readonly CspPolicy[], request: CspScriptRequest, inlineHashes: readonly string[] = [],
): CspVerdict {
  return verdictForList(policies, scriptSourceList, effectiveDirectiveName, request, inlineHashes, "script");
}
export function cspAllowsStyleElement(
  policies: readonly CspPolicy[], request: CspScriptRequest, inlineHashes: readonly string[] = [],
): CspVerdict {
  return verdictForList(policies, styleSourceList, effectiveStyleDirectiveName, request, inlineHashes, "style");
}
export const cspAllowsStyleUrl = cspAllowsStyleElement;
export function cspAllowsStyleAttribute(
  policies: readonly CspPolicy[], inlineHashes: readonly string[] = [],
): CspVerdict {
  for (let policyIndex = 0; policyIndex < policies.length; policyIndex++) {
    const policy = policies[policyIndex]!;
    const found = directiveOf(policy, STYLE_ATTRIBUTE_SOURCES);
    if (found === null) continue;
    const lower = arrayMap(found.list, (source) => stringToLowerCase(source));
    let nonceCount = 0; const hashes: string[] = [];
    for (let i = 0; i < found.list.length; i++) {
      const source = found.list[i]!;
      if (stringStartsWith(stringToLowerCase(source), NONCE_PREFIX) && stringEndsWith(source, "'")) nonceCount += 1;
      else if (regExpExec(HASH_RE, source) !== null) arrayPush(hashes, stringSlice(source, 1, -1));
    }
    const inline = arrayIncludes(lower, "'unsafe-inline'") && nonceCount === 0 && hashes.length === 0;
    const hashed = arrayIncludes(lower, "'unsafe-hashes'") &&
      arraySome(inlineHashes, (hash) => arrayIncludes(hashes, hash));
    if (!inline && !hashed) {
      return { allowed: false, policyText: policy.text,
        directive: stringTrim(`${found.name} ${arrayJoin(found.list, " ")}`) };
    }
  }
  return { allowed: true };
}
export function cspAllowsEval(policies: readonly CspPolicy[]): CspVerdict {
  for (let policyIndex = 0; policyIndex < policies.length; policyIndex++) {
    const policy = policies[policyIndex]!;
    const found = directiveOf(policy, ["script-src", "default-src"]);
    if (found === null) continue;
    const lower = arrayMap(found.list, (source) => stringToLowerCase(source));
    if (!arrayIncludes(lower, "'unsafe-eval'")) {
      return { allowed: false, policyText: policy.text,
        directive: stringTrim(`${found.name} ${arrayJoin(found.list, " ")}`) };
    }
  }
  return { allowed: true };
}
export function cspAllowsWorker(policies: readonly CspPolicy[], request: CspScriptRequest): CspVerdict {
  const names = ["worker-src", "child-src", "script-src", "default-src"];
  return verdictForList(policies, (p) => directiveOf(p, names)?.list ?? null,
    (p) => directiveOf(p, names)?.name ?? "default-src", request, [], "worker");
}

function handlerSourceList(policy: CspPolicy): { name: string; list: string[] } | null {
  const names = ["script-src-attr", "script-src", "default-src"];
  for (let index = 0; index < names.length; index++) {
    const name = names[index]!;
    const list = mapGet(policy.directives, name);
    if (list) return { name, list };
  }
  return null;
}

/** CSP3 inline check for an event handler attribute: a nonce never admits one. A hash needs
 *  'unsafe-hashes' and the handler's digest in `inlineHashes`.
 *  A nonce, a hash or 'strict-dynamic' turns 'unsafe-inline' off for the "script attribute"
 *  type: https://w3c.github.io/webappsec-csp/#allow-all-inline */
export function cspAllowsInlineHandler(
  policies: readonly CspPolicy[],
  inlineHashes: readonly string[] = [],
): CspVerdict {
  for (let policyIndex = 0; policyIndex < policies.length; policyIndex++) {
    const policy = policies[policyIndex]!;
    const found = handlerSourceList(policy);
    if (found === null) continue;
    const sources = arrayMap(found.list, (source) => stringToLowerCase(source));
    const disablesUnsafeInline = arraySome(
      sources,
      (source) =>
        (stringStartsWith(source, NONCE_PREFIX) && stringEndsWith(source, "'")) ||
        regExpExec(HASH_RE, source) !== null ||
        source === "'strict-dynamic'",
    );
    const inlineAllowed = arrayIncludes(sources, "'unsafe-inline'") && !disablesUnsafeInline;
    let hashed = false;
    if (arrayIncludes(sources, "'unsafe-hashes'")) {
      for (let index = 0; index < found.list.length; index++) {
        const source = found.list[index]!;
        if (regExpExec(HASH_RE, source) !== null &&
          arrayIncludes(inlineHashes, stringSlice(source, 1, -1))) hashed = true;
      }
    }
    if (!inlineAllowed && !hashed) {
      return {
        allowed: false,
        policyText: policy.text,
        directive: stringTrim(`${found.name} ${arrayJoin(found.list, " ")}`),
      };
    }
  }
  return { allowed: true };
}

export function inlineHashAlgorithms(
  policies: readonly CspPolicy[],
  directive: "script" | "style" | "style-attribute" | "handler" = "script",
): SriAlgorithm[] {
  const algorithms = new NativeSet<SriAlgorithm>();
  for (let policyIndex = 0; policyIndex < policies.length; policyIndex++) {
    const policy = policies[policyIndex]!;
    const sourceList =
      directive === "script"
        ? scriptSourceList(policy)
        : directive === "style"
          ? styleSourceList(policy)
          : directive === "handler"
            ? handlerSourceList(policy)?.list ?? null
            : directiveOf(policy, STYLE_ATTRIBUTE_SOURCES)?.list ?? null;
    if (!sourceList) continue;
    for (let sourceIndex = 0; sourceIndex < sourceList.length; sourceIndex++) {
      const hashMatch = regExpExec(HASH_RE, sourceList[sourceIndex]!);
      if (hashMatch) setAdd(algorithms, hashMatch[1] as SriAlgorithm);
    }
  }
  return setToArray(algorithms);
}

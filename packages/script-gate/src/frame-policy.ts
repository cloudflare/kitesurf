// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Evaluates the response policies that decide whether a frame may be embedded: CSP
// `frame-ancestors` and `X-Frame-Options`. The engine and the page-script isolate share this
// module, so both commit paths apply one grammar to one trusted ancestor chain.

import type { CommittedOrigin } from "@kitesurf/jsrpc-types/frame-origin";
import { defaultPortForScheme, parseCspPolicies, schemeMatches, type CspPolicy } from "./csp.ts";
import {
  arrayEvery,
  arrayJoin,
  arrayPop,
  arraySome,
  mapGet,
  NativeNumber,
  NativeSet,
  NativeURL,
  nativeDecodeURIComponent,
  regExpExec,
  setAdd,
  setHas,
  setSize,
  setToArray,
  stringEndsWith,
  stringIndexOf,
  stringLastIndexOf,
  stringSlice,
  stringSplit,
  stringStartsWith,
  stringToLowerCase,
  stringTrim,
  urlHostname,
  urlOrigin,
  urlPathname,
  urlPort,
  urlProtocol,
} from "./intrinsics.ts";

const SCHEME_PART_RE = /^[a-z][a-z0-9+.-]*$/i;
const SCHEME_SOURCE_RE = /^[a-z][a-z0-9+.-]*:$/i;
const DIGITS_RE = /^\d+$/;
const HOST_LABEL_RE = /^[a-z0-9-]+$/i;

export interface EmbeddingPolicyInput {
  /** Enforced CSP header values; report-only and meta policies are excluded. */
  cspHeaders: readonly (string | null | undefined)[];
  /** `X-Frame-Options` header values, one per header line. */
  xFrameOptions?: readonly (string | null | undefined)[];
  /** The terminal response URL origin used by CSP `'self'` and XFO `SAMEORIGIN`. */
  destinationOrigin: CommittedOrigin;
  /** The document's ancestor committed origins, nearest first. */
  ancestorOrigins: readonly CommittedOrigin[];
}

export type EmbeddingPolicyVerdict =
  | { allowed: true }
  | {
      allowed: false;
      reason: "frame-ancestors" | "x-frame-options";
      policyText?: string;
      directive?: string;
    };

/** The committed origin of a URL. A URL that serializes an opaque origin keeps a distinct id. */
export function committedOriginOfUrl(url: string, opaqueId: string): CommittedOrigin {
  try {
    const parsed = new NativeURL(url);
    const origin = urlOrigin(parsed);
    if (origin === "null") return { kind: "opaque", id: opaqueId };
    return { kind: "tuple", origin };
  } catch {
    return { kind: "opaque", id: opaqueId };
  }
}

export function sameCommittedOrigin(a: CommittedOrigin, b: CommittedOrigin): boolean {
  if (a.kind === "opaque" || b.kind === "opaque") {
    return a.kind === "opaque" && b.kind === "opaque" && a.id === b.id;
  }
  return a.origin === b.origin;
}

function tupleUrl(origin: CommittedOrigin): URL | null {
  if (origin.kind !== "tuple") return null;
  try {
    return new NativeURL(origin.origin);
  } catch {
    return null;
  }
}

function schemeOf(origin: CommittedOrigin): string | null {
  const url = tupleUrl(origin);
  return url ? stringSlice(urlProtocol(url), 0, -1) : null;
}

function numericDefaultPort(scheme: string): number | null {
  const port = defaultPortForScheme(`${scheme}:`);
  return port === "" ? null : NativeNumber(port);
}

function portNumber(url: URL): number | null {
  const port = urlPort(url);
  return port === "" ? null : NativeNumber(port);
}

// CSP3 §6.7.2.9, expressed without the trailing colon.
function schemePartMatches(sourceScheme: string, urlScheme: string): boolean {
  return schemeMatches(
    `${stringToLowerCase(sourceScheme)}:`,
    `${stringToLowerCase(urlScheme)}:`,
  );
}

// CSP3 §6.7.2.11. Chrome also treats a host-part "*" as matching every host, including an IP
// address; the literal CSP3 text refuses non-domain hosts before that check. Verified against
// Chrome for http://*:port on IPv4 and IPv6 origins.
function portPartMatches(sourcePort: string | undefined, url: URL): boolean {
  if (sourcePort === "*") return true;
  const port = portNumber(url);
  const defaultPort = numericDefaultPort(stringSlice(urlProtocol(url), 0, -1));
  if (sourcePort === undefined) return port === null || port === defaultPort;
  return port === null
    ? NativeNumber(sourcePort) === defaultPort
    : NativeNumber(sourcePort) === port;
}

function hostPartMatches(pattern: string, url: URL): boolean {
  const hostname = stringToLowerCase(urlHostname(url));
  const host = stringEndsWith(hostname, ".") ? stringSlice(hostname, 0, -1) : hostname;
  if (!host) return false;
  if (pattern === "*") return true;
  const normalized = stringToLowerCase(pattern);
  if (stringStartsWith(normalized, "*.")) {
    const suffix = stringSlice(normalized, 1);
    return stringEndsWith(host, suffix) && host.length > suffix.length;
  }
  return normalized === host;
}

function decodePathPiece(piece: string): string {
  try {
    return nativeDecodeURIComponent(piece);
  } catch {
    return piece;
  }
}

// CSP3 §6.7.2.12.
function pathPartMatches(sourcePath: string, urlPath: string): boolean {
  if (sourcePath === "") return true;
  if (sourcePath === "/" && urlPath === "") return true;
  const exact = !stringEndsWith(sourcePath, "/");
  const sourcePieces = stringSplit(sourcePath, "/");
  const urlPieces = stringSplit(urlPath, "/");
  if (sourcePieces.length > urlPieces.length) return false;
  if (exact && sourcePieces.length !== urlPieces.length) return false;
  if (!exact) arrayPop(sourcePieces);
  for (let index = 0; index < sourcePieces.length; index++) {
    if (decodePathPiece(sourcePieces[index]!) !== decodePathPiece(urlPieces[index]!)) return false;
  }
  return true;
}

interface HostSource {
  scheme: string | null;
  host: string;
  port: string | undefined;
  path: string | undefined;
}

function hostSourceOf(expression: string): HostSource | null {
  let rest = expression;
  let scheme: string | null = null;
  const schemeSeparator = stringIndexOf(rest, "://");
  if (schemeSeparator >= 0) {
    const candidate = stringSlice(rest, 0, schemeSeparator);
    if (regExpExec(SCHEME_PART_RE, candidate) === null) return null;
    scheme = stringToLowerCase(candidate);
    rest = stringSlice(rest, schemeSeparator + 3);
  }
  let path: string | undefined;
  const pathStart = stringIndexOf(rest, "/");
  if (pathStart >= 0) {
    path = stringSlice(rest, pathStart);
    rest = stringSlice(rest, 0, pathStart);
  }
  // host-char excludes ":" and "[", so an IPv6 literal is not a valid host-source and matches
  // nothing. A host with a port is split on its final colon.
  let port: string | undefined;
  const portSeparator = stringLastIndexOf(rest, ":");
  if (portSeparator >= 0) {
    port = stringSlice(rest, portSeparator + 1);
    rest = stringSlice(rest, 0, portSeparator);
    if (port !== "*" && regExpExec(DIGITS_RE, port) === null) return null;
  }
  if (rest === "") return null;
  const host = rest;
  if (host !== "*") {
    const body = stringStartsWith(host, "*.") ? stringSlice(host, 2) : host;
    const labels = stringSplit(body, ".");
    if (body === "" || !arrayEvery(labels, (label) => regExpExec(HOST_LABEL_RE, label) !== null)) {
      return null;
    }
  }
  return { scheme, host, port, path };
}

function selfMatches(ancestor: URL, destination: CommittedOrigin): boolean {
  const ancestorProtocol = urlProtocol(ancestor);
  if (ancestorProtocol === "blob:") return false;
  if (destination.kind !== "tuple") return false;
  const self = tupleUrl(destination);
  if (!self) return false;
  if (urlOrigin(self) === urlOrigin(ancestor)) return true;
  const selfScheme = stringSlice(urlProtocol(self), 0, -1);
  const ancestorScheme = stringSlice(ancestorProtocol, 0, -1);
  const selfPort = portNumber(self) ?? numericDefaultPort(selfScheme);
  const ancestorPort = portNumber(ancestor) ?? numericDefaultPort(ancestorScheme);
  const portsCompatible =
    selfPort === ancestorPort ||
    (selfPort === numericDefaultPort(selfScheme) &&
      ancestorPort === numericDefaultPort(ancestorScheme));
  if (urlHostname(self) !== urlHostname(ancestor) || !portsCompatible) return false;
  if (ancestorProtocol === "https:" || ancestorProtocol === "wss:") return true;
  if (
    urlProtocol(self) === "http:" &&
    (ancestorProtocol === "http:" || ancestorProtocol === "ws:")
  ) {
    return true;
  }
  return false;
}

function sourceExpressionMatches(
  expression: string,
  ancestor: URL,
  destination: CommittedOrigin,
): boolean {
  const lowercase = stringToLowerCase(expression);
  const ancestorProtocol = urlProtocol(ancestor);
  if (lowercase === "*") {
    if (ancestorProtocol === "http:" || ancestorProtocol === "https:") return true;
    const destinationScheme = schemeOf(destination);
    return destinationScheme !== null && destinationScheme === stringSlice(ancestorProtocol, 0, -1);
  }
  if (lowercase === "'self'") return selfMatches(ancestor, destination);
  if (stringStartsWith(lowercase, "'")) return false;
  const ancestorScheme = stringSlice(ancestorProtocol, 0, -1);
  if (regExpExec(SCHEME_SOURCE_RE, expression) !== null) {
    return schemePartMatches(stringSlice(expression, 0, -1), ancestorScheme);
  }
  const source = hostSourceOf(expression);
  if (!source) return false;
  if (source.scheme !== null) {
    if (!schemePartMatches(source.scheme, ancestorScheme)) return false;
  } else {
    const destinationScheme = schemeOf(destination);
    if (destinationScheme === null || !schemePartMatches(destinationScheme, ancestorScheme)) {
      return false;
    }
  }
  if (!hostPartMatches(source.host, ancestor)) return false;
  if (!portPartMatches(source.port, ancestor)) return false;
  if (source.path !== undefined && !pathPartMatches(source.path, urlPathname(ancestor))) {
    return false;
  }
  return true;
}

function sourceListAllowsAncestor(
  sourceList: readonly string[],
  ancestor: CommittedOrigin,
  destination: CommittedOrigin,
): boolean {
  const url = tupleUrl(ancestor);
  // An opaque ancestor has no URL to match; no source expression, including "*", admits it.
  if (!url) return false;
  return arraySome(sourceList, (expression) =>
    sourceExpressionMatches(expression, url, destination),
  );
}

function frameAncestorsAllows(sourceList: readonly string[], input: EmbeddingPolicyInput): boolean {
  if (input.ancestorOrigins.length === 0) return true;
  if (sourceList.length === 1 && stringToLowerCase(sourceList[0]!) === "'none'") return false;
  // An empty source list is equivalent to 'none'. "'none'" next to other expressions has no
  // effect, so those expressions are still evaluated.
  if (sourceList.length === 0) return false;
  return arrayEvery(input.ancestorOrigins, (ancestor) =>
    sourceListAllowsAncestor(sourceList, ancestor, input.destinationOrigin),
  );
}

function policyFrameAncestors(policy: CspPolicy): string[] | undefined {
  return mapGet(policy.directives, "frame-ancestors");
}

function xFrameOptionsAllows(input: EmbeddingPolicyInput): boolean {
  if (input.ancestorOrigins.length === 0) return true;
  const values = new NativeSet<string>();
  const headers = input.xFrameOptions ?? [];
  for (let headerIndex = 0; headerIndex < headers.length; headerIndex++) {
    const value = headers[headerIndex];
    if (value === null || value === undefined) continue;
    // Fetch "get, decode, and split" preserves empty comma elements, so "SAMEORIGIN," blocks.
    const parts = stringSplit(value, ",");
    for (let partIndex = 0; partIndex < parts.length; partIndex++) {
      setAdd(values, stringToLowerCase(stringTrim(parts[partIndex]!)));
    }
  }
  if (setSize(values) > 1) {
    // Any attempt to combine a valid value with another value blocks.
    return !(setHas(values, "deny") || setHas(values, "allowall") || setHas(values, "sameorigin"));
  }
  const only = setToArray(values)[0];
  if (only === "deny") return false;
  if (only === "sameorigin") {
    return arrayEvery(input.ancestorOrigins, (ancestor) =>
      sameCommittedOrigin(ancestor, input.destinationOrigin),
    );
  }
  // A lone invalid value, including legacy ALLOWALL and ALLOW-FROM, is ignored.
  return true;
}

export function embeddingPolicyVerdict(input: EmbeddingPolicyInput): EmbeddingPolicyVerdict {
  const policies = parseCspPolicies(input.cspHeaders);
  let sawFrameAncestors = false;
  for (let policyIndex = 0; policyIndex < policies.length; policyIndex++) {
    const policy = policies[policyIndex]!;
    const sourceList = policyFrameAncestors(policy);
    if (sourceList === undefined) continue;
    sawFrameAncestors = true;
    if (!frameAncestorsAllows(sourceList, input)) {
      return {
        allowed: false,
        reason: "frame-ancestors",
        policyText: policy.text,
        directive: stringTrim(`frame-ancestors ${arrayJoin(sourceList, " ")}`),
      };
    }
  }
  // An enforced frame-ancestors directive replaces X-Frame-Options even when it permits the chain.
  if (sawFrameAncestors) return { allowed: true };
  if (!xFrameOptionsAllows(input)) {
    return {
      allowed: false,
      reason: "x-frame-options",
      directive: "X-Frame-Options",
    };
  }
  return { allowed: true };
}

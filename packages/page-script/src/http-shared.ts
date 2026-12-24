// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// HTTP request rules shared by the fetch and XMLHttpRequest shims: the forbidden header and
// method lists, the header token and byte checks, and HTTP whitespace trimming.

// The boundary our own FormData serializer writes.
export const SHIM_MULTIPART_BOUNDARY_PREFIX = "----formdata-kitesurf-";

// RFC 9110 token: the only characters a header name or method may contain.
export const HTTP_TOKEN_PATTERN = /^[!#$%&'*+\-.^_`|~0-9A-Za-z]+$/;
export const INVALID_HEADER_VALUE_BYTES = /[\0\r\n]/;

export const FORBIDDEN_METHODS = new Set(["CONNECT", "TRACE", "TRACK"]);
// Fetch §2.2.1 normalizes exactly these six methods to uppercase; any other token keeps the
// caller's case.
export const NORMALIZED_HTTP_METHODS = new Set(["DELETE", "GET", "HEAD", "OPTIONS", "POST", "PUT"]);

const METHOD_OVERRIDE_HEADERS = new Set([
  "x-http-method",
  "x-http-method-override",
  "x-method-override",
]);

// Fetch §forbidden-request-header: names a page may never set on an outgoing request.
const FORBIDDEN_REQUEST_HEADER_NAMES = new Set([
  "accept-charset",
  "accept-encoding",
  "access-control-request-headers",
  "access-control-request-method",
  "available-dictionary",
  "connection",
  "content-length",
  "cookie",
  "cookie2",
  "date",
  "dictionary-id",
  "dnt",
  "expect",
  "host",
  "keep-alive",
  "origin",
  "referer",
  "set-cookie",
  "te",
  "trailer",
  "transfer-encoding",
  "upgrade",
  "via",
]);

const FORBIDDEN_RESPONSE_HEADER_NAMES = new Set(["set-cookie", "set-cookie2"]);

// Fetch strips HTTP whitespace from both ends of a value. Pointer scanning keeps a megabyte
// header value linear instead of letting a backtracking trim regex rescan it.
export function trimHttpWhitespace(value: string): string {
  let start = 0;
  let end = value.length;
  while (start < end && isHttpWhitespaceCode(value.charCodeAt(start))) start++;
  while (end > start && isHttpWhitespaceCode(value.charCodeAt(end - 1))) end--;
  return start === 0 && end === value.length ? value : value.slice(start, end);
}

function isHttpWhitespaceCode(code: number): boolean {
  return code === 0x09 || code === 0x0a || code === 0x0d || code === 0x20;
}

export function isForbiddenRequestHeaderName(lowerName: string): boolean {
  return (
    FORBIDDEN_REQUEST_HEADER_NAMES.has(lowerName) ||
    lowerName.startsWith("proxy-") ||
    lowerName.startsWith("sec-")
  );
}

// Engine-owned carriers the gateway trusts; page and worker script may never send one.
const INTERNAL_REQUEST_HEADER_PREFIX = "x-kitesurf-";

// A header name a worker or XHR may never forward: forbidden Fetch names and x-kitesurf-*.
export function isStrippedPageRequestHeader(lowerName: string): boolean {
  return (
    isForbiddenRequestHeaderName(lowerName) || lowerName.startsWith(INTERNAL_REQUEST_HEADER_PREFIX)
  );
}

// A method-override header is only forbidden when it names a method Fetch refuses.
export function isForbiddenRequestHeader(name: string, value: string): boolean {
  const lowerName = name.toLowerCase();
  if (isForbiddenRequestHeaderName(lowerName)) return true;
  if (!METHOD_OVERRIDE_HEADERS.has(lowerName)) return false;
  for (const token of value.split(",")) {
    if (FORBIDDEN_METHODS.has(trimHttpWhitespace(token).toUpperCase())) return true;
  }
  return false;
}

export function isForbiddenResponseHeader(name: string): boolean {
  return FORBIDDEN_RESPONSE_HEADER_NAMES.has(name.toLowerCase());
}

// Fetch §2.9 bad ports: a request to one of these is a network error before any connection.
export const BAD_PORTS: ReadonlySet<number> = new Set([
  0, 1, 7, 9, 11, 13, 15, 17, 19, 20, 21, 22, 23, 25, 37, 42, 43, 53, 69, 77, 79, 87, 95, 101, 102,
  103, 104, 109, 110, 111, 113, 115, 117, 119, 123, 135, 137, 139, 143, 161, 179, 389, 427, 465,
  512, 513, 514, 515, 526, 530, 531, 532, 540, 548, 554, 556, 563, 587, 601, 636, 989, 990, 993,
  995, 1719, 1720, 1723, 2049, 3659, 4045, 4190, 5060, 5061, 6000, 6566, 6665, 6666, 6667, 6668,
  6669, 6679, 6697, 10080,
]);

const DEFAULT_PORTS: Readonly<Record<string, number>> = {
  "http:": 80,
  "ws:": 80,
  "https:": 443,
  "wss:": 443,
  "ftp:": 21,
};

/** Fetch §2.9: whether a URL names a port a browser refuses to connect to. */
export function isBadPort(url: URL): boolean {
  const port: number | undefined = url.port === "" ? DEFAULT_PORTS[url.protocol] : Number(url.port);
  if (port === undefined || !BAD_PORTS.has(port)) return false;
  // An ftp: URL's default port is 21, which the list blocks for every other scheme only.
  return !(url.protocol === "ftp:" && port === 21);
}

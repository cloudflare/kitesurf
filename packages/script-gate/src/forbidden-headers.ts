// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Fetch §2.2.2 forbidden request and response headers: the names and method-override values
// page script may not set, and the response headers a response guard hides.

const FORBIDDEN_REQUEST_HEADER_NAMES = new Set([
  "accept-charset",
  "accept-encoding",
  "access-control-request-headers",
  "access-control-request-method",
  "connection",
  "content-length",
  "cookie",
  "cookie2",
  "date",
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

const METHOD_OVERRIDE_HEADERS = new Set([
  "x-http-method",
  "x-http-method-override",
  "x-method-override",
]);

const FORBIDDEN_METHODS = new Set(["CONNECT", "TRACE", "TRACK"]);

const FORBIDDEN_RESPONSE_HEADER_NAMES = new Set(["set-cookie", "set-cookie2"]);

/** Whether a lowercased request header name is one page script may never set. */
export function isForbiddenRequestHeaderName(lowerName: string): boolean {
  return (
    FORBIDDEN_REQUEST_HEADER_NAMES.has(lowerName) ||
    lowerName.startsWith("proxy-") ||
    lowerName.startsWith("sec-")
  );
}

function valueHasForbiddenMethod(value: string): boolean {
  for (const raw of value.split(",")) {
    if (FORBIDDEN_METHODS.has(raw.trim().toUpperCase())) return true;
  }
  return false;
}

/** Whether page script may not set this request header with this value. */
export function isForbiddenRequestHeader(name: string, value: string): boolean {
  const lowerName = name.toLowerCase();
  if (isForbiddenRequestHeaderName(lowerName)) return true;
  return METHOD_OVERRIDE_HEADERS.has(lowerName) && valueHasForbiddenMethod(value);
}

/** Whether a response guard hides this header from page script. */
export function isForbiddenResponseHeader(name: string): boolean {
  return FORBIDDEN_RESPONSE_HEADER_NAMES.has(name.toLowerCase());
}

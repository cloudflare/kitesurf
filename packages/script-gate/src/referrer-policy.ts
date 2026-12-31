// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Request and document.referrer decisions use the same Referrer Policy algorithm.
// https://www.w3.org/TR/referrer-policy/#determine-requests-referrer

import {
  NativeSet,
  NativeString,
  NativeURL,
  setHas,
  stringEndsWith,
  stringSplit,
  stringToLowerCase,
  stringTrim,
  urlHashSet,
  urlHref,
  urlHostname,
  urlOrigin,
  urlPasswordSet,
  urlProtocol,
  urlUsernameSet,
} from "./intrinsics.ts";

const POLICIES = new NativeSet([
  "no-referrer",
  "no-referrer-when-downgrade",
  "same-origin",
  "origin",
  "strict-origin",
  "origin-when-cross-origin",
  "strict-origin-when-cross-origin",
  "unsafe-url",
]);

// A Referrer-Policy header may list several tokens; the last one the UA
// recognises wins, and an empty or unknown list means the default.
export function parseReferrerPolicy(header: string | null | undefined): string {
  let policy = "";
  const tokens = stringSplit(NativeString(header ?? ""), ",");
  for (let index = 0; index < tokens.length; index++) {
    const t = stringToLowerCase(stringTrim(tokens[index]!));
    if (setHas(POLICIES, t)) policy = t;
  }
  return policy;
}

// Secure Contexts §potentially-trustworthy-url, reduced to the schemes
// and hosts a frame can navigate to here.
function isPotentiallyTrustworthy(url: URL): boolean {
  const href = urlHref(url);
  if (href === "about:blank" || href === "about:srcdoc") return true;
  const protocol = urlProtocol(url);
  if (protocol === "data:" || protocol === "file:") return true;
  if (protocol === "https:" || protocol === "wss:") return true;
  const host = urlHostname(url);
  return (
    host === "localhost" ||
    stringEndsWith(host, ".localhost") ||
    host === "127.0.0.1" ||
    host === "[::1]"
  );
}

/** Returns the policy-selected referrer, or an empty string when none is sent. */
export function determineReferrer(sourceUrl: string, targetUrl: string, policy: string): string {
  let source: URL;
  let target: URL;
  try {
    source = new NativeURL(sourceUrl);
    target = new NativeURL(targetUrl);
  } catch {
    return "";
  }
  // A local-scheme source (about:, data:, blob:) has no URL to send.
  const sourceProtocol = urlProtocol(source);
  if (sourceProtocol !== "http:" && sourceProtocol !== "https:") return "";
  urlHashSet(source, "");
  urlUsernameSet(source, "");
  urlPasswordSet(source, "");
  const full = urlHref(source);
  const sourceOrigin = urlOrigin(source);
  const originOnly = sourceOrigin + "/";
  const targetOrigin = urlOrigin(target);
  const sameOrigin = targetOrigin !== "null" && targetOrigin === sourceOrigin;
  const downgrade = sourceProtocol === "https:" && !isPotentiallyTrustworthy(target);
  switch (policy) {
    case "no-referrer":
      return "";
    case "no-referrer-when-downgrade":
      return downgrade ? "" : full;
    case "same-origin":
      return sameOrigin ? full : "";
    case "origin":
      return originOnly;
    case "strict-origin":
      return downgrade ? "" : originOnly;
    case "origin-when-cross-origin":
      return sameOrigin ? full : originOnly;
    case "unsafe-url":
      return full;
    default:
      if (sameOrigin) return full;
      return downgrade ? "" : originOnly;
  }
}

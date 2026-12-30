// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { test } from "node:test";

import {
  cspAllowsEval,
  cspAllowsStyleAttribute,
  cspAllowsStyleElement,
  cspAllowsStyleUrl,
  cspAllowsWorker,
  parseCspPolicies,
} from "../src/csp.ts";
import { buildScriptGateContext } from "../src/gate.ts";
import {
  checkStyleBeforeFetch,
  checkStyleReadable,
  checkStyleResponse,
} from "../src/style-gate.ts";

const DOC = "https://example.com/app/index.html";
const STYLE_BODY = "p { color: rgb(1, 2, 3); }";
const ATTR_BODY = "color: rgb(4, 5, 6)";

function cspHash(algorithm: "sha256" | "sha384", source: string): string {
  return `'${algorithm}-${createHash(algorithm).update(source).digest("base64")}'`;
}

const style = (csp: string) => parseCspPolicies([csp]);
const context = (csp: string) => buildScriptGateContext(DOC, { cspHeaders: [csp] });

test("style-src-elem admits inline style by unsafe-inline, hash or nonce", async () => {
  for (const policy of [
    "style-src-elem 'unsafe-inline'",
    `style-src-elem ${cspHash("sha256", STYLE_BODY)}`,
  ]) {
    const decision = await checkStyleBeforeFetch(context(policy), {
      url: null,
      body: STYLE_BODY,
    });
    assert.equal(decision.allowed, true, policy);
  }
  const nonce = await checkStyleBeforeFetch(context("style-src-elem 'nonce-abc'"), {
    url: null,
    nonce: "abc",
    body: STYLE_BODY,
  });
  assert.equal(nonce.allowed, true);
});

test("a nonce or hash turns style-src-elem unsafe-inline off, as Chrome does", async () => {
  for (const policy of [
    "style-src-elem 'nonce-abc' 'unsafe-inline'",
    `style-src-elem ${cspHash("sha256", "p { color: red; }")} 'unsafe-inline'`,
  ]) {
    const decision = await checkStyleBeforeFetch(context(policy), {
      url: null,
      body: STYLE_BODY,
    });
    assert.equal(decision.allowed, false, policy);
    assert.equal(decision.reason, "csp");
  }
});

test("strict-dynamic is ignored in style-src-elem and style-src-attr", async () => {
  const inline = await checkStyleBeforeFetch(
    context("style-src-elem 'strict-dynamic' 'unsafe-inline'"),
    { url: null, body: STYLE_BODY },
  );
  assert.equal(inline.allowed, true);
  const attr = await checkStyleBeforeFetch(
    context("style-src-attr 'strict-dynamic' 'unsafe-inline'"),
    { url: null, attribute: true, body: ATTR_BODY },
  );
  assert.equal(attr.allowed, true);
  const only = await checkStyleBeforeFetch(context("style-src-elem 'strict-dynamic'"), {
    url: null,
    body: STYLE_BODY,
  });
  assert.equal(only.allowed, false);
});

test("style-src-elem falls back to style-src and default-src", async () => {
  const viaStyle = await checkStyleBeforeFetch(context("style-src 'unsafe-inline'"), {
    url: null,
    body: STYLE_BODY,
  });
  assert.equal(viaStyle.allowed, true);
  const viaDefault = await checkStyleBeforeFetch(context("default-src 'none'"), {
    url: null,
    body: STYLE_BODY,
  });
  assert.equal(viaDefault.allowed, false);
});

test("style-src-attr needs unsafe-inline or a hash with unsafe-hashes", async () => {
  const unsafe = await checkStyleBeforeFetch(
    context("style-src-attr 'unsafe-inline'"),
    { url: null, attribute: true, body: ATTR_BODY },
  );
  assert.equal(unsafe.allowed, true);
  const hashOnly = await checkStyleBeforeFetch(
    context(`style-src-attr ${cspHash("sha256", ATTR_BODY)}`),
    { url: null, attribute: true, body: ATTR_BODY },
  );
  assert.equal(hashOnly.allowed, false);
  const withUnsafeHashes = await checkStyleBeforeFetch(
    context(`style-src-attr 'unsafe-hashes' ${cspHash("sha256", ATTR_BODY)}`),
    { url: null, attribute: true, body: ATTR_BODY },
  );
  assert.equal(withUnsafeHashes.allowed, true);
});

test("a nonce never admits a style attribute and turns unsafe-inline off", async () => {
  for (const policy of [
    "style-src-attr 'nonce-abc'",
    "style-src-attr 'nonce-abc' 'unsafe-inline'",
    `style-src-attr ${cspHash("sha256", "color: red")} 'unsafe-inline'`,
  ]) {
    const decision = await checkStyleBeforeFetch(context(policy), {
      url: null,
      attribute: true,
      nonce: "abc",
      body: ATTR_BODY,
    });
    assert.equal(decision.allowed, false, policy);
  }
  const fallback = await checkStyleBeforeFetch(context("style-src 'none'"), {
    url: null,
    attribute: true,
    body: ATTR_BODY,
  });
  assert.equal(fallback.allowed, false);
});

test("a stylesheet link checks style-src-elem URL sources, nonce but not hash", async () => {
  const self = await checkStyleBeforeFetch(context("style-src-elem 'self'"), {
    url: `${DOC}`.replace("app/index.html", "site.css"),
  });
  assert.equal(self.allowed, true);
  const blocked = await checkStyleBeforeFetch(context("style-src-elem 'none'"), {
    url: "https://example.com/site.css",
  });
  assert.equal(blocked.allowed, false);
  const nonce = await checkStyleBeforeFetch(context("style-src-elem 'nonce-abc'"), {
    url: "https://example.com/site.css",
    nonce: "abc",
  });
  assert.equal(nonce.allowed, true);
  const hash = await checkStyleBeforeFetch(
    context(`style-src-elem ${cspHash("sha256", STYLE_BODY)}`),
    { url: "https://example.com/site.css" },
  );
  assert.equal(hash.allowed, false);
  assert.equal(cspAllowsStyleUrl(style("style-src-elem *"), { url: "https://x.test/a.css", documentUrl: DOC }).allowed, true);
});

test("mixed content blocks an insecure stylesheet unless upgraded", async () => {
  const blocked = await checkStyleBeforeFetch(context("default-src *"), {
    url: "http://insecure.test/site.css",
  });
  assert.equal(blocked.allowed, false);
  assert.equal(blocked.reason, "mixed-content");
  const upgraded = await checkStyleBeforeFetch(
    context("default-src *; upgrade-insecure-requests"),
    { url: "http://insecure.test/site.css" },
  );
  assert.equal(upgraded.allowed, true);
  assert.equal(upgraded.upgradeTo, "https://insecure.test/site.css");
});

test("stylesheet response MIME and nosniff follow Chrome, including quirks mode", () => {
  const request = { url: "https://example.com/site.css" };
  const css = checkStyleResponse(request, {
    contentType: "text/css; charset=utf-8",
    sameOrigin: true,
    quirksMode: true,
    corsVerdict: "clean",
  });
  assert.equal(css.allowed, true);
  assert.equal(css.readable, true);
  const standards = checkStyleResponse(request, {
    contentType: "text/html",
    sameOrigin: true,
    quirksMode: false,
  });
  assert.equal(standards.allowed, false);
  assert.equal(standards.reason, "mime");
  const quirks = checkStyleResponse(request, {
    contentType: "text/html",
    sameOrigin: true,
    quirksMode: true,
  });
  assert.equal(quirks.allowed, true);
  const quirksNosniff = checkStyleResponse(request, {
    contentType: "text/html",
    contentTypeOptions: "nosniff",
    sameOrigin: true,
    quirksMode: true,
  });
  assert.equal(quirksNosniff.allowed, false);
  assert.equal(quirksNosniff.reason, "nosniff");
  const crossOrigin = checkStyleResponse(request, {
    contentType: "text/html",
    sameOrigin: false,
    quirksMode: true,
  });
  assert.equal(crossOrigin.allowed, false);
  assert.equal(checkStyleReadable("opaque"), false);
  assert.equal(checkStyleReadable("clean"), true);
});

test("unsafe-eval is governed by script-src then default-src only", () => {
  assert.equal(cspAllowsEval(style("default-src 'none'")).allowed, false);
  assert.equal(cspAllowsEval(style("script-src 'unsafe-eval'")).allowed, true);
  assert.equal(cspAllowsEval(style("default-src 'unsafe-eval'")).allowed, true);
  // script-src present without unsafe-eval ignores default-src 'unsafe-eval'.
  assert.equal(
    cspAllowsEval(style("script-src 'self'; default-src 'unsafe-eval'")).allowed,
    false,
  );
  // script-src-elem does not govern eval, and strict-dynamic does not disable unsafe-eval.
  assert.equal(cspAllowsEval(style("script-src-elem 'unsafe-eval'; script-src 'self'")).allowed, false);
  assert.equal(
    cspAllowsEval(style("script-src 'strict-dynamic' 'unsafe-eval'")).allowed,
    true,
  );
});

test("worker-src falls back to child-src, script-src then default-src", () => {
  const url = "https://example.com/worker.js";
  const request = { url, documentUrl: DOC };
  const cases: Array<[string, boolean]> = [
    ["worker-src 'none'", false],
    ["worker-src 'self'", true],
    ["worker-src 'self'; child-src 'none'", true],
    ["child-src 'self'", true],
    ["child-src 'none'; script-src 'self'", false],
    ["script-src 'self'", true],
    ["default-src 'self'", true],
    ["default-src 'none'", false],
    ["worker-src 'strict-dynamic' 'self'", true],
    ["worker-src 'nonce-abc'; script-src 'self'", false],
  ];
  for (const [policy, expected] of cases) {
    assert.equal(cspAllowsWorker(style(policy), request).allowed, expected, policy);
  }
  // A nonce on a link admits the stylesheet URL; a worker has no nonce source.
  assert.equal(
    cspAllowsStyleElement(style("style-src 'nonce-abc'"), {
      url: "https://example.com/site.css",
      documentUrl: DOC,
      nonce: "abc",
    }).allowed,
    true,
  );
  assert.equal(cspAllowsStyleAttribute(style("style-src-attr 'unsafe-inline'")).allowed, true);
});

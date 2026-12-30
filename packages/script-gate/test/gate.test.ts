// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { test } from "node:test";

import {
  buildScriptGateContext,
  checkScriptBeforeFetch,
  checkScriptRedirect,
  checkScriptResponse,
} from "../src/gate.ts";
import {
  cspAllowsInlineHandler,
  cspAllowsScript,
  cspAllowsWasm,
  parseCspPolicies,
} from "../src/csp.ts";
import { blockedByNosniff, hasNosniff, isJavaScriptMime, isModuleMime } from "../src/mime.ts";
import { digestBase64, integrityMatches, parseIntegrity } from "../src/sri.ts";
import { embeddingPolicyVerdict } from "../src/frame-policy.ts";
import { parseReferrerPolicy } from "../src/referrer-policy.ts";
import { stringSplit } from "../src/intrinsics.ts";

const DOC = "https://example.com/app/index.html";

const bytes = (text: string): Uint8Array => new TextEncoder().encode(text);

function hashBase64(algorithm: "sha256" | "sha384", source: string): string {
  return createHash(algorithm).update(source).digest("base64");
}

function cspHash(algorithm: "sha256" | "sha384", source: string): string {
  return `'${algorithm}-${hashBase64(algorithm, source)}'`;
}

function sriFor(source: string): string {
  return `sha384-${hashBase64("sha384", source)}`;
}

test("wasm compilation requires wasm-unsafe-eval in script-src or default-src", () => {
  const allows = (csp: string) => cspAllowsWasm(parseCspPolicies([csp])).allowed;
  assert.equal(allows("script-src 'unsafe-inline'"), false);
  assert.equal(allows("script-src 'wasm-unsafe-eval'"), true);
  assert.equal(allows("script-src 'unsafe-eval'"), true);
  assert.equal(allows("default-src 'wasm-unsafe-eval'"), true);
  assert.equal(allows("default-src 'none'"), false);
  assert.equal(allows("script-src-elem 'wasm-unsafe-eval'; script-src 'self'"), false);
  assert.equal(allows("script-src-elem 'none'; script-src 'wasm-unsafe-eval'"), true);
});

test("integrity metadata narrows to the strongest algorithm", () => {
  const parsed = parseIntegrity("sha256-aaa sha512-bbb sha384-ccc sha512-ddd");
  assert.deepEqual(
    parsed.map((entry) => entry.algorithm),
    ["sha512", "sha512"],
  );
  assert.deepEqual(
    parsed.map((entry) => entry.digest),
    ["bbb", "ddd"],
  );
});

test("unrecognised algorithms parse to no requirement, not a block", () => {
  assert.equal(parseIntegrity("md5-abc").length, 0);
  assert.equal(parseIntegrity("").length, 0);
  assert.equal(parseIntegrity(null).length, 0);
});

test("a matching digest passes and a tampered body does not", async () => {
  const source = "console.log('hello')";
  const integrity = sriFor(source);

  const matchingResponse = await checkScriptResponse(
    { url: "https://cdn.example.com/a.js", integrity },
    { contentType: "text/javascript", bytes: bytes(source), opaque: false },
  );
  assert.equal(matchingResponse.allowed, true);

  const tampered = await checkScriptResponse(
    { url: "https://cdn.example.com/a.js", integrity },
    {
      contentType: "text/javascript",
      bytes: bytes("console.log('hello') /* + payload */"),
      opaque: false,
    },
  );
  assert.equal(tampered.allowed, false);
  assert.equal(tampered.reason, "sri-mismatch");
});

test("base64url digests compare equal to their base64 spelling", async () => {
  const source = "payload 0";
  const canonical = sriFor(source);
  assert.ok(canonical.includes("/"));
  const urlSafe = canonical.replace(/\+/g, "-").replace(/\//g, "_");
  const verdict = await checkScriptResponse(
    { url: "https://cdn.example.com/a.js", integrity: urlSafe },
    { contentType: "text/javascript", bytes: bytes(source), opaque: false },
  );
  assert.equal(verdict.allowed, true);
});

test("an opaque response can never satisfy integrity", async () => {
  const source = "console.log(1)";
  const verdict = await checkScriptResponse(
    { url: "https://cdn.example.com/a.js", integrity: sriFor(source) },
    { contentType: "text/javascript", bytes: bytes(source), opaque: true },
  );
  assert.equal(verdict.allowed, false);
  assert.equal(verdict.reason, "sri-opaque");
});

test("an opaque response with no integrity still runs", async () => {
  const verdict = await checkScriptResponse(
    { url: "https://cdn.example.com/a.js" },
    { contentType: "text/javascript", bytes: bytes("x"), opaque: true },
  );
  assert.equal(verdict.allowed, true);
});

test("integrity with no body to hash is refused, not waved through", async () => {
  const verdict = await checkScriptResponse(
    { url: "https://cdn.example.com/a.js", integrity: "sha384-abc" },
    { contentType: "text/javascript", bytes: null, opaque: false },
  );
  assert.equal(verdict.allowed, false);
  assert.equal(verdict.reason, "sri-no-bytes");
});

test("SRI hashes only the supplied byte view", async () => {
  const content = bytes("script bytes");
  const prefix = bytes("prefix");
  const suffix = bytes("suffix");
  const backing = new Uint8Array(prefix.length + content.length + suffix.length);
  backing.set(prefix);
  backing.set(content, prefix.length);
  backing.set(suffix, prefix.length + content.length);
  const view = backing.subarray(prefix.length, prefix.length + content.length);
  const integrity = sriFor("script bytes");

  assert.equal(await digestBase64(view, "sha384"), integrity);
  assert.deepEqual(
    await checkScriptResponse(
      { url: "https://cdn.example.com/a.js", integrity },
      { contentType: "text/javascript", bytes: view, opaque: false },
    ),
    Object.assign(Object.create(null), { allowed: true }),
  );
});

test("SRI fails closed without WebCrypto; empty metadata still matches", async () => {
  const descriptor = Object.getOwnPropertyDescriptor(globalThis, "crypto");
  if (!descriptor?.configurable) {
    throw new Error("globalThis.crypto must be configurable for this test");
  }
  Object.defineProperty(globalThis, "crypto", {
    configurable: true,
    value: undefined,
  });

  try {
    const cacheKey = "no-crypto";
    const fresh = (await import(`../src/sri.ts?${cacheKey}`)) as typeof import("../src/sri.ts");
    const source = bytes("script bytes");
    assert.equal(await fresh.integrityMatches(source, []), true);
    assert.equal(
      await fresh.integrityMatches(source, fresh.parseIntegrity(sriFor("script bytes"))),
      false,
    );
    assert.equal(await fresh.digestBase64(source, "sha384"), null);
  } finally {
    Object.defineProperty(globalThis, "crypto", descriptor);
  }
});

test("SRI helpers fail closed when WebCrypto rejects a digest", async () => {
  const proto = Object.getPrototypeOf(crypto.subtle);
  const descriptor = Object.getOwnPropertyDescriptor(proto, "digest");
  if (!descriptor) throw new Error("SubtleCrypto.prototype.digest missing");
  Object.defineProperty(proto, "digest", {
    configurable: true,
    value: async () => {
      throw new Error("digest unavailable");
    },
  });
  try {
    const cacheKey = "reject-digest";
    const fresh = (await import(`../src/sri.ts?${cacheKey}`)) as typeof import("../src/sri.ts");
    const source = bytes("script bytes");
    const metadata = fresh.parseIntegrity(sriFor("script bytes"));
    assert.equal(await fresh.integrityMatches(source, metadata), false);
    assert.equal(await fresh.digestBase64(source, "sha384"), null);
  } finally {
    Object.defineProperty(proto, "digest", descriptor);
  }
});

test("javascript MIME essences are recognised, data types are not", () => {
  assert.equal(isJavaScriptMime("text/javascript; charset=utf-8"), true);
  assert.equal(isJavaScriptMime("APPLICATION/JavaScript"), true);
  assert.equal(isJavaScriptMime("application/json"), false);
  assert.equal(isJavaScriptMime("text/plain"), false);
  assert.equal(isJavaScriptMime(null), false);
});

test("nosniff blocks a non-JS type and an absent type", () => {
  assert.equal(blockedByNosniff("application/json", "nosniff"), true);
  assert.equal(blockedByNosniff(null, "nosniff"), true);
  assert.equal(blockedByNosniff("text/javascript", "nosniff"), false);
  assert.equal(blockedByNosniff("application/json", null), false);
});

test("nosniff is only the first list value, trimmed of HTTP whitespace", () => {
  // A combined `Headers.get()` value: only the first value can be nosniff, and a vertical tab or
  // form feed is not HTTP whitespace, so it makes the token unusable.
  const cases: [string | null, boolean][] = [
    ["NOSNIFF", true],
    ["nosniff", true],
    [" nosniff\t", true],
    ["nosniff, no", true],
    ["nosniff,,", true],
    ["no, nosniff", false],
    [", nosniff", false],
    ["@#$,nosniff", false],
    ["nosniff\u000B", false],
    ["nosniff\u000C", false],
    ["nosniff\u000B,nosniff", false],
    ["'nosniff'", false],
    ['"nosniff"', false],
    ["", false],
    [null, false],
  ];
  for (const [header, expected] of cases) {
    assert.equal(hasNosniff(header), expected, JSON.stringify(header));
  }
});

test("a nosniff JSON response is refused at the response gate", async () => {
  const verdict = await checkScriptResponse(
    { url: "https://example.com/api/data" },
    {
      contentType: "application/json",
      contentTypeOptions: "nosniff",
      bytes: bytes("{}"),
      opaque: false,
    },
  );
  assert.equal(verdict.allowed, false);
  assert.equal(verdict.reason, "nosniff");
});

test("the effective MIME type decides, and non-script data never runs", async () => {
  const cases: {
    contentType: string;
    contentTypeOptions?: string;
    module?: boolean;
    expected: [boolean, string | undefined];
  }[] = [
    // Fetch takes the last valid MIME type from a combined Content-Type header.
    {
      contentType: "text/javascript; charset=utf-8, text/plain",
      contentTypeOptions: "nosniff",
      expected: [false, "nosniff"],
    },
    {
      contentType: "text/javascript; charset=utf-8, text/plain",
      contentTypeOptions: "nosniff",
      module: true,
      expected: [false, "nosniff"],
    },
    {
      contentType: "text/plain, text/javascript",
      contentTypeOptions: "nosniff",
      expected: [true, undefined],
    },
    // Non-script data types are refused whether or not nosniff is present.
    { contentType: "image/png", expected: [false, "mime"] },
    { contentType: "audio/ogg", expected: [false, "mime"] },
    { contentType: "video/mp4", expected: [false, "mime"] },
    { contentType: "text/csv", expected: [false, "mime"] },
    // Malformed parameters never fail the parse; leading subtype whitespace does.
    { contentType: "image/png;", expected: [false, "mime"] },
    { contentType: 'text/csv; a="b"c; d; =e;;', expected: [false, "mime"] },
    { contentType: "text/javascript; charset=", module: true, expected: [true, undefined] },
    {
      contentType: "text/\tjavascript",
      contentTypeOptions: "nosniff",
      expected: [false, "nosniff"],
    },
    // A classic script on a non-JS type still runs without nosniff.
    { contentType: "text/javascript", expected: [true, undefined] },
    { contentType: "text/plain", expected: [true, undefined] },
    // A quoted MIME parameter may contain a comma.
    {
      contentType: 'text/javascript; charset="utf-8,utf-16"',
      module: true,
      expected: [true, undefined],
    },
  ];

  for (const entry of cases) {
    const verdict = await checkScriptResponse(
      { url: "https://example.com/x.js", module: entry.module === true },
      {
        contentType: entry.contentType,
        contentTypeOptions: entry.contentTypeOptions ?? null,
        bytes: bytes("x"),
        opaque: false,
      },
    );
    assert.deepEqual([verdict.allowed, verdict.reason], entry.expected, entry.contentType);
  }
});

const gateWith = (...csp: string[]) => buildScriptGateContext(DOC, { cspHeaders: csp });

test("'self' admits same-origin and refuses a third-party host", async () => {
  const gate = gateWith("script-src 'self'");
  assert.equal(
    (await checkScriptBeforeFetch(gate, { url: "https://example.com/a.js" })).allowed,
    true,
  );
  const cross = await checkScriptBeforeFetch(gate, {
    url: "https://evil.example.net/a.js",
  });
  assert.equal(cross.allowed, false);
  assert.equal(cross.reason, "csp");
});

test("a nonce policy is not defeated by a legacy 'unsafe-inline'", async () => {
  const gate = gateWith("script-src 'unsafe-inline' 'nonce-r4nd0m'");
  const withNonce = await checkScriptBeforeFetch(gate, {
    url: null,
    nonce: "r4nd0m",
    body: "run()",
  });
  assert.equal(withNonce.allowed, true);
  const injected = await checkScriptBeforeFetch(gate, {
    url: null,
    body: "steal()",
  });
  assert.equal(injected.allowed, false);
  assert.equal(injected.reason, "csp");
});

test("'strict-dynamic' turns off a legacy 'unsafe-inline' for inline scripts", async () => {
  const gate = gateWith("script-src 'strict-dynamic' 'unsafe-inline'");
  const inline = await checkScriptBeforeFetch(gate, { url: null, body: "steal()" });
  assert.equal(inline.allowed, false);
  assert.equal(inline.reason, "csp");
  const inserted = await checkScriptBeforeFetch(gate, {
    url: null,
    body: "steal()",
    runtimeInserted: true,
  });
  assert.equal(inserted.allowed, false);
});

test("a hash source admits exactly the inline body it names", async () => {
  const body = "alert(1)";
  const gate = gateWith(`script-src ${cspHash("sha256", body)}`);
  assert.equal((await checkScriptBeforeFetch(gate, { url: null, body })).allowed, true);
  assert.equal(
    (await checkScriptBeforeFetch(gate, { url: null, body: "alert(2)" })).allowed,
    false,
  );
});

test("'strict-dynamic' drops host sources for parser-found scripts", async () => {
  const gate = gateWith("script-src 'strict-dynamic' 'nonce-abc' https://cdn.example.com");
  assert.equal(
    (
      await checkScriptBeforeFetch(gate, {
        url: "https://cdn.example.com/a.js",
      })
    ).allowed,
    false,
  );
  assert.equal(
    (
      await checkScriptBeforeFetch(gate, {
        url: "https://cdn.example.com/a.js",
        nonce: "abc",
      })
    ).allowed,
    true,
  );
  assert.equal(
    (
      await checkScriptBeforeFetch(gate, {
        url: "https://cdn.example.com/a.js",
        runtimeInserted: true,
      })
    ).allowed,
    true,
  );
});

test("policies are conjunctive across header and meta", async () => {
  const gate = buildScriptGateContext(DOC, {
    cspHeaders: ["script-src https://cdn.example.com"],
    metaCsp: ["script-src 'self'"],
  });
  assert.equal(
    (
      await checkScriptBeforeFetch(gate, {
        url: "https://cdn.example.com/a.js",
      })
    ).allowed,
    false,
  );
  assert.equal(
    (await checkScriptBeforeFetch(gate, { url: "https://example.com/a.js" })).allowed,
    false,
  );
});

test("'none' refuses everything and default-src is the last fallback", () => {
  const none = parseCspPolicies(["script-src 'none'"]);
  assert.equal(
    cspAllowsScript(none, { url: "https://example.com/a.js", documentUrl: DOC }).allowed,
    false,
  );
  const fallback = parseCspPolicies(["default-src 'self'"]);
  assert.equal(
    cspAllowsScript(fallback, {
      url: "https://example.com/a.js",
      documentUrl: DOC,
    }).allowed,
    true,
  );
  const elem = parseCspPolicies(["default-src 'none'; script-src 'none'; script-src-elem 'self'"]);
  assert.equal(
    cspAllowsScript(elem, {
      url: "https://example.com/a.js",
      documentUrl: DOC,
    }).allowed,
    true,
  );
});

test("host-source wildcards, ports and path prefixes", () => {
  const policies = parseCspPolicies([
    "script-src *.cdn.example.com https://pinned.example.com:8443/js/",
  ]);
  const allows = (url: string) => cspAllowsScript(policies, { url, documentUrl: DOC }).allowed;
  assert.equal(allows("https://a.cdn.example.com/x.js"), true);
  assert.equal(allows("https://cdn.example.com/x.js"), false);
  assert.equal(allows("https://pinned.example.com:8443/js/app.js"), true);
  assert.equal(allows("https://pinned.example.com:8443/other/app.js"), false);
  assert.equal(allows("https://pinned.example.com/js/app.js"), false);
});

test("a document with no policy allows everything it is asked", async () => {
  const gate = buildScriptGateContext(DOC);
  assert.equal(
    (
      await checkScriptBeforeFetch(gate, {
        url: "https://anywhere.example.net/a.js",
      })
    ).allowed,
    true,
  );
  assert.equal((await checkScriptBeforeFetch(gate, { url: null, body: "run()" })).allowed, true);
});

test("a module script needs a JS or JSON MIME type even without nosniff", async () => {
  const asClassic = await checkScriptResponse(
    { url: "https://example.com/x.js" },
    { contentType: "text/plain", bytes: bytes("{}"), opaque: false },
  );
  assert.equal(asClassic.allowed, true);

  const asModule = await checkScriptResponse(
    { url: "https://example.com/x.js", module: true },
    { contentType: "text/plain", bytes: bytes("{}"), opaque: false },
  );
  assert.equal(asModule.allowed, false);
  assert.equal(asModule.reason, "mime");

  const asJson = await checkScriptResponse(
    { url: "https://example.com/x.js", module: true },
    { contentType: "application/json", bytes: bytes("{}"), opaque: false },
  );
  assert.equal(asJson.allowed, true);
  assert.equal(asJson.moduleType, "json");
});

test("a JSON MIME type makes a module response a JSON record, nosniff or not", async () => {
  const request = { url: "https://example.com/x.json", module: true };
  for (const contentType of ["application/json", "text/json", "application/ld+json"]) {
    const verdict = await checkScriptResponse(request, {
      contentType,
      contentTypeOptions: "nosniff",
      bytes: bytes("{}"),
      opaque: false,
    });
    assert.equal(verdict.allowed, true, contentType);
    assert.equal(verdict.moduleType, "json", contentType);
  }
  const script = await checkScriptResponse(request, {
    contentType: "text/javascript",
    bytes: bytes("{}"),
    opaque: false,
  });
  assert.equal(script.allowed, true);
  assert.equal(script.moduleType, "javascript");
  const classic = await checkScriptResponse(
    { url: "https://example.com/x.js" },
    { contentType: "text/javascript", bytes: bytes(""), opaque: false },
  );
  assert.equal(classic.moduleType, undefined);
  assert.equal(isModuleMime("json", "application/json+protobuf"), false);
});

test("'none' beside another source is ignored, not decisive", async () => {
  const gate = gateWith("script-src 'none' 'nonce-abc'");
  assert.equal((await checkScriptBeforeFetch(gate, { url: null, nonce: "abc" })).allowed, true);
  const sole = gateWith("script-src 'none'");
  assert.equal((await checkScriptBeforeFetch(sole, { url: null })).allowed, false);
});

test("a meta policy is one policy, commas and all", async () => {
  const gate = buildScriptGateContext(DOC, {
    metaCsp: ["script-src 'self'; report-uri /csp?a=1,2"],
  });
  assert.equal(gate.policies.length, 1);
  assert.equal(
    (await checkScriptBeforeFetch(gate, { url: "https://example.com/a.js" })).allowed,
    true,
  );
  const header = buildScriptGateContext(DOC, {
    cspHeaders: ["script-src 'self'; report-uri /csp?a=1,2"],
  });
  assert.equal(header.policies.length, 2);
});

// A script the page inserts itself is fetched ahead of the insertion, with no element to show a
// nonce: a policy's nonce is taken as met, while its hosts and 'none' bind the fetch as ever.
test("a check ahead of an insertion assumes the nonce and keeps the host rules", async () => {
  const ahead = (...csp: string[]) => ({ ...gateWith(...csp), aheadOfInsertion: true });
  const cross = { url: "https://cdn.example.net/a.js" };
  const own = { url: "https://example.com/a.js" };
  const allows = async (gate: ReturnType<typeof gateWith>, request = cross) =>
    (await checkScriptBeforeFetch(gate, request)).allowed;

  assert.equal(await allows(gateWith("script-src 'nonce-r4nd0m'")), false);
  assert.equal(await allows(ahead("script-src 'nonce-r4nd0m'")), true);
  assert.equal(await allows(ahead("script-src 'sha256-abc=' 'strict-dynamic'")), true);
  assert.equal(await allows(ahead("script-src 'none'")), false);
  assert.equal(await allows(ahead("script-src 'self'")), false);
  assert.equal(await allows(ahead("script-src 'self'"), own), true);
  assert.equal(
    (await checkScriptBeforeFetch(ahead("script-src 'nonce-r4nd0m'"), { url: null, body: "1" }))
      .allowed,
    false,
  );

  const elsewhere = "https://elsewhere.example/a.js";
  assert.equal(
    checkScriptRedirect(ahead("script-src 'nonce-r4nd0m'"), cross, elsewhere).allowed,
    true,
  );
  assert.equal(checkScriptRedirect(ahead("script-src 'self'"), own, elsewhere).reason, "csp");

  const reportOnly = buildScriptGateContext(DOC, { cspReportOnlyHeaders: ["script-src 'self'"] });
  const reported = await checkScriptBeforeFetch({ ...reportOnly, aheadOfInsertion: true }, cross);
  assert.equal(reported.allowed, true);
  assert.match(reported.reportOnly ?? "", /^\[Report Only\] Refused to execute/);
});

test("report-only refuses without blocking, and says so", async () => {
  const gate = buildScriptGateContext(DOC, {
    cspReportOnlyHeaders: ["script-src 'none'"],
  });
  const verdict = await checkScriptBeforeFetch(gate, {
    url: "https://example.com/a.js",
  });
  assert.equal(verdict.allowed, true);
  assert.match(verdict.reportOnly ?? "", /^\[Report Only\] Refused to execute/);
});

test("report-only inline hashes use their own algorithms without blocking", async () => {
  const body = "alert(1)";
  const enforced256 = cspHash("sha256", body);
  const reportOnly384 = cspHash("sha384", body);
  const matchedDifferentAlgorithms = await checkScriptBeforeFetch(
    buildScriptGateContext(DOC, {
      cspHeaders: [`script-src ${enforced256}`],
      cspReportOnlyHeaders: [`script-src ${reportOnly384}`],
    }),
    { url: null, body },
  );
  assert.deepEqual(
    matchedDifferentAlgorithms,
    Object.assign(Object.create(null), { allowed: true }),
  );

  const matchedSameAlgorithm = await checkScriptBeforeFetch(
    buildScriptGateContext(DOC, {
      cspHeaders: [`script-src ${enforced256}`],
      cspReportOnlyHeaders: [`script-src ${enforced256}`],
    }),
    { url: null, body },
  );
  assert.deepEqual(matchedSameAlgorithm, Object.assign(Object.create(null), { allowed: true }));

  const genuineViolation = await checkScriptBeforeFetch(
    buildScriptGateContext(DOC, {
      cspHeaders: [`script-src ${enforced256}`],
      cspReportOnlyHeaders: [`script-src ${cspHash("sha384", "alert(2)")}`],
    }),
    { url: null, body },
  );
  assert.equal(genuineViolation.allowed, true);
  assert.match(genuineViolation.reportOnly ?? "", /^\[Report Only\] Refused to execute/);
});

test("'strict-dynamic' admits a module reached through a trusted importer", async () => {
  const gate = gateWith("script-src 'strict-dynamic' 'sha384-whatever'");
  assert.equal(
    (
      await checkScriptBeforeFetch(gate, {
        url: "https://cdn.example.com/entry.js",
        module: true,
      })
    ).allowed,
    false,
  );
  assert.equal(
    (
      await checkScriptBeforeFetch(gate, {
        url: "https://cdn.example.com/dep.js",
        module: true,
        runtimeInserted: true,
      })
    ).allowed,
    true,
  );
});

test("an https document refuses a plaintext script", async () => {
  const gate = buildScriptGateContext(DOC);
  const verdict = await checkScriptBeforeFetch(gate, {
    url: "http://cdn.example.com/a.js",
  });
  assert.equal(verdict.allowed, false);
  assert.equal(verdict.reason, "mixed-content");
});

test("upgrade-insecure-requests upgrades instead of blocking", async () => {
  const gate = buildScriptGateContext(DOC, {
    cspHeaders: ["upgrade-insecure-requests"],
  });
  const verdict = await checkScriptBeforeFetch(gate, {
    url: "http://cdn.example.com/a.js",
  });
  assert.equal(verdict.allowed, true);
  assert.equal(verdict.upgradeTo, "https://cdn.example.com/a.js");
});

test("http://localhost is potentially trustworthy", async () => {
  const gate = buildScriptGateContext(DOC);
  assert.equal(
    (await checkScriptBeforeFetch(gate, { url: "http://localhost:3000/a.js" })).allowed,
    true,
  );
});

test("a blob: URL is as trustworthy as the origin it carries", async () => {
  const gate = buildScriptGateContext(DOC);
  const check = async (url: string) => (await checkScriptBeforeFetch(gate, { url })).allowed;
  assert.equal(await check("blob:https://example.com/0b6c"), true);
  assert.equal(await check("blob:http://localhost:3000/0b6c"), true);
  assert.equal(await check("blob:http://cdn.example.com/0b6c"), false);
  assert.equal(await check("blob:null/0b6c"), false);
});

test("a plain-http document is not held to mixed content", async () => {
  const gate = buildScriptGateContext("http://example.com/");
  assert.equal(
    (await checkScriptBeforeFetch(gate, { url: "http://cdn.example.com/a.js" })).allowed,
    true,
  );
});

test("inline event handlers follow script-src-attr, then script-src, then default-src", () => {
  const allowed = (...headers: string[]) =>
    cspAllowsInlineHandler(parseCspPolicies(headers)).allowed;
  assert.equal(allowed(), true);
  assert.equal(allowed("img-src 'self'"), true);
  assert.equal(allowed("script-src 'self' 'unsafe-inline'"), true);
  assert.equal(allowed("default-src 'unsafe-inline'"), true);
  assert.equal(allowed("script-src 'self'"), false);
  assert.equal(allowed("default-src 'none'"), false);
  // A nonce admits script elements, never handler attributes, and turns off 'unsafe-inline'.
  assert.equal(allowed("script-src 'nonce-abc' 'unsafe-inline'"), false);
  assert.equal(allowed(`script-src 'unsafe-inline' ${cspHash("sha256", "go()")}`), false);
  // 'strict-dynamic' turns off 'unsafe-inline' for handler attributes as well.
  assert.equal(allowed("script-src 'strict-dynamic' 'unsafe-inline'"), false);
  assert.equal(allowed("script-src-attr 'strict-dynamic' 'unsafe-inline'"), false);
  // script-src-attr takes precedence over script-src for attributes.
  assert.equal(allowed("script-src 'nonce-abc'; script-src-attr 'unsafe-inline'"), true);
  assert.equal(allowed("script-src 'unsafe-inline'; script-src-attr 'none'"), false);
  // Every enforced policy must allow it.
  assert.equal(allowed("script-src 'unsafe-inline'", "script-src 'self'"), false);
});

test("a redirect target is rechecked against the source list, ignoring paths", () => {
  const ctx = buildScriptGateContext(DOC, {
    cspHeaders: ["script-src https://cdn.example/lib/ 'nonce-abc'"],
  });
  const request = { url: "https://cdn.example/lib/a.js" };
  assert.equal(checkScriptRedirect(ctx, request, "https://cdn.example/elsewhere.js").allowed, true);
  assert.deepEqual(checkScriptRedirect(ctx, request, "https://evil.example/a.js").reason, "csp");
  // A nonce admits the script wherever it redirects, as for the initial request.
  assert.equal(
    checkScriptRedirect(ctx, { ...request, nonce: "abc" }, "https://evil.example/a.js").allowed,
    true,
  );
  assert.equal(
    checkScriptRedirect(ctx, request, "http://cdn.example/lib/a.js").reason,
    "mixed-content",
  );
});

test("header parsing ignores a replaced String.prototype[Symbol.split]", async () => {
  const descriptor = Object.getOwnPropertyDescriptor(String.prototype, Symbol.split);
  Object.defineProperty(String.prototype, Symbol.split, {
    configurable: true,
    value: () => [],
  });
  try {
    const gate = buildScriptGateContext(DOC, { cspHeaders: ["script-src 'none'"] });
    const verdict = await checkScriptBeforeFetch(gate, {
      url: "https://example.com/a.js",
    });
    assert.equal(verdict.allowed, false);
    assert.equal(verdict.reason, "csp");
    assert.equal(parseReferrerPolicy("no-referrer"), "no-referrer");
    const origin = { kind: "tuple", origin: "https://a.example" } as const;
    assert.equal(
      embeddingPolicyVerdict({
        cspHeaders: [],
        xFrameOptions: ["DENY"],
        destinationOrigin: origin,
        ancestorOrigins: [origin],
      }).allowed,
      false,
    );
  } finally {
    if (descriptor) Object.defineProperty(String.prototype, Symbol.split, descriptor);
    else Reflect.deleteProperty(String.prototype, Symbol.split);
  }
});

test("stringSplit matches split for empty, leading, trailing and repeated separators", () => {
  const cases: Array<[string, string]> = [
    ["", ","],
    [",a", ","],
    ["a,", ","],
    ["a,,b", ","],
    ["a", ","],
    [",", ","],
    ["a/b/c", "/"],
  ];
  for (const [value, separator] of cases) {
    assert.deepEqual(
      stringSplit(value, separator),
      value.split(separator),
      `${value}|${separator}`,
    );
  }
});

test("policy parsing ignores an Array.prototype[0] accessor", async () => {
  const descriptor = Object.getOwnPropertyDescriptor(Array.prototype, "0");
  Object.defineProperty(Array.prototype, "0", {
    configurable: true,
    get: () => undefined,
    set: () => {},
  });
  let pendingFetch: ReturnType<typeof checkScriptBeforeFetch>;
  let pendingSri: ReturnType<typeof checkScriptResponse>;
  try {
    const gate = buildScriptGateContext(DOC, { cspHeaders: ["script-src 'none'"] });
    pendingFetch = checkScriptBeforeFetch(gate, { url: "https://example.com/a.js" });
    pendingSri = checkScriptResponse(
      { url: "https://cdn.example.com/a.js", integrity: sriFor("console.log('hello')") },
      { contentType: "text/javascript", bytes: bytes("tampered"), opaque: false },
    );
    const origin = { kind: "tuple", origin: "https://a.example" } as const;
    assert.equal(
      embeddingPolicyVerdict({
        cspHeaders: [],
        xFrameOptions: ["DENY"],
        destinationOrigin: origin,
        ancestorOrigins: [origin],
      }).allowed,
      false,
    );
  } finally {
    if (descriptor) Object.defineProperty(Array.prototype, "0", descriptor);
    else Reflect.deleteProperty(Array.prototype, "0");
  }
  const verdict = await pendingFetch;
  assert.equal(verdict.allowed, false);
  assert.equal(verdict.reason, "csp");
  const verdictSri = await pendingSri;
  assert.equal(verdictSri.allowed, false);
  assert.equal(verdictSri.reason, "sri-mismatch");
});

test("async gate decisions and digests ignore Object.prototype.then", () => {
  const script = `
    const gate = await import(process.argv[1]);
    const { createHash } = await import("node:crypto");
    const source = "console.log('hello')";
    const expected = createHash("sha384").update(source).digest();
    Object.defineProperty(Object.prototype, "then", {
      configurable: true,
      value(resolve) {
        const forged = Object.create(null);
        forged.length = expected.length;
        for (let index = 0; index < expected.length; index++) {
          forged[index] = expected[index];
        }
        resolve(forged);
      },
    });
    const cspGate = gate.buildScriptGateContext("https://example.com/app/index.html", {
      cspHeaders: ["script-src 'none'"],
    });
    const verdict = await gate.checkScriptBeforeFetch(cspGate, { url: "https://example.com/a.js" });
    if (verdict.allowed !== false || verdict.reason !== "csp") process.exit(1);
    const response = await gate.checkScriptResponse(
      { url: "https://cdn.example.com/a.js", integrity: "sha384-" + expected.toString("base64") },
      { contentType: "text/javascript", bytes: new TextEncoder().encode("tampered"), opaque: false },
    );
    if (response.allowed !== false || response.reason !== "sri-mismatch") process.exit(1);
  `;
  const gateUrl = new URL("../src/gate.ts", import.meta.url).href;
  execFileSync(process.execPath, ["--input-type=module", "-e", script, gateUrl], {
    stdio: "pipe",
  });
});

test("awaited gate promises ignore a replaced Promise constructor and then", async () => {
  const constructorDescriptor = Object.getOwnPropertyDescriptor(Promise.prototype, "constructor");
  const thenDescriptor = Object.getOwnPropertyDescriptor(Promise.prototype, "then");
  const source = "console.log('hello')";
  const pending = (() => {
    Object.defineProperty(Promise.prototype, "constructor", {
      configurable: true,
      value: Object,
    });
    Object.defineProperty(Promise.prototype, "then", {
      configurable: true,
      value(this: unknown, onFulfilled: (value: unknown) => unknown) {
        return onFulfilled(true);
      },
    });
    try {
      return checkScriptResponse(
        { url: "https://cdn.example.com/a.js", integrity: sriFor(source) },
        { contentType: "text/javascript", bytes: bytes("tampered"), opaque: false },
      );
    } finally {
      if (constructorDescriptor) {
        Object.defineProperty(Promise.prototype, "constructor", constructorDescriptor);
      } else {
        Reflect.deleteProperty(Promise.prototype, "constructor");
      }
      if (thenDescriptor) Object.defineProperty(Promise.prototype, "then", thenDescriptor);
      else Reflect.deleteProperty(Promise.prototype, "then");
    }
  })();
  const verdict = await pending;
  assert.equal(verdict.allowed, false);
  assert.equal(verdict.reason, "sri-mismatch");
});

test("SRI ignores a replaced SubtleCrypto.prototype.digest", async () => {
  const source = "console.log('hello')";
  const expected = new Uint8Array(createHash("sha384").update(source).digest());
  const proto = Object.getPrototypeOf(crypto.subtle);
  const descriptor = Object.getOwnPropertyDescriptor(proto, "digest");
  if (!descriptor) throw new Error("SubtleCrypto.prototype.digest missing");
  Object.defineProperty(proto, "digest", {
    configurable: true,
    value: async () => expected.buffer,
  });
  try {
    const tampered = bytes("tampered");
    assert.equal(await integrityMatches(tampered, parseIntegrity(sriFor(source))), false);
    const verdict = await checkScriptResponse(
      { url: "https://cdn.example.com/a.js", integrity: sriFor(source) },
      { contentType: "text/javascript", bytes: tampered, opaque: false },
    );
    assert.equal(verdict.allowed, false);
    assert.equal(verdict.reason, "sri-mismatch");
  } finally {
    Object.defineProperty(proto, "digest", descriptor);
  }
});

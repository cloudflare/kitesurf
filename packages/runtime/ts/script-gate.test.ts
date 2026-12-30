// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { test } from "node:test";
import type { DocumentGate } from "@kitesurf/jsrpc-types/page-script";
import {
  intersectSandboxFlags,
  parseSandboxAttributeFull,
  sandboxBits,
  sandboxFromOption,
  SANDBOX_ALL,
  type RuntimeSandbox,
} from "./sandbox.ts";
import { decideDocumentGate } from "./script-gate.ts";

const hash = (text: string) => `sha256-${createHash("sha256").update(text).digest("base64")}`;

function gate(enforced: string[], overrides: Partial<DocumentGate> = {}): DocumentGate {
  return {
    gateId: "g",
    frameId: "f",
    documentUrl: "https://example.test/",
    baseUrl: "https://example.test/",
    documentOrigin: "https://example.test",
    policies: { enforced, reportOnly: [] },
    upgradeInsecureRequests: false,
    sandboxScripts: true,
    scriptExecutionDisabled: false,
    evalAllowed: false,
    importMaps: [],
    resources: new Map(),
    ...overrides,
  };
}

test("handler, javascript URL, inline script, timer and eval obey the document policy", () => {
  const none = gate(["script-src 'none'"]);
  for (const kind of ["handler", "javascript-url", "inline-script", "timer", "eval", "function"]) {
    assert.equal(decideDocumentGate(none, kind, "1", null).allowed, false, kind);
  }
  const inline = gate(["script-src 'unsafe-inline'"]);
  assert.equal(decideDocumentGate(inline, "handler", "1", null).allowed, true);
  assert.equal(decideDocumentGate(inline, "javascript-url", "1", null).allowed, true);
  assert.equal(decideDocumentGate(inline, "inline-script", "1", null).allowed, true);
  assert.equal(decideDocumentGate(inline, "timer", "1", null).allowed, false);
  assert.equal(decideDocumentGate(inline, "eval", "1", null).allowed, false);
  const evalAllowed = gate(["script-src 'unsafe-eval'"]);
  assert.equal(decideDocumentGate(evalAllowed, "eval", "1", null).allowed, true);
  assert.equal(decideDocumentGate(evalAllowed, "function", "1", null).allowed, true);
  assert.equal(decideDocumentGate(evalAllowed, "timer", "1", null).allowed, true);
  assert.equal(decideDocumentGate(evalAllowed, "inline-script", "1", null).allowed, false);
  assert.equal(decideDocumentGate(evalAllowed, "javascript-url", "1", null).allowed, false);
});

test("nonce, hash, unsafe-hashes, sandbox, disabled and missing gate", () => {
  const nonce = gate(["script-src 'nonce-h'"]);
  assert.equal(decideDocumentGate(nonce, "handler", "1", "h").allowed, false);
  assert.equal(decideDocumentGate(nonce, "javascript-url", "1", "h").allowed, false);
  assert.equal(decideDocumentGate(nonce, "inline-script", "1", "h").allowed, true);
  assert.equal(decideDocumentGate(nonce, "inline-script", "1", "x").allowed, false);
  assert.equal(decideDocumentGate(nonce, "eval", "1", null).allowed, false);
  const hashHandler = hash("go()");
  assert.equal(
    decideDocumentGate(gate([`script-src '${hashHandler}'`]), "handler", "go()", null).allowed,
    false,
  );
  assert.equal(
    decideDocumentGate(
      gate([`script-src '${hashHandler}' 'unsafe-hashes'`]),
      "handler",
      "go()",
      null,
    ).allowed,
    true,
  );
  const hashScript = hash("run()");
  assert.equal(
    decideDocumentGate(gate([`script-src '${hashScript}'`]), "inline-script", "run()", null)
      .allowed,
    true,
  );
  assert.equal(
    decideDocumentGate(gate([`script-src '${hashScript}'`]), "inline-script", "other()", null)
      .allowed,
    false,
  );
  assert.equal(
    decideDocumentGate(
      gate(["script-src 'unsafe-inline'"], { scriptExecutionDisabled: true }),
      "handler",
      "1",
      null,
    ).allowed,
    false,
  );
  assert.equal(
    decideDocumentGate(
      gate(["script-src 'unsafe-inline'"], { sandboxScripts: false }),
      "inline-script",
      "1",
      null,
    ).allowed,
    false,
  );
  assert.equal(decideDocumentGate(null, "inline-script", "1", null).allowed, false);
});

test("sandbox tokens and ancestor intersection follow Chrome", () => {
  const none = parseSandboxAttributeFull("");
  assert.deepEqual(parseSandboxAttributeFull(null), SANDBOX_ALL);
  assert.deepEqual(none, {
    scripts: false,
    sameOrigin: false,
    forms: false,
    topNavigation: false,
    popups: false,
    modals: false,
  });
  const cases: Array<[string, keyof RuntimeSandbox]> = [
    ["allow-scripts", "scripts"],
    ["allow-same-origin", "sameOrigin"],
    ["allow-forms", "forms"],
    ["allow-popups", "popups"],
    ["allow-top-navigation", "topNavigation"],
    ["allow-modals", "modals"],
  ];
  for (const [attr, flag] of cases) {
    const parsed = parseSandboxAttributeFull(attr);
    for (const key of Object.keys(none) as Array<keyof RuntimeSandbox>) {
      assert.equal(parsed[key], key === flag, `${attr}:${key}`);
    }
  }
  assert.deepEqual(parseSandboxAttributeFull("  ALLOW-SCRIPTS\tallow-FORMS "), {
    scripts: true,
    sameOrigin: false,
    forms: true,
    topNavigation: false,
    popups: false,
    modals: false,
  });
  assert.equal(parseSandboxAttributeFull("allow-unknown").scripts, false);
  const option = sandboxFromOption({
    scripts: true,
    sameOrigin: true,
    forms: false,
    topNavigation: true,
  });
  assert.equal(option.popups, false);
  assert.equal(option.modals, false);
  assert.equal(sandboxFromOption({ scripts: true }).sameOrigin, false);
  assert.deepEqual(sandboxFromOption(undefined), SANDBOX_ALL);
  assert.deepEqual(
    intersectSandboxFlags(
      { ...SANDBOX_ALL, forms: false, sameOrigin: false },
      { ...SANDBOX_ALL, scripts: false },
    ),
    {
      scripts: false,
      sameOrigin: false,
      forms: false,
      topNavigation: true,
      popups: true,
      modals: true,
    },
  );
});

test("sandboxBits encodes every flag for the runtime document start", () => {
  assert.equal(sandboxBits(SANDBOX_ALL), 63);
  const none = parseSandboxAttributeFull("");
  assert.equal(sandboxBits(none), 0);
  const cases: Array<[string, number]> = [
    ["allow-scripts", 1],
    ["allow-same-origin", 2],
    ["allow-forms", 4],
    ["allow-top-navigation", 8],
    ["allow-popups", 16],
    ["allow-modals", 32],
  ];
  for (const [attr, bits] of cases) {
    assert.equal(sandboxBits(parseSandboxAttributeFull(attr)), bits, attr);
  }
});

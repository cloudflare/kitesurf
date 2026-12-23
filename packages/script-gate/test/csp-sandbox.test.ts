// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// A document's `Content-Security-Policy: sandbox` directive restricts it the way an iframe's
// sandbox attribute restricts a child frame: an empty directive imposes every restriction, each
// policy narrows the ones before it, and a policy that does not name it changes nothing. Only
// enforcing HTTP policies count, since report-only and `<meta>` ones cannot sandbox a document.

import { test } from "node:test";
import assert from "node:assert/strict";

import { parseCspPolicies } from "../src/csp.ts";
import {
  SANDBOX_ALLOW_ALL,
  cspSandboxRestrictions,
  type SandboxRestrictions,
} from "../src/sandbox.ts";

const NONE: SandboxRestrictions = {
  scripts: false,
  sameOrigin: false,
  forms: false,
  topNavigation: false,
};

const restrictionsOf = (...values: string[]): SandboxRestrictions =>
  cspSandboxRestrictions(parseCspPolicies(values));

test("no sandbox directive leaves every capability", () => {
  assert.deepEqual(cspSandboxRestrictions([]), SANDBOX_ALLOW_ALL);
  assert.deepEqual(restrictionsOf("script-src 'self'"), SANDBOX_ALLOW_ALL);
  assert.deepEqual(restrictionsOf("default-src 'none'; img-src *"), SANDBOX_ALLOW_ALL);
});

test("an empty sandbox directive imposes every restriction", () => {
  assert.deepEqual(restrictionsOf("sandbox"), NONE);
  assert.deepEqual(restrictionsOf("sandbox ; script-src 'self'"), NONE);
  assert.deepEqual(restrictionsOf("default-src 'none'; sandbox"), NONE);
});

test("the directive's tokens are the capabilities it grants", () => {
  assert.deepEqual(restrictionsOf("sandbox allow-scripts"), { ...NONE, scripts: true });
  assert.deepEqual(restrictionsOf("sandbox allow-scripts allow-same-origin"), {
    ...NONE,
    scripts: true,
    sameOrigin: true,
  });
  assert.deepEqual(restrictionsOf("sandbox allow-forms allow-top-navigation"), {
    ...NONE,
    forms: true,
    topNavigation: true,
  });
  // A token this engine does not model grants nothing.
  assert.deepEqual(restrictionsOf("sandbox allow-popups allow-scripts"), {
    ...NONE,
    scripts: true,
  });
});

test("directive names and tokens are ASCII case-insensitive", () => {
  assert.deepEqual(restrictionsOf("SandBox ALLOW-SCRIPTS Allow-Same-Origin"), {
    ...NONE,
    scripts: true,
    sameOrigin: true,
  });
  assert.deepEqual(restrictionsOf("SANDBOX"), NONE);
});

test("every policy applies, and they intersect", () => {
  assert.deepEqual(
    restrictionsOf("sandbox allow-scripts allow-same-origin", "sandbox allow-scripts"),
    { ...NONE, scripts: true },
  );
  // A policy without the directive cannot widen another policy's restrictions.
  assert.deepEqual(restrictionsOf("sandbox allow-scripts", "script-src 'self'"), {
    ...NONE,
    scripts: true,
  });
  assert.deepEqual(restrictionsOf("sandbox allow-scripts", "sandbox"), NONE);
  // Two comma-separated policies in one header are two policies.
  assert.deepEqual(restrictionsOf("sandbox allow-scripts, sandbox allow-same-origin"), NONE);
});

test("a policy's first sandbox directive is the one that counts", () => {
  assert.deepEqual(restrictionsOf("sandbox allow-scripts; sandbox allow-same-origin"), {
    ...NONE,
    scripts: true,
  });
});

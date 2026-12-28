// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// The program says what is wrong or missing in a few lines, before it starts anything.

import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import os from "node:os";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

import { SCRIPT_FILE } from "./compiled.mjs";

const program = fileURLToPath(new URL("../side.mjs", import.meta.url));

function run(args, env = {}) {
  const cache = process.env.TEST_TMPDIR ?? os.tmpdir();
  return spawnSync(process.execPath, [program, ...args], {
    encoding: "utf8",
    env: { ...process.env, XDG_CACHE_HOME: cache, ...env },
  });
}

test("without a file it explains itself", () => {
  const { status, stderr } = run([]);
  assert.equal(status, 2);
  assert.match(stderr, /^node side\.mjs FILE\.js/);
});

test("names that are neither a file nor one function", () => {
  const { status, stderr } = run([SCRIPT_FILE, "sum", "nowhere.js"]);
  assert.equal(status, 2);
  assert.equal(stderr, "no such files: sum, nowhere.js\n");
});

test("without Docker", () => {
  const { status, stderr } = run([SCRIPT_FILE], { DOCKER_HOST: "tcp://127.0.0.1:1" });
  assert.equal(status, 1);
  assert.match(stderr, /^(this needs Docker|Docker does not run)/);
  assert.doesNotMatch(stderr, /at .*\.mjs/);
});
